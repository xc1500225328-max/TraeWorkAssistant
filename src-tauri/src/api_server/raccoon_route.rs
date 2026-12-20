//! 商汤小浣熊（XiaoRaccoon）上游执行路径（OpenAI SSE 协议 + 设备头 + 模型回显校验）。
//!
//! 协议要点：
//! - 端点：`POST https://xiaohuanxiong.com/api/web/llm/v2/chat/completions`
//! - 必填头：`Authorization: Bearer <xhx_token>`、`User-Agent: AsyncOpenAI/Python 2.8.0`、
//!   `x-client-device-id: <client_derived_56_char_id>`（绝不能发服务端记录 ID）、
//!   `x-client-platform: web`、`x-client-version: 156.0.0.0`、`x-raccoon-language: zh`、
//!   `Origin` / `Referer`
//! - 请求体：`developer` role 归一为 `system`，强制 `stream: true` + `stream_options.include_usage: true`
//! - 模型回显校验：若上游对未知模型静默回落默认模型（首帧 `model` 与请求不一致），
//!   通过 `ModelEchoCheckReader` 拦截报错，避免「问 A 答 B」。

use std::collections::{HashSet, VecDeque};
use std::io::{BufRead, BufReader, Read};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::{json, Value};
use tokio_stream::wrappers::ReceiverStream;

use super::routes::{anthropic_error, openai_error, project_completion, send_stream_error, Protocol};
use super::usage::UsageBucket;
use super::{wb_sse, wb_upstream, ApiSharedState, ErrKind, InflightGuard};
use crate::tasks::raccoon_common::{self, RaccoonCreds, OFFICIAL_UA, RACCOON_HOST};

const EP_CHAT: &str = "/api/web/llm/v2/chat/completions";

fn raccoon_agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_read(Duration::from_secs(300))
        .timeout_write(Duration::from_secs(30))
        .timeout_connect(Duration::from_secs(10))
        .max_idle_connections(20)
        .max_idle_connections_per_host(20)
        .build()
}

/// 构造小浣熊上游 OpenAI Chat Completions 请求体：
/// - `developer` 角色归一为 `system`
/// - 写死 `model`、`stream: true`、`stream_options: {"include_usage": true}`
pub(crate) fn build_raccoon_body(payload: &Value, model: &str) -> Vec<u8> {
    let mut body = payload.clone();
    if !body.is_object() {
        body = json!({});
    }
    if let Some(msgs) = body.get_mut("messages").and_then(Value::as_array_mut) {
        for m in msgs {
            if m.get("role").and_then(Value::as_str) == Some("developer") {
                m["role"] = json!("system");
            }
        }
    }
    body["model"] = json!(model);
    body["stream"] = json!(true);
    if !body.get("stream_options").is_some_and(Value::is_object) {
        body["stream_options"] = json!({"include_usage": true});
    } else if let Some(opts) = body.get_mut("stream_options").and_then(Value::as_object_mut) {
        opts.insert("include_usage".into(), json!(true));
    }
    body.to_string().into_bytes()
}

/// 首帧模型回显校验包装器：发现上游静默回落到其它模型时注入错误帧并中止流。
pub(crate) struct ModelEchoCheckReader<R: Read> {
    inner: BufReader<R>,
    expected: String,
    checked: bool,
    failed: bool,
    out_buf: VecDeque<u8>,
}

impl<R: Read> ModelEchoCheckReader<R> {
    pub(crate) fn new(reader: R, expected_model: String) -> Self {
        Self {
            inner: BufReader::new(reader),
            expected: expected_model.trim().to_ascii_lowercase(),
            checked: false,
            failed: false,
            out_buf: VecDeque::new(),
        }
    }

    fn fill_next(&mut self) -> std::io::Result<()> {
        let mut line = String::new();
        while self.out_buf.is_empty() && !self.failed {
            line.clear();
            let n = self.inner.read_line(&mut line)?;
            if n == 0 {
                break;
            }
            if !self.checked && !self.expected.is_empty() {
                if let Some(raw) = line.trim().strip_prefix("data:") {
                    let raw = raw.trim();
                    if raw != "[DONE]" && raw.starts_with('{') {
                        if let Ok(val) = serde_json::from_str::<Value>(raw) {
                            if let Some(echoed) = val
                                .get("model")
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                            {
                                self.checked = true;
                                if echoed.to_ascii_lowercase() != self.expected {
                                    self.failed = true;
                                    let err = json!({
                                        "error": {
                                            "code": 502,
                                            "message": format!(
                                                "小浣熊模型回显不一致：请求 '{}'，上游实际返回 '{}'",
                                                self.expected, echoed
                                            )
                                        }
                                    });
                                    self.out_buf
                                        .extend(format!("data: {err}\n\n").as_bytes());
                                    break;
                                }
                            }
                        }
                    }
                }
            }
            self.out_buf.extend(line.as_bytes());
        }
        Ok(())
    }
}

impl<R: Read> Read for ModelEchoCheckReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.out_buf.is_empty() {
            self.fill_next()?;
        }
        let mut count = 0;
        while count < buf.len() {
            if let Some(b) = self.out_buf.pop_front() {
                buf[count] = b;
                count += 1;
            } else {
                break;
            }
        }
        Ok(count)
    }
}

fn send_raccoon_request(
    creds: &RaccoonCreds,
    body: &[u8],
) -> Result<Box<dyn Read + Send>, (u16, String)> {
    let url = format!("{RACCOON_HOST}{EP_CHAT}");
    let resp = raccoon_agent()
        .post(&url)
        .set("Authorization", &format!("Bearer {}", creds.access_token))
        .set("Content-Type", "application/json")
        .set("Accept", "text/event-stream")
        .set("User-Agent", OFFICIAL_UA)
        .set("Accept-Language", "zh-CN,zh;q=0.9")
        .set("x-client-device-id", &creds.device_id)
        .set("x-client-platform", "web")
        .set("x-client-version", "156.0.0.0")
        .set("x-raccoon-language", "zh")
        .set("Origin", RACCOON_HOST)
        .set("Referer", &format!("{RACCOON_HOST}/work/home?lang=zh"))
        .send_bytes(body);
    match resp {
        Ok(r) => Ok(Box::new(r.into_reader())),
        Err(ureq::Error::Status(code, r)) => {
            let text = r.into_string().unwrap_or_default();
            Err((code, text))
        }
        Err(e) => Err((502, format!("小浣熊上游连接失败: {e}"))),
    }
}

fn note_status_error(state: &ApiSharedState, uid: &str, status: u16, body: &str) -> bool {
    // 200108/200109（风控限流）/ 200811（设备会话不匹配）必须换号或冷却
    if body.contains("200108") || body.contains("200109") {
        state.raccoon_pool.note_error(uid, ErrKind::PlanLimit);
        return true;
    }
    if body.contains("200811") || body.contains("device_session_mismatch") {
        state.raccoon_pool.note_error(uid, ErrKind::SessionDead);
        return true;
    }
    match status {
        401 => {
            state.raccoon_pool.note_error(uid, ErrKind::SessionDead);
            true
        }
        403 => {
            state.raccoon_pool.note_error(uid, ErrKind::Forbidden);
            true
        }
        402 => {
            state.raccoon_pool.note_error(uid, ErrKind::HardCredit);
            true
        }
        429 => {
            state.raccoon_pool.note_error(uid, ErrKind::SoftRate);
            true
        }
        500..=599 => {
            state.raccoon_pool.note_error(uid, ErrKind::Server);
            true
        }
        _ => false,
    }
}

fn set_last_error(state: &ApiSharedState, msg: String) {
    *state.last_error.lock().unwrap_or_else(|e| e.into_inner()) = Some(msg);
}

fn chat_id_for(proto: Protocol) -> String {
    let raw = uuid::Uuid::new_v4().simple().to_string();
    match proto {
        Protocol::Anthropic => format!("msg_{}", &raw[..24]),
        Protocol::Responses => format!("resp_{}", &raw[..24]),
        _ => format!("chatcmpl-{}", &raw[..24]),
    }
}

fn internal_error_response() -> Response {
    Response::builder()
        .status(StatusCode::INTERNAL_SERVER_ERROR)
        .body(Body::from("{\"error\":{\"message\":\"internal error\"}}"))
        .unwrap_or_else(|_| Response::new(Body::empty()))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn raccoon_stream_chat(
    state: Arc<ApiSharedState>,
    request: super::cross_pool::StreamBody,
    model: String,
    start_ts: Instant,
    proto: Protocol,
    key_id: String,
    guard: InflightGuard,
    encoded: HashSet<String>,
    fallback: Vec<super::dispatch::PoolCandidate>,
) -> Response {
    let (tx, rx) = tokio::sync::mpsc::channel(64);
    super::stream_runtime().spawn_blocking(move || {
        let chat_id = chat_id_for(proto);
        let (done_tx, mut done_rx) = tokio::sync::watch::channel(false);
        let _done = super::routes::DoneSignal(done_tx);
        {
            let tx2 = tx.clone();
            tokio::spawn(async move {
                let mut tick = tokio::time::interval(Duration::from_secs(15));
                tick.tick().await;
                loop {
                    tokio::select! {
                        _ = tick.tick() => {
                            if tx2.send(Ok(bytes::Bytes::from(": keep-alive\n\n"))).await.is_err() {
                                break;
                            }
                        }
                        _ = done_rx.changed() => break,
                    }
                }
            });
        }
        run_raccoon_stream(
            &state, &request, &model, proto, &key_id, &chat_id, &tx, start_ts, guard, &encoded,
            &fallback,
        );
    });
    let stream = ReceiverStream::new(rx);
    Response::builder()
        .header("content-type", "text/event-stream")
        .header("cache-control", "no-cache")
        .header("connection", "keep-alive")
        .body(Body::from_stream(stream))
        .unwrap_or_else(|_| internal_error_response())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn run_raccoon_stream(
    state: &Arc<ApiSharedState>,
    request: &super::cross_pool::StreamBody,
    model: &str,
    proto: Protocol,
    key_id: &str,
    chat_id: &str,
    tx: &tokio::sync::mpsc::Sender<Result<bytes::Bytes, std::io::Error>>,
    start_ts: Instant,
    mut guard: InflightGuard,
    encoded: &HashSet<String>,
    fallback: &[super::dispatch::PoolCandidate],
) {
    let key_name = super::api_keys::key_name_for(&state.data_dir, key_id);
    let core: Value = serde_json::from_slice(request.current.as_ref()).unwrap_or_else(|_| json!({}));
    let upstream_model = raccoon_common::resolve_model(&state.data_dir, model)
        .map(|m| m.id)
        .unwrap_or_else(|| model.to_string());
    let prepared = build_raccoon_body(&core, &upstream_model);
    let (allowed, dedicated) = super::api_keys::constraints_for(&state.data_dir, key_id)
        .and_then(|k| k.pool_constraints("raccoon"))
        .map_or((None, None), |c| (c.allowed, c.dedicated));

    let mut tried: HashSet<String> = HashSet::new();
    let mut last_err = String::from("小浣熊池无可用账号");
    let mut exhausted_status: i64 = 503;

    loop {
        if tx.is_closed() {
            state.record_usage_bucket(
                UsageBucket::Raccoon,
                model,
                "-",
                key_id,
                false,
                true,
                start_ts.elapsed().as_millis() as u64,
                0,
                0,
            );
            return;
        }
        let skip_credit = raccoon_common::is_free_model(&state.data_dir, &upstream_model);
        let Some(picked) = state
            .raccoon_pool
            .pick_excluding_constrained_ev(
                &tried,
                allowed.as_ref(),
                dedicated.as_deref(),
                skip_credit,
            )
            .map(|(p, _)| p)
        else {
            state.logger.log_request(
                "raccoon",
                "POST",
                proto.log_path(),
                model,
                true,
                exhausted_status as u16,
                "-",
                start_ts.elapsed().as_millis() as u64,
                &key_name,
                "",
                Some(&last_err),
            );
            if !fallback.is_empty()
                && !tx.is_closed()
                && super::cross_pool::continue_stream_on_next_pool(
                    state, "raccoon", fallback, request, proto, key_id, chat_id, tx, guard,
                    encoded, start_ts,
                )
            {
                return;
            }
            state.record_usage_bucket(
                UsageBucket::Raccoon,
                model,
                "-",
                key_id,
                false,
                true,
                start_ts.elapsed().as_millis() as u64,
                0,
                0,
            );
            send_stream_error(tx, proto, exhausted_status, &last_err);
            return;
        };
        tried.insert(picked.uid.clone());
        {
            let acct = state.raccoon_pool.inflight_handle(&picked.uid);
            let _ = guard.bind_account_cas(acct, state.raccoon_pool.concurrency_limit());
        }

        let creds = match state
            .raccoon_identity
            .as_ref()
            .ok_or_else(|| "小浣熊凭证回调未初始化".to_string())
            .and_then(|f| f(&picked.uid))
        {
            Ok(c) => c,
            Err(e) => {
                state.raccoon_pool.note_error(&picked.uid, ErrKind::SessionDead);
                last_err = e;
                exhausted_status = 401;
                continue;
            }
        };

        match send_raccoon_request(&creds, &prepared) {
            Err((status, body_text)) => {
                let preview: String = body_text.chars().take(200).collect();
                last_err = format!("小浣熊上游错误 (HTTP {status}): {preview}");
                exhausted_status = status as i64;
                set_last_error(state, format!("raccoon model={model} status={status} {preview}"));
                state.logger.log_request(
                    "raccoon",
                    "POST",
                    proto.log_path(),
                    model,
                    true,
                    status,
                    &picked.uid,
                    start_ts.elapsed().as_millis() as u64,
                    &key_name,
                    &creds.name,
                    Some(&last_err),
                );
                let retryable = note_status_error(state, &picked.uid, status, &body_text);
                if !retryable {
                    state.record_usage_bucket(
                        UsageBucket::Raccoon,
                        model,
                        &picked.uid,
                        key_id,
                        false,
                        true,
                        start_ts.elapsed().as_millis() as u64,
                        0,
                        0,
                    );
                    send_stream_error(tx, proto, status as i64, &last_err);
                    return;
                }
            }
            Ok(raw_reader) => {
                let checked = ModelEchoCheckReader::new(raw_reader, upstream_model.clone());
                match wb_upstream::lines_with_first_byte_timeout_interruptible(Box::new(checked)) {
                    Err(()) => {
                        state.raccoon_pool.note_error(&picked.uid, ErrKind::Server);
                        last_err = "小浣熊上游首字超时 (10s)".into();
                        exhausted_status = 504;
                        state.logger.log_request(
                            "raccoon",
                            "POST",
                            proto.log_path(),
                            model,
                            true,
                            504,
                            &picked.uid,
                            start_ts.elapsed().as_millis() as u64,
                            &key_name,
                            &creds.name,
                            Some(&last_err),
                        );
                    }
                    Ok(lines) => {
                        let (error_info, sent_any, failed_inline, up_usage) =
                            wb_sse::stream_forward_ex(
                                lines, tx, proto, chat_id, model, encoded, None,
                            );
                        let duration_ms = start_ts.elapsed().as_millis() as u64;
                        let ok = error_info.is_none() && !failed_inline;
                        let (pt, ct) = up_usage.as_ref().map(wb_sse::u64_pair).unwrap_or((0, 0));
                        let cached = up_usage
                            .as_ref()
                            .map(wb_sse::cached_tokens_of)
                            .unwrap_or(0);
                        if cached > 0 {
                            state.record_usage_cached(UsageBucket::Raccoon, cached);
                        }
                        if ok || sent_any || failed_inline {
                            state.record_usage_bucket(
                                UsageBucket::Raccoon,
                                model,
                                &picked.uid,
                                key_id,
                                ok,
                                true,
                                duration_ms,
                                pt,
                                ct,
                            );
                        }
                        if failed_inline {
                            state.logger.log_request(
                                "raccoon",
                                "POST",
                                proto.log_path(),
                                model,
                                true,
                                200,
                                &picked.uid,
                                duration_ms,
                                &key_name,
                                &creds.name,
                                Some("流内错误已透传客户端"),
                            );
                            return;
                        }
                        match error_info {
                            None => {
                                state.raccoon_pool.note_success(&picked.uid);
                                state.logger.log_request(
                                    "raccoon",
                                    "POST",
                                    proto.log_path(),
                                    model,
                                    true,
                                    200,
                                    &picked.uid,
                                    duration_ms,
                                    &key_name,
                                    &creds.name,
                                    None,
                                );
                                return;
                            }
                            Some((code, msg)) => {
                                state.raccoon_pool.note_error(&picked.uid, ErrKind::Server);
                                last_err = msg;
                                exhausted_status = if (400..=599).contains(&code) {
                                    code
                                } else {
                                    502
                                };
                                if sent_any {
                                    state.logger.log_request(
                                        "raccoon",
                                        "POST",
                                        proto.log_path(),
                                        model,
                                        true,
                                        exhausted_status as u16,
                                        &picked.uid,
                                        duration_ms,
                                        &key_name,
                                        &creds.name,
                                        Some(&last_err),
                                    );
                                    return;
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub async fn raccoon_aggregate_chat(
    state: Arc<ApiSharedState>,
    body: Vec<u8>,
    model: String,
    _stream: bool,
    start_ts: Instant,
    proto: Protocol,
    key_id: String,
    mut guard: InflightGuard,
    encoded: HashSet<String>,
) -> Response {
    let result = tokio::task::spawn_blocking(move || {
        let key_name = super::api_keys::key_name_for(&state.data_dir, &key_id);
        let core: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
        let upstream_model = raccoon_common::resolve_model(&state.data_dir, &model)
            .map(|m| m.id)
            .unwrap_or_else(|| model.clone());
        let prepared = build_raccoon_body(&core, &upstream_model);
        let chat_id = chat_id_for(proto);
        let (allowed, dedicated) = super::api_keys::constraints_for(&state.data_dir, &key_id)
            .and_then(|k| k.pool_constraints("raccoon"))
            .map_or((None, None), |c| (c.allowed, c.dedicated));

        let mut tried: HashSet<String> = HashSet::new();
        let mut last_err = String::from("小浣熊池无可用账号");
        let mut last_status: u16 = 503;

        let skip_credit = raccoon_common::is_free_model(&state.data_dir, &upstream_model);

        loop {
            let Some(picked) = state
                .raccoon_pool
                .pick_excluding_constrained_ev(
                    &tried,
                    allowed.as_ref(),
                    dedicated.as_deref(),
                    skip_credit,
                )
                .map(|(p, _)| p)
            else {
                let dur = start_ts.elapsed().as_millis() as u64;
                state.record_usage_bucket(
                    UsageBucket::Raccoon,
                    &model,
                    "-",
                    &key_id,
                    false,
                    false,
                    dur,
                    0,
                    0,
                );
                state.logger.log_request(
                    "raccoon",
                    "POST",
                    proto.log_path(),
                    &model,
                    false,
                    last_status,
                    "-",
                    dur,
                    &key_name,
                    "",
                    Some(&last_err),
                );
                return Err((last_status, last_err));
            };
            tried.insert(picked.uid.clone());
            {
                let acct = state.raccoon_pool.inflight_handle(&picked.uid);
                let _ = guard.bind_account_cas(acct, state.raccoon_pool.concurrency_limit());
            }

            let creds = match state
                .raccoon_identity
                .as_ref()
                .ok_or_else(|| "小浣熊凭证回调未初始化".to_string())
                .and_then(|f| f(&picked.uid))
            {
                Ok(c) => c,
                Err(e) => {
                    state.raccoon_pool.note_error(&picked.uid, ErrKind::SessionDead);
                    last_status = 401;
                    last_err = e;
                    continue;
                }
            };

            match send_raccoon_request(&creds, &prepared) {
                Err((status, text)) => {
                    let preview: String = text.chars().take(200).collect();
                    last_status = status;
                    last_err = format!("小浣熊上游错误 (HTTP {status}): {preview}");
                    let retryable = note_status_error(&state, &picked.uid, status, &text);
                    if !retryable {
                        let dur = start_ts.elapsed().as_millis() as u64;
                        state.record_usage_bucket(
                            UsageBucket::Raccoon,
                            &model,
                            &picked.uid,
                            &key_id,
                            false,
                            false,
                            dur,
                            0,
                            0,
                        );
                        return Err((status, last_err));
                    }
                }
                Ok(raw_reader) => {
                    let checked = ModelEchoCheckReader::new(raw_reader, upstream_model.clone());
                    let lines = BufReader::new(checked).lines().map_while(Result::ok);
                    let (resp, err) = wb_sse::aggregate(lines, &chat_id, None);
                    let dur = start_ts.elapsed().as_millis() as u64;
                    if let Some((code, msg)) = err {
                        state.raccoon_pool.note_error(&picked.uid, ErrKind::Server);
                        last_status = if (400..=599).contains(&code) {
                            code as u16
                        } else {
                            502
                        };
                        last_err = msg;
                        continue;
                    }
                    let Some(completion) = resp else {
                        state.raccoon_pool.note_error(&picked.uid, ErrKind::Server);
                        last_status = 502;
                        last_err = "小浣熊返回空响应".into();
                        continue;
                    };
                    let (pt, ct) = completion
                        .get("usage")
                        .map(wb_sse::u64_pair)
                        .unwrap_or((0, 0));
                    let cached = completion
                        .get("usage")
                        .map(wb_sse::cached_tokens_of)
                        .unwrap_or(0);
                    if cached > 0 {
                        state.record_usage_cached(UsageBucket::Raccoon, cached);
                    }
                    state.raccoon_pool.note_success(&picked.uid);
                    state.record_usage_bucket(
                        UsageBucket::Raccoon,
                        &model,
                        &picked.uid,
                        &key_id,
                        true,
                        false,
                        dur,
                        pt,
                        ct,
                    );
                    state.logger.log_request(
                        "raccoon",
                        "POST",
                        proto.log_path(),
                        &model,
                        false,
                        200,
                        &picked.uid,
                        dur,
                        &key_name,
                        &creds.name,
                        None,
                    );
                    return Ok(project_completion(proto, completion, &model, &encoded));
                }
            }
        }
    })
    .await;

    match result {
        Ok(Ok(val)) => (StatusCode::OK, axum::Json(val)).into_response(),
        Ok(Err((code, msg))) => {
            let status = StatusCode::from_u16(code).unwrap_or(StatusCode::BAD_GATEWAY);
            match proto {
                Protocol::Anthropic => anthropic_error(status, "api_error", &msg),
                _ => openai_error(status, "upstream_error", &msg),
            }
        }
        Err(_) => internal_error_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn build_body_normalizes_developer_role_and_sets_stream_options() {
        let payload = json!({
            "model": "old",
            "messages": [
                {"role": "developer", "content": "sys"},
                {"role": "user", "content": "hi"}
            ]
        });
        let out: Value = serde_json::from_slice(&build_raccoon_body(&payload, "SenseChat-Pro")).unwrap();
        assert_eq!(out["model"], "SenseChat-Pro");
        assert_eq!(out["stream"], true);
        assert_eq!(out["stream_options"]["include_usage"], true);
        assert_eq!(out["messages"][0]["role"], "system");
    }

    #[test]
    fn model_echo_check_catches_silent_fallback() {
        let mismatch_sse = concat!(
            "data: {\"id\":\"1\",\"object\":\"chat.completion.chunk\",\"model\":\"default-fallback\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi\"}}]}\n\n",
            "data: [DONE]\n\n"
        );
        let reader = ModelEchoCheckReader::new(
            Cursor::new(mismatch_sse.as_bytes()),
            "SenseChat-Pro".into(),
        );
        let lines = BufReader::new(reader).lines().map_while(Result::ok);
        let (resp, err) = wb_sse::aggregate(lines, "c1", None);
        assert!(resp.is_none());
        let (code, msg) = err.expect("回显不一致必须报错");
        assert_eq!(code, 502);
        assert!(msg.contains("回显不一致"));

        let ok_sse = concat!(
            "data: {\"id\":\"1\",\"object\":\"chat.completion.chunk\",\"model\":\"sensechat-pro\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\n",
            "data: [DONE]\n\n"
        );
        let reader_ok = ModelEchoCheckReader::new(
            Cursor::new(ok_sse.as_bytes()),
            "SenseChat-Pro".into(),
        );
        let lines_ok = BufReader::new(reader_ok).lines().map_while(Result::ok);
        let (resp_ok, err_ok) = wb_sse::aggregate(lines_ok, "c2", None);
        assert!(err_ok.is_none());
        assert_eq!(resp_ok.unwrap()["choices"][0]["message"]["content"], "ok");
    }
}
