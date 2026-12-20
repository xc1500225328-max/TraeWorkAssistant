//! 设备授权私有材料只保存在内存中，state 在终态消费。

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use p256::elliptic_curve::rand_core::{OsRng, RngCore};
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use tauri::State;

use crate::commands::api_server::{sync_minimax_pool_if_running, ApiServerRuntime};
use crate::state::AppState;
use crate::tasks::minimax_common::{self as mm, text, MiniMaxAccountView};

#[derive(Serialize)]
pub struct MiniMaxOAuthSession {
    pub state: String,
    pub auth_url: String,
    pub user_code: String,
    pub interval: u64,
    pub region: String,
}

#[derive(Serialize)]
pub struct MiniMaxOAuthPollResult {
    pub status: String,
    pub message: String,
    pub interval: u64,
    pub account: Option<MiniMaxAccountView>,
}

fn result(status: &str, message: &str, interval: u64) -> MiniMaxOAuthPollResult {
    MiniMaxOAuthPollResult {
        status: status.into(),
        message: message.into(),
        interval,
        account: None,
    }
}

struct Pending {
    region: String,
    verifier: String,
    code: String,
    poll_by_user_code: bool,
    interval: u64,
}

struct Entry {
    deadline: Instant,
    // 轮询期间取走载荷，避免同一 state 并发兑换，网络调用不阻塞其他登录。
    pending: Option<Pending>,
}

static SESSIONS: LazyLock<Mutex<HashMap<String, Entry>>> = LazyLock::new(Default::default);

fn random_code() -> Result<String, String> {
    let mut bytes = [0u8; 32];
    OsRng
        .try_fill_bytes(&mut bytes)
        .map_err(|_| "系统随机数生成失败")?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

fn auth_url(body: &Value, user_code: &str) -> Result<String, String> {
    let raw = [
        "verification_uri_complete",
        "verification_uriComplete",
        "verification_uri",
        "verification_url",
    ]
    .iter()
    .map(|k| text(&body[*k]))
    .find(|s| !s.is_empty())
    .ok_or("MiniMax 未返回验证网址")?;
    let mut url = url::Url::parse(raw).map_err(|_| "MiniMax 验证网址无效")?;
    if url.scheme() != "https" || url.host_str().is_none() {
        return Err("MiniMax 验证网址必须使用 HTTPS".into());
    }
    if !url.query_pairs().any(|(key, _)| key == "user_code") {
        url.query_pairs_mut().append_pair("user_code", user_code);
    } else if url
        .query_pairs()
        .any(|(key, value)| key == "user_code" && value != user_code)
    {
        let rest: Vec<_> = url
            .query_pairs()
            .filter(|(key, _)| key != "user_code")
            .map(|(key, value)| (key.into_owned(), value.into_owned()))
            .collect();
        url.query_pairs_mut()
            .clear()
            .extend_pairs(rest)
            .append_pair("user_code", user_code);
    }
    Ok(url.into())
}

fn parse_device(
    body: &Value,
    zone: &str,
    state: String,
    verifier: String,
) -> Result<(MiniMaxOAuthSession, Entry), String> {
    let user_code = text(&body["user_code"]);
    let device_code = text(&body["device_code"]);
    let poll_by_user_code = device_code.is_empty();
    let positive = |key: &str| body[key].as_u64().filter(|&n| n > 0);
    let expired_ms = positive("expired_in");
    if user_code.is_empty() || (poll_by_user_code && expired_ms.is_none()) {
        return Err("MiniMax 设备码响应不完整".into());
    }
    let interval = match positive("interval") {
        Some(ms) if poll_by_user_code => (ms / 1000).max(1),
        Some(seconds) => seconds,
        None => 5,
    };
    let ttl = positive("expires_in")
        .map(Duration::from_secs)
        .or_else(|| expired_ms.map(Duration::from_millis))
        .unwrap_or(Duration::from_secs(900))
        .min(Duration::from_secs(3600));
    let session = MiniMaxOAuthSession {
        state,
        auth_url: auth_url(body, user_code)?,
        user_code: user_code.into(),
        interval,
        region: zone.into(),
    };
    let pending = Pending {
        region: zone.into(),
        verifier,
        code: if poll_by_user_code {
            user_code
        } else {
            device_code
        }
        .into(),
        poll_by_user_code,
        interval,
    };
    Ok((
        session,
        Entry {
            deadline: Instant::now() + ttl,
            pending: Some(pending),
        },
    ))
}

#[tauri::command]
pub async fn minimax_oauth_start(region: Option<String>) -> Result<MiniMaxOAuthSession, String> {
    let zone = mm::region(region.as_deref())?;
    super::blocking(move || {
        let verifier = random_code()?;
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        let (status, body) = mm::oauth_form(
            zone,
            "/oauth2/device/code",
            &[
                ("client_id", mm::CLIENT_ID),
                ("scope", mm::SCOPE),
                ("audience", mm::AUDIENCE),
                ("code_challenge", &challenge),
                ("code_challenge_method", "S256"),
            ],
        )?;
        if status != 200 {
            return Err(format!("MiniMax 设备码申请失败 (HTTP {status})"));
        }
        let (session, entry) = parse_device(&body, zone, random_code()?, verifier)?;
        let mut map = SESSIONS.lock().unwrap_or_else(|e| e.into_inner());
        map.retain(|_, item| item.deadline > Instant::now());
        map.insert(session.state.clone(), entry);
        Ok(session)
    })
    .await
}

fn exchange(st: &AppState, p: &mut Pending) -> MiniMaxOAuthPollResult {
    let key = if p.poll_by_user_code {
        "user_code"
    } else {
        "device_code"
    };
    let response = mm::oauth_form(
        &p.region,
        "/oauth2/token",
        &[
            ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
            ("client_id", mm::CLIENT_ID),
            ("code_verifier", &p.verifier),
            (key, &p.code),
        ],
    );
    let (http, body) = match response {
        Ok((code, body)) if code < 500 => (code, body),
        _ => return result("pending", "授权服务暂不可用，稍后重试", p.interval),
    };
    let status = [text(&body["error"]), text(&body["status"])]
        .into_iter()
        .find(|s| !s.is_empty())
        .unwrap_or_default()
        .to_ascii_lowercase();
    match status.as_str() {
        "denied" | "access_denied" => result("denied", "已拒绝授权", p.interval),
        "expired" | "expired_token" => result("expired", "设备码已过期", p.interval),
        "slow_down" => {
            p.interval = p.interval.saturating_add(5).min(30);
            result("pending", "请稍候，已延长轮询间隔", p.interval)
        }
        "pending" | "authorization_pending" => result("pending", "等待浏览器授权", p.interval),
        "" | "success" | "done" | "authorized" if (200..300).contains(&http) => {
            if text(&body["access_token"]).is_empty() {
                return result("pending", "等待浏览器授权", p.interval);
            }
            match mm::import_account(st, &p.region, &body, "", None) {
                Ok(account) => {
                    // OAuth 登录后尽力立即查一次积分余额（失败不阻断登录）
                    let snap = mm::credits(st, &account);
                    let final_account = if snap.error.is_none() {
                        mm::accounts(st)
                            .ok()
                            .and_then(|rows| rows.into_iter().find(|a| a.id == account.id))
                            .unwrap_or(account)
                    } else {
                        account
                    };
                    MiniMaxOAuthPollResult {
                        account: Some(final_account),
                        ..result("done", "登录成功", p.interval)
                    }
                }
                Err(e) => result("error", &e, p.interval),
            }
        }
        _ => result(
            "error",
            &format!("MiniMax 授权失败 (HTTP {http})"),
            p.interval,
        ),
    }
}

#[tauri::command]
pub async fn minimax_oauth_poll(
    app_state: State<'_, AppState>,
    runtime: State<'_, Mutex<Option<ApiServerRuntime>>>,
    state: String,
) -> Result<MiniMaxOAuthPollResult, String> {
    let st = app_state.inner().clone();
    let outcome = super::blocking(move || {
        let mut pending = {
            let mut map = SESSIONS.lock().unwrap_or_else(|e| e.into_inner());
            map.retain(|_, item| item.deadline > Instant::now());
            let Some(entry) = map.get_mut(&state) else {
                return Ok(result("expired", "授权会话已过期或已使用", 0));
            };
            let Some(pending) = entry.pending.take() else {
                return Ok(result("pending", "正在确认授权", 5));
            };
            pending
        };
        let outcome = exchange(&st, &mut pending);
        let mut map = SESSIONS.lock().unwrap_or_else(|e| e.into_inner());
        if outcome.status == "pending" {
            if let Some(entry) = map.get_mut(&state) {
                entry.pending = Some(pending);
            }
        } else {
            map.remove(&state);
        }
        Ok(outcome)
    })
    .await?;
    if outcome.account.is_some() {
        sync_minimax_pool_if_running(&app_state, &runtime);
    }
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn verification_uri_complete_wins_and_keeps_query() {
        let url = "https://account.minimax.cn/device?lang=zh&user_code=ABCD";
        let body = json!({
            "user_code":"ABCD", "device_code":"private", "interval":3, "expires_in":600,
            "verification_uri":"https://account.minimax.cn/bare", "verification_uri_complete":url
        });
        let (s, e) = parse_device(&body, "cn", "state".into(), "secret".into()).unwrap();
        assert_eq!(s.auth_url, url);
        assert_eq!(s.interval, 3);
        let p = e.pending.unwrap();
        assert!(!p.poll_by_user_code);
        assert_eq!(p.code, "private");
        assert!(!serde_json::to_string(&s).unwrap().contains("secret"));
    }

    #[test]
    fn poll_by_user_code_converts_milliseconds() {
        let mut body = json!({"user_code":"A+B", "expired_in":300000, "interval":2500,
            "verification_uri":"https://account.minimax.io/verify?lang=en#device"});
        let parse = |v: &Value| parse_device(v, "en", String::new(), String::new());
        let (s, e) = parse(&body).unwrap();
        assert_eq!(
            s.auth_url,
            "https://account.minimax.io/verify?lang=en&user_code=A%2BB#device"
        );
        assert_eq!(s.interval, 2);
        let p = e.pending.unwrap();
        assert!(p.poll_by_user_code);
        assert_eq!(p.code, "A+B");
        body["expired_in"] = Value::Null;
        assert!(parse(&body).is_err());
    }
}
