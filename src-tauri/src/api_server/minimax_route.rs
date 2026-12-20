//! MiniMax Code 上游执行路径（Anthropic Messages 协议 + OAuth 401 自动续期）。
//!
//! 协议要点（对齐官方开源桌面端 `MiniMax-AI/minimax-code`）：
//! - 端点：`POST {mavis_host}/mavis/api/v1/llm/v1/messages`（cn=`agent.minimax.cn` / en=`agent.minimax.io`）
//! - 头：`Authorization: Bearer <access>`、`anthropic-version: 2023-06-01`、`User-Agent: MiniMaxAgent`、
//!   `X-Mavis-Agent-Id: main`、`X-Mavis-Timezone-Offset`
//! - 思考模式：`MiniMax-M3` / `MiniMax-M3.1-Flash` / `MiniMax-M4` 未显式传 `thinking` 时注入
//!   `{"type":"adaptive"}`，避免上游回 400 (2013)。
//! - 流转换：`AnthropicToOpenAiReader` 将 Anthropic Messages SSE 转为标准 OpenAI SSE 字节流，
//!   复用 `wb_sse::stream_forward_ex` 与 `wb_sse::aggregate`，从而自动覆盖
//!   `/v1/chat/completions`、`/v1/messages`、`/v1/responses` 与跨池移交。

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::io::{BufRead, BufReader, Read};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use chrono::Local;
use serde_json::{json, Value};
use tokio_stream::wrappers::ReceiverStream;

use super::routes::{anthropic_error, openai_error, project_completion, send_stream_error, Protocol};
use super::usage::UsageBucket;
use super::{wb_sse, wb_upstream, ApiSharedState, ErrKind, InflightGuard};
use crate::tasks::minimax_common::{self, MiniMaxCreds};

const ANTHROPIC_VERSION: &str = "2023-06-01";
const USER_AGENT: &str = "MiniMaxAgent";
const DEFAULT_MAX_TOKENS: u64 = 8192;
const THINKING_SIGNATURE: &str = "minimax";

fn minimax_agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_read(Duration::from_secs(300))
        .timeout_write(Duration::from_secs(30))
        .timeout_connect(Duration::from_secs(10))
        .max_idle_connections(20)
        .max_idle_connections_per_host(20)
        .build()
}

fn requires_adaptive_thinking(model: &str) -> bool {
    matches!(
        model.trim().to_ascii_lowercase().as_str(),
        "minimax-m3" | "minimax-m3.1-flash" | "minimax-m4"
    )
}

fn system_blocks(content: &Value) -> Vec<Value> {
    match content {
        Value::String(s) if !s.is_empty() => vec![json!({"type": "text", "text": s})],
        Value::Array(items) => items
            .iter()
            .filter_map(|item| {
                let text = item.get("text").and_then(Value::as_str)?;
                let marker = item.get("cache_control");
                if text.is_empty() && marker.is_none() {
                    return None;
                }
                let mut block = json!({"type": "text", "text": text});
                if let Some(m) = marker {
                    block["cache_control"] = m.clone();
                }
                Some(block)
            })
            .collect(),
        _ => Vec::new(),
    }
}

fn combine_system(parts: &[Value]) -> Option<Value> {
    let groups: Vec<Vec<Value>> = parts
        .iter()
        .map(system_blocks)
        .filter(|g| !g.is_empty())
        .collect();
    if groups.is_empty() {
        return None;
    }
    let has_cache = groups
        .iter()
        .flatten()
        .any(|b| b.get("cache_control").is_some());
    if has_cache {
        let mut combined = Vec::new();
        for group in groups {
            if !combined.is_empty() {
                combined.push(json!({"type": "text", "text": "\n"}));
            }
            combined.extend(group);
        }
        Some(Value::Array(combined))
    } else {
        let joined = groups
            .into_iter()
            .map(|g| {
                g.into_iter()
                    .filter_map(|b| b.get("text").and_then(Value::as_str).map(str::to_owned))
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        Some(Value::String(joined))
    }
}

fn image_block(val: &Value) -> Option<Value> {
    let url = val
        .get("url")
        .and_then(Value::as_str)
        .or_else(|| val.as_str())?;
    if url.is_empty() {
        return None;
    }
    if let Some(rest) = url.strip_prefix("data:") {
        let (header, data) = rest.split_once(',')?;
        let media = header
            .split(';')
            .next()
            .filter(|s| !s.is_empty())
            .unwrap_or("image/png");
        Some(json!({
            "type": "image",
            "source": { "type": "base64", "media_type": media, "data": data }
        }))
    } else {
        Some(json!({
            "type": "image",
            "source": { "type": "url", "url": url }
        }))
    }
}

fn content_blocks(content: &Value) -> Vec<Value> {
    match content {
        Value::String(s) if !s.is_empty() => vec![json!({"type": "text", "text": s})],
        Value::Array(parts) => {
            let mut out = Vec::new();
            for part in parts {
                let kind = part.get("type").and_then(Value::as_str).unwrap_or("");
                let marker = part.get("cache_control");
                match kind {
                    "text" => {
                        if let Some(text) = part.get("text").and_then(Value::as_str) {
                            if !text.is_empty() || marker.is_some() {
                                let mut b = json!({"type": "text", "text": text});
                                if let Some(m) = marker {
                                    b["cache_control"] = m.clone();
                                }
                                out.push(b);
                            }
                        }
                    }
                    "image_url" => {
                        if let Some(mut img) = part.get("image_url").and_then(image_block) {
                            if let Some(m) = marker {
                                img["cache_control"] = m.clone();
                            }
                            out.push(img);
                        }
                    }
                    _ => {}
                }
            }
            out
        }
        _ => Vec::new(),
    }
}

fn tool_result_content(content: &Value) -> Value {
    let blocks = content_blocks(content);
    if blocks.is_empty() {
        return Value::String(String::new());
    }
    let plain = blocks.iter().all(|b| {
        b.get("type").and_then(Value::as_str) == Some("text") && b.get("cache_control").is_none()
    });
    if plain {
        let joined = blocks
            .iter()
            .filter_map(|b| b.get("text").and_then(Value::as_str))
            .collect::<String>();
        Value::String(joined)
    } else {
        Value::Array(blocks)
    }
}

fn parse_tool_input(args: Option<&Value>) -> Value {
    match args {
        Some(Value::Object(map)) => Value::Object(map.clone()),
        Some(Value::String(s)) if !s.trim().is_empty() => serde_json::from_str::<Value>(s)
            .ok()
            .filter(Value::is_object)
            .unwrap_or_else(|| json!({})),
        _ => json!({}),
    }
}

fn convert_tools(raw: Option<&Value>) -> Vec<Value> {
    let Some(items) = raw.and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in items {
        let Some(func) = item.get("function").filter(|v| v.is_object()) else {
            continue;
        };
        let Some(name) = func
            .get("name")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let schema = func
            .get("parameters")
            .filter(|v| v.is_object())
            .cloned()
            .unwrap_or_else(|| json!({"type": "object", "properties": {}}));
        let mut tool = json!({
            "name": name,
            "input_schema": schema,
        });
        if let Some(desc) = func.get("description").and_then(Value::as_str) {
            tool["description"] = json!(desc);
        }
        if let Some(m) = item.get("cache_control") {
            tool["cache_control"] = m.clone();
        }
        out.push(tool);
    }
    out
}

fn convert_tool_choice(raw: Option<&Value>) -> Option<Value> {
    let raw = raw?;
    if let Some(s) = raw.as_str() {
        return match s {
            "auto" => Some(json!({"type": "auto"})),
            "required" => Some(json!({"type": "any"})),
            _ => None,
        };
    }
    let name = raw
        .get("function")
        .and_then(|f| f.get("name"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())?;
    Some(json!({"type": "tool", "name": name}))
}

/// 将网关内部标准 OpenAI Chat Completions 请求体翻译为 MiniMax Anthropic Messages 请求体。
pub(crate) fn build_anthropic_body(payload: &Value, model: &str) -> Vec<u8> {
    let raw_messages = payload
        .get("messages")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);

    let mut system_parts: Vec<Value> = Vec::new();
    let mut mapped: Vec<Value> = Vec::new();
    let mut in_prefix = true;

    for item in raw_messages {
        let role = item.get("role").and_then(Value::as_str).unwrap_or("user");
        if matches!(role, "system" | "developer") && in_prefix {
            if let Some(c) = item.get("content") {
                system_parts.push(c.clone());
            }
            continue;
        }
        in_prefix = false;

        let msg: Option<Value> = match role {
            "tool" => {
                let tool_id = item
                    .get("tool_call_id")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let mut block = json!({
                    "type": "tool_result",
                    "tool_use_id": tool_id,
                    "content": tool_result_content(item.get("content").unwrap_or(&Value::Null)),
                });
                if let Some(m) = item.get("cache_control") {
                    block["cache_control"] = m.clone();
                }
                Some(json!({"role": "user", "content": [block]}))
            }
            "assistant" => {
                let mut blocks = Vec::new();
                if let Some(reasoning) = item
                    .get("reasoning_content")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    blocks.push(json!({
                        "type": "thinking",
                        "thinking": reasoning,
                        "signature": THINKING_SIGNATURE,
                    }));
                }
                if let Some(c) = item.get("content") {
                    blocks.extend(content_blocks(c));
                }
                if let Some(tcs) = item.get("tool_calls").and_then(Value::as_array) {
                    for tc in tcs {
                        let func = tc.get("function");
                        let Some(name) = func
                            .and_then(|f| f.get("name"))
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                        else {
                            continue;
                        };
                        let id = tc.get("id").and_then(Value::as_str).unwrap_or("call");
                        let mut b = json!({
                            "type": "tool_use",
                            "id": id,
                            "name": name,
                            "input": parse_tool_input(func.and_then(|f| f.get("arguments"))),
                        });
                        if let Some(m) = tc.get("cache_control") {
                            b["cache_control"] = m.clone();
                        }
                        blocks.push(b);
                    }
                }
                (!blocks.is_empty()).then(|| json!({"role": "assistant", "content": blocks}))
            }
            _ => {
                let blocks = item.get("content").map(content_blocks).unwrap_or_default();
                (!blocks.is_empty()).then(|| json!({"role": "user", "content": blocks}))
            }
        };

        let Some(msg) = msg else { continue };
        let merge = mapped.last().is_some_and(|prev| {
            prev.get("role") == msg.get("role")
                && prev.get("content").is_some_and(Value::is_array)
                && msg.get("content").is_some_and(Value::is_array)
        });
        if merge {
            if let (Some(dst), Some(src)) = (
                mapped
                    .last_mut()
                    .and_then(|p| p.get_mut("content"))
                    .and_then(Value::as_array_mut),
                msg.get("content").and_then(Value::as_array),
            ) {
                dst.extend(src.iter().cloned());
            }
        } else {
            mapped.push(msg);
        }
    }

    let max_tokens = payload
        .get("max_completion_tokens")
        .or_else(|| payload.get("max_tokens"))
        .and_then(Value::as_u64)
        .filter(|&n| n > 0)
        .unwrap_or(DEFAULT_MAX_TOKENS);

    let mut body = json!({
        "model": model,
        "messages": mapped,
        "max_tokens": max_tokens,
        "stream": true,
    });

    if let Some(sys) = combine_system(&system_parts) {
        body["system"] = sys;
    }
    for key in ["temperature", "top_p"] {
        if let Some(v) = payload.get(key).filter(|v| v.is_number()) {
            body[key] = v.clone();
        }
    }
    if let Some(stop) = payload.get("stop") {
        let seqs: Vec<String> = match stop {
            Value::String(s) if !s.is_empty() => vec![s.clone()],
            Value::Array(arr) => arr
                .iter()
                .filter_map(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect(),
            _ => Vec::new(),
        };
        if !seqs.is_empty() {
            body["stop_sequences"] = json!(seqs);
        }
    }

    let tools_disabled = payload.get("tool_choice").and_then(Value::as_str) == Some("none");
    if !tools_disabled {
        let tools = convert_tools(payload.get("tools"));
        if !tools.is_empty() {
            body["tools"] = Value::Array(tools);
        }
        if let Some(choice) = convert_tool_choice(payload.get("tool_choice")) {
            body["tool_choice"] = choice;
        }
    }

    if let Some(thinking) = payload.get("thinking").filter(|v| v.is_object()) {
        body["thinking"] = thinking.clone();
    } else if requires_adaptive_thinking(model) {
        body["thinking"] = json!({"type": "adaptive"});
    }

    body.to_string().into_bytes()
}

struct PendingTool {
    seq: usize,
    id: String,
    name: String,
    args: String,
}

/// 将上游 Anthropic Messages SSE 流实时翻译为 OpenAI Chat Completions SSE 字节流，
/// 供 `wb_sse::stream_forward_ex` / `wb_sse::aggregate` 统一消费。
pub(crate) struct AnthropicToOpenAiReader<R: Read> {
    inner: BufReader<R>,
    out_buf: VecDeque<u8>,
    chat_id: String,
    model: String,
    input_tokens: u64,
    output_tokens: u64,
    cached_tokens: u64,
    cache_creation_tokens: u64,
    finish_reason: Option<String>,
    tools: BTreeMap<i64, PendingTool>,
    tool_seq: usize,
    emitted_any_content: bool,
    finished: bool,
}

impl<R: Read> AnthropicToOpenAiReader<R> {
    pub(crate) fn new(reader: R, chat_id: String, model: String) -> Self {
        Self {
            inner: BufReader::new(reader),
            out_buf: VecDeque::new(),
            chat_id,
            model,
            input_tokens: 0,
            output_tokens: 0,
            cached_tokens: 0,
            cache_creation_tokens: 0,
            finish_reason: None,
            tools: BTreeMap::new(),
            tool_seq: 0,
            emitted_any_content: false,
            finished: false,
        }
    }

    fn push_str(&mut self, s: &str) {
        self.out_buf.extend(s.as_bytes());
    }

    fn push_chunk(&mut self, delta: Value, finish: Option<&str>, usage: Option<Value>) {
        let mut obj = json!({
            "id": self.chat_id,
            "object": "chat.completion.chunk",
            "model": self.model,
            "choices": [{
                "index": 0,
                "delta": delta,
                "finish_reason": finish,
            }]
        });
        if let Some(u) = usage {
            obj["usage"] = u;
        }
        self.push_str(&format!("data: {obj}\n\n"));
    }

    fn read_usage(&mut self, raw: Option<&Value>) {
        let Some(u) = raw.and_then(Value::as_object) else {
            return;
        };
        if let Some(n) = u.get("input_tokens").and_then(Value::as_u64) {
            self.input_tokens = n;
        }
        if let Some(n) = u.get("output_tokens").and_then(Value::as_u64) {
            self.output_tokens = n;
        }
        if let Some(n) = u.get("cache_read_input_tokens").and_then(Value::as_u64) {
            self.cached_tokens = n;
        }
        if let Some(n) = u.get("cache_creation_input_tokens").and_then(Value::as_u64) {
            self.cache_creation_tokens = n;
        }
    }

    fn flush_tool(&mut self, idx: i64) {
        let Some(tool) = self.tools.remove(&idx) else {
            return;
        };
        self.emitted_any_content = true;
        let args = if tool.args.is_empty() {
            "{}".to_string()
        } else {
            tool.args
        };
        self.push_chunk(
            json!({
                "tool_calls": [{
                    "index": tool.seq,
                    "id": tool.id,
                    "type": "function",
                    "function": {
                        "name": tool.name,
                        "arguments": args,
                    }
                }]
            }),
            None,
            None,
        );
    }

    fn emit_finish(&mut self) {
        if self.finished {
            return;
        }
        self.finished = true;
        let pending_keys: Vec<i64> = self.tools.keys().copied().collect();
        for k in pending_keys {
            self.flush_tool(k);
        }
        let reason = self.finish_reason.clone().unwrap_or_else(|| "stop".into());
        let mut usage = json!({
            "prompt_tokens": self.input_tokens,
            "completion_tokens": self.output_tokens,
            "total_tokens": self.input_tokens + self.output_tokens,
        });
        if self.cached_tokens > 0 {
            usage["prompt_tokens_details"] = json!({"cached_tokens": self.cached_tokens});
        }
        if self.cache_creation_tokens > 0 {
            usage["cache_creation_input_tokens"] = json!(self.cache_creation_tokens);
        }
        self.push_chunk(json!({}), Some(&reason), Some(usage));
        self.push_str("data: [DONE]\n\n");
    }

    fn handle_event(&mut self, payload: &Value) {
        let kind = payload.get("type").and_then(Value::as_str).unwrap_or("");
        match kind {
            "message_start" => {
                let usage = payload.get("message").and_then(|m| m.get("usage"));
                self.read_usage(usage);
                // 注释行满足首字超时但不触发 sent_any（若后续紧跟 error 事件仍可换号）
                self.push_str(": minimax-start\n");
            }
            "content_block_start" => {
                if let Some(block) = payload.get("content_block") {
                    if block.get("type").and_then(Value::as_str) == Some("tool_use") {
                        let idx = payload.get("index").and_then(Value::as_i64).unwrap_or(-1);
                        let seq = self.tool_seq;
                        self.tool_seq += 1;
                        self.tools.insert(
                            idx,
                            PendingTool {
                                seq,
                                id: block
                                    .get("id")
                                    .and_then(Value::as_str)
                                    .unwrap_or("call")
                                    .to_string(),
                                name: block
                                    .get("name")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_string(),
                                args: String::new(),
                            },
                        );
                    }
                }
            }
            "content_block_delta" => {
                let Some(delta) = payload.get("delta") else {
                    return;
                };
                if let Some(text) = delta.get("text").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                    self.emitted_any_content = true;
                    self.push_chunk(json!({"content": text}), None, None);
                } else if let Some(thinking) = delta
                    .get("thinking")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    self.emitted_any_content = true;
                    self.push_chunk(json!({"reasoning_content": thinking}), None, None);
                } else if let Some(partial) = delta.get("partial_json").and_then(Value::as_str) {
                    let idx = payload.get("index").and_then(Value::as_i64).unwrap_or(-1);
                    if let Some(tool) = self.tools.get_mut(&idx) {
                        tool.args.push_str(partial);
                    }
                }
            }
            "content_block_stop" => {
                let idx = payload.get("index").and_then(Value::as_i64).unwrap_or(-1);
                self.flush_tool(idx);
            }
            "message_delta" => {
                if let Some(reason) = payload
                    .get("delta")
                    .and_then(|d| d.get("stop_reason"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    let mapped = match reason {
                        "end_turn" | "stop_sequence" => "stop",
                        "max_tokens" => "length",
                        "tool_use" => "tool_calls",
                        _ => "stop",
                    };
                    self.finish_reason = Some(mapped.to_string());
                }
                self.read_usage(payload.get("usage"));
            }
            "message_stop" => {
                self.emit_finish();
            }
            "error" => {
                let msg = payload
                    .get("error")
                    .and_then(|e| e.get("message"))
                    .and_then(Value::as_str)
                    .unwrap_or("MiniMax upstream stream error");
                self.push_str(&format!(
                    "data: {}\n\n",
                    json!({"error": {"code": 500, "message": msg}})
                ));
                self.finished = true;
            }
            _ => {}
        }
    }

    fn fill_next(&mut self) -> std::io::Result<()> {
        let mut line = String::new();
        while self.out_buf.is_empty() && !self.finished {
            line.clear();
            let n = self.inner.read_line(&mut line)?;
            if n == 0 {
                if self.emitted_any_content || !self.tools.is_empty() {
                    self.emit_finish();
                } else {
                    self.finished = true;
                }
                break;
            }
            let trimmed = line.trim();
            if let Some(data) = trimmed.strip_prefix("data:") {
                let data = data.trim();
                if data.is_empty() || data == "[DONE]" {
                    continue;
                }
                if let Ok(val) = serde_json::from_str::<Value>(data) {
                    self.handle_event(&val);
                }
            }
        }
        Ok(())
    }
}

impl<R: Read> Read for AnthropicToOpenAiReader<R> {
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

fn send_minimax_request(
    creds: &MiniMaxCreds,
    body: &[u8],
) -> Result<Box<dyn Read + Send>, (u16, String)> {
    let url = format!("{}/mavis/api/v1/llm/v1/messages", creds.mavis_host);
    let offset = Local::now().offset().local_minus_utc().to_string();
    let resp = minimax_agent()
        .post(&url)
        .set("Authorization", &format!("Bearer {}", creds.access_token))
        .set("Content-Type", "application/json")
        .set("Accept", "text/event-stream")
        .set("User-Agent", USER_AGENT)
        .set("anthropic-version", ANTHROPIC_VERSION)
        .set("X-Mavis-Agent-Id", "main")
        .set("X-Mavis-Timezone-Offset", &offset)
        .send_bytes(body);
    match resp {
        Ok(r) => Ok(Box::new(r.into_reader())),
        Err(ureq::Error::Status(code, r)) => {
            let text = r.into_string().unwrap_or_default();
            Err((code, text))
        }
        Err(e) => Err((502, format!("MiniMax 上游连接失败: {e}"))),
    }
}

fn send_with_auto_refresh(
    state: &ApiSharedState,
    uid: &str,
    body: &[u8],
) -> Result<(MiniMaxCreds, Box<dyn Read + Send>), (u16, String)> {
    let load = state
        .minimax_identity
        .as_ref()
        .ok_or_else(|| (503, "MiniMax 凭证解析回调未初始化".to_string()))?;
    let mut creds = load(uid).map_err(|e| (401, e))?;
    match send_minimax_request(&creds, body) {
        Ok(reader) => Ok((creds, reader)),
        Err((401, msg)) if creds.has_refresh_token => {
            if let Some(ref refresh) = state.minimax_refresh {
                match refresh(uid, &creds.access_token) {
                    Ok(fresh) => {
                        creds = fresh;
                        send_minimax_request(&creds, body).map(|r| (creds, r))
                    }
                    Err(re) => Err((401, format!("{msg}（续期失败: {re}）"))),
                }
            } else {
                Err((401, msg))
            }
        }
        Err(e) => Err(e),
    }
}

fn note_status_error(state: &ApiSharedState, uid: &str, status: u16) -> bool {
    match status {
        401 => {
            state.minimax_pool.note_error(uid, ErrKind::SessionDead);
            true
        }
        403 => {
            state.minimax_pool.note_error(uid, ErrKind::Forbidden);
            true
        }
        402 => {
            state.minimax_pool.note_error(uid, ErrKind::HardCredit);
            true
        }
        429 => {
            state.minimax_pool.note_error(uid, ErrKind::SoftRate);
            true
        }
        500..=599 => {
            state.minimax_pool.note_error(uid, ErrKind::Server);
            true
        }
        _ => false, // 400/404/413/422 等请求级错误不冷却账号、直接返回客户端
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

/// MiniMax 流式对话入口（由 `routes.rs::dispatch_stream` 调用）。
#[allow(clippy::too_many_arguments)]
pub(super) fn minimax_stream_chat(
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
        run_minimax_stream(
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

/// MiniMax 流式执行核心（也供 `cross_pool::continue_stream_on_next_pool` 跨池移交复用）。
#[allow(clippy::too_many_arguments)]
pub(super) fn run_minimax_stream(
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
    let upstream_model = minimax_common::resolve_model(&state.data_dir, model)
        .map(|m| m.id)
        .unwrap_or_else(|| model.to_string());
    let prepared = build_anthropic_body(&core, &upstream_model);
    let (allowed, dedicated) = super::api_keys::constraints_for(&state.data_dir, key_id)
        .and_then(|k| k.pool_constraints("minimax"))
        .map_or((None, None), |c| (c.allowed, c.dedicated));

    let mut tried: HashSet<String> = HashSet::new();
    let mut last_err = String::from("MiniMax 池无可用账号");
    let mut exhausted_status: i64 = 503;

    loop {
        if tx.is_closed() {
            state.record_usage_bucket(
                UsageBucket::MiniMax,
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
        let skip_credit = minimax_common::is_free_model(&upstream_model);
        let Some(picked) = state
            .minimax_pool
            .pick_excluding_constrained_ev(
                &tried,
                allowed.as_ref(),
                dedicated.as_deref(),
                skip_credit,
            )
            .map(|(p, _)| p)
        else {
            state.logger.log_request(
                "minimax",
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
                    state, "minimax", fallback, request, proto, key_id, chat_id, tx, guard,
                    encoded, start_ts,
                )
            {
                return;
            }
            state.record_usage_bucket(
                UsageBucket::MiniMax,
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
            let acct = state.minimax_pool.inflight_handle(&picked.uid);
            let _ = guard.bind_account_cas(acct, state.minimax_pool.concurrency_limit());
        }

        match send_with_auto_refresh(state, &picked.uid, &prepared) {
            Err((status, body_text)) => {
                let preview: String = body_text.chars().take(200).collect();
                last_err = format!("MiniMax 上游错误 (HTTP {status}): {preview}");
                exhausted_status = status as i64;
                set_last_error(state, format!("minimax model={model} status={status} {preview}"));
                state.logger.log_request(
                    "minimax",
                    "POST",
                    proto.log_path(),
                    model,
                    true,
                    status,
                    &picked.uid,
                    start_ts.elapsed().as_millis() as u64,
                    &key_name,
                    &picked.uid,
                    Some(&last_err),
                );
                let retryable = note_status_error(state, &picked.uid, status);
                if !retryable {
                    state.record_usage_bucket(
                        UsageBucket::MiniMax,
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
            Ok((creds, raw_reader)) => {
                let bridge = AnthropicToOpenAiReader::new(
                    raw_reader,
                    chat_id.to_string(),
                    upstream_model.clone(),
                );
                match wb_upstream::lines_with_first_byte_timeout_interruptible(Box::new(bridge)) {
                    Err(()) => {
                        state.minimax_pool.note_error(&picked.uid, ErrKind::Server);
                        last_err = "MiniMax 上游首字超时 (10s)".into();
                        exhausted_status = 504;
                        state.logger.log_request(
                            "minimax",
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
                            state.record_usage_cached(UsageBucket::MiniMax, cached);
                        }
                        if ok || sent_any || failed_inline {
                            state.record_usage_bucket(
                                UsageBucket::MiniMax,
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
                                "minimax",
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
                                state.minimax_pool.note_success(&picked.uid);
                                state.logger.log_request(
                                    "minimax",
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
                                state.minimax_pool.note_error(&picked.uid, ErrKind::Server);
                                last_err = msg;
                                exhausted_status = if (400..=599).contains(&code) {
                                    code
                                } else {
                                    502
                                };
                                if sent_any {
                                    state.logger.log_request(
                                        "minimax",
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

/// MiniMax 非流式对话入口（聚合并按客户端协议投影输出）。
#[allow(clippy::too_many_arguments)]
pub async fn minimax_aggregate_chat(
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
        let upstream_model = minimax_common::resolve_model(&state.data_dir, &model)
            .map(|m| m.id)
            .unwrap_or_else(|| model.clone());
        let prepared = build_anthropic_body(&core, &upstream_model);
        let chat_id = chat_id_for(proto);
        let (allowed, dedicated) = super::api_keys::constraints_for(&state.data_dir, &key_id)
            .and_then(|k| k.pool_constraints("minimax"))
            .map_or((None, None), |c| (c.allowed, c.dedicated));

        let mut tried: HashSet<String> = HashSet::new();
        let mut last_err = String::from("MiniMax 池无可用账号");
        let mut last_status: u16 = 503;

        let skip_credit = minimax_common::is_free_model(&upstream_model);

        loop {
            let Some(picked) = state
                .minimax_pool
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
                    UsageBucket::MiniMax,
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
                    "minimax",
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
                let acct = state.minimax_pool.inflight_handle(&picked.uid);
                let _ = guard.bind_account_cas(acct, state.minimax_pool.concurrency_limit());
            }

            match send_with_auto_refresh(&state, &picked.uid, &prepared) {
                Err((status, text)) => {
                    let preview: String = text.chars().take(200).collect();
                    last_status = status;
                    last_err = format!("MiniMax 上游错误 (HTTP {status}): {preview}");
                    let retryable = note_status_error(&state, &picked.uid, status);
                    if !retryable {
                        let dur = start_ts.elapsed().as_millis() as u64;
                        state.record_usage_bucket(
                            UsageBucket::MiniMax,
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
                Ok((creds, raw_reader)) => {
                    let bridge = AnthropicToOpenAiReader::new(
                        raw_reader,
                        chat_id.clone(),
                        upstream_model.clone(),
                    );
                    let lines = BufReader::new(bridge)
                        .lines()
                        .map_while(Result::ok);
                    let (resp, err) = wb_sse::aggregate(lines, &chat_id, None);
                    let dur = start_ts.elapsed().as_millis() as u64;
                    if let Some((code, msg)) = err {
                        state.minimax_pool.note_error(&picked.uid, ErrKind::Server);
                        last_status = if (400..=599).contains(&code) {
                            code as u16
                        } else {
                            502
                        };
                        last_err = msg;
                        continue;
                    }
                    let Some(completion) = resp else {
                        state.minimax_pool.note_error(&picked.uid, ErrKind::Server);
                        last_status = 502;
                        last_err = "MiniMax 返回空响应".into();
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
                        state.record_usage_cached(UsageBucket::MiniMax, cached);
                    }
                    state.minimax_pool.note_success(&picked.uid);
                    state.record_usage_bucket(
                        UsageBucket::MiniMax,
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
                        "minimax",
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
    fn build_body_injects_adaptive_thinking_and_merges_messages() {
        let payload = json!({
            "model": "MiniMax-M4",
            "messages": [
                {"role": "system", "content": "sys1"},
                {"role": "developer", "content": "sys2"},
                {"role": "user", "content": "hi"},
                {"role": "assistant", "reasoning_content": "plan", "content": "", "tool_calls": [
                    {"id": "call_1", "type": "function", "function": {"name": "read", "arguments": "{\"path\":\"a.rs\"}"}}
                ]},
                {"role": "tool", "tool_call_id": "call_1", "content": "ok"},
                {"role": "user", "content": "next"}
            ],
            "tools": [
                {"type": "function", "function": {"name": "read", "description": "Read", "parameters": {"type": "object"}}}
            ],
            "tool_choice": "required"
        });
        let raw = build_anthropic_body(&payload, "MiniMax-M4");
        let body: Value = serde_json::from_slice(&raw).unwrap();
        assert_eq!(body["system"], "sys1\nsys2");
        assert_eq!(body["thinking"]["type"], "adaptive");
        assert_eq!(body["stream"], true);
        assert_eq!(body["tool_choice"]["type"], "any");
        // tool_result + follow-up user merged into single user message
        let msgs = body["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 3);
        assert_eq!(msgs[1]["content"][0]["type"], "thinking");
        assert_eq!(msgs[1]["content"][1]["type"], "tool_use");
        assert_eq!(msgs[2]["role"], "user");
        assert_eq!(msgs[2]["content"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn build_body_respects_tool_choice_none_and_explicit_thinking() {
        let payload = json!({
            "messages": [{"role": "user", "content": "hi"}],
            "tools": [{"type": "function", "function": {"name": "ping"}}],
            "tool_choice": "none",
            "thinking": {"type": "enabled", "budget_tokens": 2048}
        });
        let body: Value = serde_json::from_slice(&build_anthropic_body(&payload, "MiniMax-M3.1-Flash")).unwrap();
        assert!(body.get("tools").is_none());
        assert_eq!(body["thinking"]["budget_tokens"], 2048);
    }

    #[test]
    fn anthropic_sse_bridge_converts_text_thinking_tools_and_usage() {
        let sse = concat!(
            "event: message_start\n",
            "data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":120,\"cache_read_input_tokens\":40}}}\n\n",
            "event: content_block_start\n",
            "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"thinking\"}}\n\n",
            "event: content_block_delta\n",
            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"let me think\"}}\n\n",
            "event: content_block_delta\n",
            "data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"text_delta\",\"text\":\"hello \"}}\n\n",
            "event: content_block_delta\n",
            "data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"text_delta\",\"text\":\"world\"}}\n\n",
            "event: content_block_start\n",
            "data: {\"type\":\"content_block_start\",\"index\":2,\"content_block\":{\"type\":\"tool_use\",\"id\":\"tu_1\",\"name\":\"ls\"}}\n\n",
            "event: content_block_delta\n",
            "data: {\"type\":\"content_block_delta\",\"index\":2,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"dir\\\":\"}}\n\n",
            "event: content_block_delta\n",
            "data: {\"type\":\"content_block_delta\",\"index\":2,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"\\\".\\\"}\"}}\n\n",
            "event: content_block_stop\n",
            "data: {\"type\":\"content_block_stop\",\"index\":2}\n\n",
            "event: message_delta\n",
            "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"},\"usage\":{\"output_tokens\":35}}\n\n",
            "event: message_stop\n",
            "data: {\"type\":\"message_stop\"}\n\n",
        );
        let reader = AnthropicToOpenAiReader::new(
            Cursor::new(sse.as_bytes()),
            "chatcmpl-test".into(),
            "MiniMax-M4".into(),
        );
        let lines = BufReader::new(reader).lines().map_while(Result::ok);
        let (resp, err) = wb_sse::aggregate(lines, "chatcmpl-test", None);
        assert!(err.is_none());
        let resp = resp.unwrap();
        assert_eq!(resp["choices"][0]["message"]["content"], "hello world");
        assert_eq!(resp["choices"][0]["message"]["reasoning_content"], "let me think");
        assert_eq!(resp["choices"][0]["message"]["tool_calls"][0]["function"]["name"], "ls");
        assert_eq!(resp["choices"][0]["message"]["tool_calls"][0]["function"]["arguments"], "{\"dir\":\".\"}");
        assert_eq!(resp["choices"][0]["finish_reason"], "tool_calls");
        assert_eq!(resp["usage"]["prompt_tokens"], 120);
        assert_eq!(resp["usage"]["completion_tokens"], 35);
    }
}
