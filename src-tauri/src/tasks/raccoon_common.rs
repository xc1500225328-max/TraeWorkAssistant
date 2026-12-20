//! 商汤小浣熊（XiaoRaccoon）协议、Vault 凭证、设备安全绑定、积分与合规每日状态检查。
//!
//! 关键安全与合规纪律（对齐 Coding2API 实测结论）：
//! 1. **绝不绕过或破解阿里云滑块验证码**：2026-12 起每日积分改为网页端手动领取，
//!    本模块仅只读查询 `setting_info.daily_point_claim`（或旧号 `income` 流水）并引导用户打开官方网页。
//! 2. **绝不重复绑定或对 suspicious 会话调用 `devices_current_bind`**：
//!    仅当 `device_bind_state == "unbound"`（且非 `suspicious` / `needs_relogin`）时加锁重查后绑定一次；
//!    `suspicious` / `device_session_mismatch` 只能网页重登后重新导入。
//! 3. **严格区分客户端派生 `device_id` 与服务端分配 `bound_device_id`**：
//!    聊天请求的 `x-client-device-id` 必须使用客户端稳定派生的 56 字符 `device_id`，
//!    心跳则沿用 `bound_device_id`（缺失时退回 `device_id`）。

use std::collections::HashSet;
use std::path::Path;
use std::sync::Mutex;

use base64::{engine::general_purpose, Engine};
use chrono::{DateTime, FixedOffset, Utc};
use md5::{Digest as Md5Digest, Md5};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::Sha256;

use crate::{state::AppState, store, vault};

pub const RACCOON_HOST: &str = "https://xiaohuanxiong.com";
pub const OFFICIAL_UA: &str = "AsyncOpenAI/Python 2.8.0";

const ACCOUNTS_KEY: &str = "raccoon_accounts";
const MODELS_KEY: &str = "raccoon_models";
pub const POOL_CONFIG_KEY: &str = "raccoon_pool_config";
pub const SETTINGS_KEY: &str = "raccoon_settings";
const VAULT_NS: &str = "raccoon";

const EP_USER_INFO: &str = "/api/web/auth/v1/user_info";
const EP_BIND_DEVICE: &str = "/api/web/auth/v1/devices_current_bind";
const EP_HEARTBEAT: &str = "/api/web/auth/v1/devices_current_heartbeat";
const EP_BALANCE: &str = "/api/web/points/v1/balance";
const EP_BILLS: &str = "/api/web/points/v2/bills";
const EP_OFFICE_SETTING: &str = "/api/web/office/v3/setting_info";
const EP_MODELS: &str = "/api/web/llm/v2/model_catalog";

/// 并发设备绑定互斥锁（防止双请求同时看到 unbound 而重复 bind 导致永久锁号）。
static BIND_LOCK: Mutex<()> = Mutex::new(());

#[derive(Clone, Serialize, Deserialize, Default)]
pub struct RaccoonAccountView {
    pub id: String,
    pub name: String,
    pub uid: String,
    pub nickname: String,
    pub expires_at: i64,
    pub device_id: String,
    pub bound_device_id: String,
    pub device_bind_state: String,
    pub trusted: bool,
    pub needs_relogin: bool,
    pub credits_remaining: Option<f64>,
    pub daily_points: Option<f64>,
    pub monthly_points: Option<f64>,
    pub reward_points: Option<f64>,
    pub recharge_points: Option<f64>,
    pub credits_updated_at: Option<i64>,
    pub last_heartbeat_at: Option<String>,
    pub last_daily_status: Option<String>,
    pub enabled: bool,
    pub note: String,
    pub created_at: String,
}

#[derive(Clone, Serialize)]
pub struct RaccoonHealthResult {
    pub id: String,
    pub name: String,
    pub device_bind_state: String,
    pub trusted: bool,
    pub needs_relogin: bool,
    pub bound_device_id: String,
    pub message: String,
}

#[derive(Clone, Serialize)]
pub struct RaccoonCreditPackage {
    pub name: String,
    pub total: f64,
    pub used: f64,
    pub end: Option<i64>,
}

#[derive(Clone, Default, Serialize)]
pub struct RaccoonCreditSnapshot {
    pub id: String,
    pub name: String,
    pub remaining: f64,
    pub total: f64,
    pub daily_points: f64,
    pub monthly_points: f64,
    pub reward_points: f64,
    pub recharge_points: f64,
    pub cycle_end: Option<i64>,
    pub packages: Vec<RaccoonCreditPackage>,
    pub error: Option<String>,
    pub updated_at: i64,
}

#[derive(Clone, Serialize)]
pub struct RaccoonDailyStatus {
    pub id: String,
    pub name: String,
    pub status: String,
    pub points: Option<f64>,
    pub message: String,
    pub checked_at: String,
}

#[derive(Clone, Serialize, Deserialize, Default)]
pub struct RaccoonModelInfo {
    pub id: String,
    pub name: String,
    pub category: String,
    pub multiplier: Option<f64>,
    pub max_input_tokens: Option<u64>,
    pub supports_images: Option<bool>,
    pub supports_tool_call: Option<bool>,
}

/// 网关请求期从 Vault 解析的小浣熊凭证快照（零落盘、不入日志）。
/// `device_id` 恒为客户端派生 ID（绝不使用服务端分配的 `bound_device_id`）。
#[derive(Clone)]
pub struct RaccoonCreds {
    pub name: String,
    pub access_token: String,
    pub device_id: String,
}

fn default_raccoon_concurrency() -> u32 {
    1
}

fn default_true() -> bool {
    true
}

fn default_heartbeat_hours() -> u32 {
    6
}

fn default_credits_hours() -> u32 {
    2
}

fn default_catalog_hhmm() -> String {
    "05:55".into()
}

fn default_daily_hhmm() -> String {
    "09:30".into()
}

/// 小浣熊网关上游池配置（落库 `raccoon_pool_config`，兼容旧版仅含 `enabled` 的 JSON）。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RaccoonPoolSettingsRow {
    #[serde(default)]
    pub enabled: bool,
    /// 调度策略：空串 = 跟随全局 / expire_first / credit_first / fair_rotation / random / weighted / p2c
    #[serde(default)]
    pub strategy: String,
    /// 单账号并发上限（默认 1；0 = 不限）
    #[serde(default = "default_raccoon_concurrency")]
    pub account_concurrency_limit: u32,
    /// 池级保留积分（None = 跟随全局 dispatch_policy.reserve_credits）
    #[serde(default)]
    pub reserve_credits: Option<f64>,
}

impl Default for RaccoonPoolSettingsRow {
    fn default() -> Self {
        Self {
            enabled: false,
            strategy: String::new(),
            account_concurrency_limit: default_raccoon_concurrency(),
            reserve_credits: None,
        }
    }
}

pub fn load_pool_settings(data_dir: &Path) -> RaccoonPoolSettingsRow {
    store::db(data_dir)
        .kv_get_raw_checked(POOL_CONFIG_KEY)
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str::<RaccoonPoolSettingsRow>(&raw).ok())
        .unwrap_or_default()
}

pub fn save_pool_settings(data_dir: &Path, row: &RaccoonPoolSettingsRow) -> Result<(), String> {
    store::db(data_dir).kv_set(POOL_CONFIG_KEY, row)
}

pub fn pool_enabled(data_dir: &Path) -> bool {
    load_pool_settings(data_dir).enabled
}

pub fn set_pool_enabled(data_dir: &Path, enabled: bool) -> Result<(), String> {
    let mut row = load_pool_settings(data_dir);
    row.enabled = enabled;
    save_pool_settings(data_dir, &row)
}

/// 小浣熊环境与后台调度配置（落库 `raccoon_settings`）。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RaccoonSettings {
    #[serde(default = "default_true")]
    pub heartbeat_enabled: bool,
    #[serde(default = "default_heartbeat_hours")]
    pub heartbeat_interval_hours: u32,
    #[serde(default = "default_true")]
    pub credits_sync_enabled: bool,
    #[serde(default = "default_credits_hours")]
    pub credits_sync_interval_hours: u32,
    #[serde(default = "default_true")]
    pub catalog_sync_enabled: bool,
    #[serde(default = "default_catalog_hhmm")]
    pub catalog_sync_hhmm: String,
    #[serde(default = "default_true")]
    pub daily_check_enabled: bool,
    #[serde(default = "default_daily_hhmm")]
    pub daily_check_hhmm: String,
    #[serde(default)]
    pub diag_enabled: bool,
}

impl Default for RaccoonSettings {
    fn default() -> Self {
        Self {
            heartbeat_enabled: true,
            heartbeat_interval_hours: default_heartbeat_hours(),
            credits_sync_enabled: true,
            credits_sync_interval_hours: default_credits_hours(),
            catalog_sync_enabled: true,
            catalog_sync_hhmm: default_catalog_hhmm(),
            daily_check_enabled: true,
            daily_check_hhmm: default_daily_hhmm(),
            diag_enabled: false,
        }
    }
}

pub fn is_valid_hhmm(s: &str) -> bool {
    let t = s.trim();
    match t.split_once(':') {
        Some((h, m)) if h.len() == 2 && m.len() == 2 => {
            matches!((h.parse::<u8>(), m.parse::<u8>()), (Ok(hh), Ok(mm)) if hh < 24 && mm < 60)
        }
        _ => false,
    }
}

pub fn load_settings(data_dir: &Path) -> RaccoonSettings {
    let mut s = store::db(data_dir)
        .kv_get_raw_checked(SETTINGS_KEY)
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str::<RaccoonSettings>(&raw).ok())
        .unwrap_or_default();
    s.heartbeat_interval_hours = s.heartbeat_interval_hours.clamp(1, 24);
    s.credits_sync_interval_hours = s.credits_sync_interval_hours.clamp(1, 24);
    if !is_valid_hhmm(&s.catalog_sync_hhmm) {
        s.catalog_sync_hhmm = default_catalog_hhmm();
    }
    if !is_valid_hhmm(&s.daily_check_hhmm) {
        s.daily_check_hhmm = default_daily_hhmm();
    }
    s
}

pub fn save_settings(data_dir: &Path, input: &RaccoonSettings) -> Result<RaccoonSettings, String> {
    let catalog_hhmm = input.catalog_sync_hhmm.trim().to_string();
    if !is_valid_hhmm(&catalog_hhmm) {
        return Err(format!("模型同步时刻格式无效：{catalog_hhmm}（应为 HH:MM）"));
    }
    let daily_hhmm = input.daily_check_hhmm.trim().to_string();
    if !is_valid_hhmm(&daily_hhmm) {
        return Err(format!("每日巡检时刻格式无效：{daily_hhmm}（应为 HH:MM）"));
    }
    let normalized = RaccoonSettings {
        heartbeat_enabled: input.heartbeat_enabled,
        heartbeat_interval_hours: input.heartbeat_interval_hours.clamp(1, 24),
        credits_sync_enabled: input.credits_sync_enabled,
        credits_sync_interval_hours: input.credits_sync_interval_hours.clamp(1, 24),
        catalog_sync_enabled: input.catalog_sync_enabled,
        catalog_sync_hhmm: catalog_hhmm,
        daily_check_enabled: input.daily_check_enabled,
        daily_check_hhmm: daily_hhmm,
        diag_enabled: input.diag_enabled,
    };
    store::db(data_dir).kv_set(SETTINGS_KEY, &normalized)?;
    Ok(normalized)
}

/// 对全部启用且无需重登（且非 suspicious）的小浣熊账号执行一次设备心跳保活。
pub fn heartbeat_all_accounts(state: &AppState) -> Result<Vec<RaccoonHealthResult>, String> {
    let rows = accounts(state)?;
    let mut results = Vec::new();
    for row in rows {
        if !row.enabled || row.needs_relogin || row.device_bind_state.eq_ignore_ascii_case("suspicious") {
            continue;
        }
        match heartbeat_account(state, &row.id) {
            Ok(res) => results.push(res),
            Err(err) => results.push(RaccoonHealthResult {
                id: row.id,
                name: row.name,
                device_bind_state: row.device_bind_state,
                trusted: row.trusted,
                needs_relogin: row.needs_relogin,
                bound_device_id: row.bound_device_id,
                message: err,
            }),
        }
    }
    Ok(results)
}

pub fn accounts_for_dir(data_dir: &Path) -> Vec<RaccoonAccountView> {
    store::db(data_dir)
        .kv_get_raw_checked(ACCOUNTS_KEY)
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

pub fn accounts(state: &AppState) -> Result<Vec<RaccoonAccountView>, String> {
    match store::db(&state.data_dir).kv_get_raw_checked(ACCOUNTS_KEY)? {
        Some(raw) => serde_json::from_str(&raw).map_err(|_| "小浣熊账号数据损坏".into()),
        None => Ok(Vec::new()),
    }
}

fn save_accounts(data_dir: &Path, rows: &[RaccoonAccountView]) -> Result<(), String> {
    store::db(data_dir).kv_set(ACCOUNTS_KEY, &rows)
}

pub fn models_for_dir(data_dir: &Path) -> Vec<RaccoonModelInfo> {
    store::db(data_dir)
        .kv_get_raw_checked(MODELS_KEY)
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

pub fn models(state: &AppState) -> Result<Vec<RaccoonModelInfo>, String> {
    match store::db(&state.data_dir).kv_get_raw_checked(MODELS_KEY)? {
        Some(raw) => serde_json::from_str(&raw).map_err(|_| "小浣熊模型目录数据损坏".into()),
        None => Ok(Vec::new()),
    }
}

pub fn resolve_model(data_dir: &Path, model: &str) -> Option<RaccoonModelInfo> {
    let key = model.trim();
    if key.is_empty() {
        return None;
    }
    let list = models_for_dir(data_dir);
    list.iter()
        .find(|m| m.id.eq_ignore_ascii_case(key))
        .cloned()
}

/// 由 uid 稳定派生客户端设备 ID：`dev<md5_16>-<uuid_36>`，严格 56 字符（≤ 64 字符上游上限）。
pub fn derive_device_id(uid: &str) -> String {
    let seed = format!(
        "raccoon-device:{}",
        if uid.trim().is_empty() {
            "anonymous"
        } else {
            uid.trim()
        }
    );
    let md5_hex = format!("{:x}", Md5::digest(seed.as_bytes()));
    let sha_hex = format!("{:x}", Sha256::digest(seed.as_bytes()));
    let formatted = format!(
        "{}-{}-{}-{}-{}",
        &sha_hex[0..8],
        &sha_hex[8..12],
        &sha_hex[12..16],
        &sha_hex[16..20],
        &sha_hex[20..32],
    );
    format!("dev{}-{formatted}", &md5_hex[..16])
}

fn decode_jwt_claims(token: &str) -> Value {
    let mut parts = token.split('.');
    let Some(_) = parts.next() else {
        return Value::Null;
    };
    let Some(payload) = parts.next() else {
        return Value::Null;
    };
    if parts.next().is_none() || parts.next().is_some() || payload.is_empty() {
        return Value::Null;
    }
    let decoded = general_purpose::URL_SAFE_NO_PAD
        .decode(payload)
        .or_else(|_| general_purpose::URL_SAFE.decode(payload))
        .or_else(|_| {
            let std = payload.replace('-', "+").replace('_', "/");
            let pad = (4 - (std.len() % 4)) % 4;
            general_purpose::STANDARD.decode(format!("{std}{}", "=".repeat(pad)))
        });
    decoded
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .filter(Value::is_object)
        .unwrap_or(Value::Null)
}

fn token_from_cookie(raw: &str) -> Option<String> {
    for chunk in raw.split(';') {
        if let Some((k, v)) = chunk.trim().split_once('=') {
            if k.trim() == "xhx_token" && !v.trim().is_empty() {
                return Some(v.trim().to_string());
            }
        }
    }
    None
}

fn text(v: &Value) -> &str {
    v.as_str().unwrap_or_default().trim()
}

fn num_pos(v: &Value) -> f64 {
    if v.is_boolean() {
        return 0.0;
    }
    v.as_f64()
        .or_else(|| text(v).parse().ok())
        .filter(|n| n.is_finite() && *n > 0.0)
        .unwrap_or(0.0)
}

fn num_nonneg(v: &Value) -> Option<f64> {
    if v.is_boolean() {
        return None;
    }
    v.as_f64()
        .or_else(|| text(v).parse().ok())
        .filter(|n| n.is_finite() && *n >= 0.0)
}

#[derive(Debug, Clone)]
pub(crate) struct ParsedImport {
    pub access_token: String,
    pub uid: String,
    pub nickname: String,
    pub expires_at: i64,
}

/// 宽容解析用户输入：纯 JWT / JSON 对象 / 浏览器 Cookie 串。
pub(crate) fn parse_import_raw(raw: &str) -> Result<ParsedImport, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("请粘贴 xhx_token（JWT、JSON 或浏览器 Cookie）".into());
    }
    let mut token = String::new();
    let mut explicit_uid = String::new();
    let mut explicit_nick = String::new();

    if trimmed.starts_with('{') {
        if let Ok(obj) = serde_json::from_str::<Value>(trimmed) {
            for key in ["access_token", "token", "jwt", "xhx_token"] {
                let v = text(&obj[key]);
                if !v.is_empty() {
                    token = v.to_string();
                    break;
                }
            }
            if token.is_empty() {
                if let Some(cookie) = obj.get("cookie").and_then(Value::as_str) {
                    if let Some(t) = token_from_cookie(cookie) {
                        token = t;
                    }
                }
            }
            explicit_uid = ["uid", "user_id"]
                .iter()
                .map(|k| text(&obj[*k]))
                .find(|s| !s.is_empty())
                .unwrap_or_default()
                .to_string();
            explicit_nick = ["nickname", "user_name", "name"]
                .iter()
                .map(|k| text(&obj[*k]))
                .find(|s| !s.is_empty())
                .unwrap_or_default()
                .to_string();
        }
    }
    if token.is_empty() {
        if let Some(t) = token_from_cookie(trimmed) {
            token = t;
        } else {
            let stripped = trimmed
                .strip_prefix("Bearer ")
                .or_else(|| trimmed.strip_prefix("bearer "))
                .unwrap_or(trimmed)
                .trim();
            token = stripped.to_string();
        }
    }
    if token.is_empty() || !token.bytes().all(|b| b.is_ascii_graphic()) {
        return Err("未能识别有效的 xhx_token，请检查粘贴内容".into());
    }

    let claims = decode_jwt_claims(&token);
    let uid = if !explicit_uid.is_empty() {
        explicit_uid
    } else {
        ["sub", "uid"]
            .iter()
            .map(|k| {
                claims[*k]
                    .as_str()
                    .map(str::trim)
                    .map(str::to_string)
                    .or_else(|| claims[*k].as_i64().map(|n| n.to_string()))
                    .unwrap_or_default()
            })
            .find(|s| !s.is_empty())
            .unwrap_or_default()
    };
    let nickname = if !explicit_nick.is_empty() {
        explicit_nick
    } else {
        ["name", "nickname"]
            .iter()
            .map(|k| text(&claims[*k]))
            .find(|s| !s.is_empty())
            .unwrap_or_default()
            .to_string()
    };
    let expires_at = claims["exp"].as_i64().unwrap_or(0);

    Ok(ParsedImport {
        access_token: token,
        uid,
        nickname,
        expires_at,
    })
}

fn load_token(data_dir: &Path, id: &str) -> Result<String, String> {
    let val = vault::ns_get_checked(data_dir, VAULT_NS, id)?
        .ok_or("小浣熊凭证缺失，请重新导入 xhx_token")?;
    let tok = text(&val["access_token"]);
    if tok.is_empty() {
        return Err("小浣熊凭证无效，请重新导入 xhx_token".into());
    }
    Ok(tok.to_string())
}

pub fn load_creds_for_dir(data_dir: &Path, id: &str) -> Result<RaccoonCreds, String> {
    let _pool = crate::state::raccoon_pool_lock_global();
    let rows = accounts_for_dir(data_dir);
    let row = rows
        .into_iter()
        .find(|a| a.id == id)
        .ok_or_else(|| "小浣熊账号不存在".to_string())?;
    let access_token = load_token(data_dir, id)?;
    let device_id = if row.device_id.trim().is_empty() {
        derive_device_id(&row.uid)
    } else {
        row.device_id
    };
    Ok(RaccoonCreds {
        name: row.name,
        access_token,
        device_id,
    })
}

fn base_req(method: &str, path: &str, token: &str, device_id: Option<&str>) -> ureq::Request {
    let mut req = super::http_agent(30)
        .request(method, &format!("{RACCOON_HOST}{path}"))
        .set("Authorization", &format!("Bearer {token}"))
        .set("Accept", "application/json")
        .set("User-Agent", OFFICIAL_UA);
    if let Some(did) = device_id.filter(|s| !s.is_empty()) {
        req = req
            .set("Accept-Language", "zh-CN,zh;q=0.9")
            .set("x-client-device-id", did)
            .set("x-client-platform", "web")
            .set("x-client-version", "156.0.0.0")
            .set("x-raccoon-language", "zh")
            .set("Origin", RACCOON_HOST)
            .set("Referer", &format!("{RACCOON_HOST}/work/home?lang=zh"));
    }
    req
}

fn call_json(resp: Result<ureq::Response, ureq::Error>) -> Result<Value, (u16, String)> {
    let r = match resp {
        Ok(r) => r,
        Err(ureq::Error::Status(code, r)) => {
            let body = r.into_string().unwrap_or_default();
            return Err((code, body));
        }
        Err(_) => return Err((0, "无法连接小浣熊服务，请检查网络".into())),
    };
    let val: Value = r
        .into_json()
        .map_err(|_| (502, "小浣熊返回了非 JSON 响应".to_string()))?;
    Ok(val)
}

#[derive(Debug, Clone, Default)]
pub(crate) struct DeviceEval {
    pub state: String,
    pub trusted: bool,
    pub needs_relogin: bool,
    pub needs_bind: bool,
    pub bound_device_id: String,
    pub reason: String,
}

/// 严格按 Coding2API issue #57 规则解析 `user_info.data.trusted_device`：
/// - `suspicious` / `needs_relogin=true` → 禁止绑定、必须重登；
/// - `unbound` / `needs_bind=true`（非 suspicious）→ 允许一次绑定；
/// - `bound` → 沿用上游 `device_id`。
pub(crate) fn eval_trusted_device(user_info: &Value) -> DeviceEval {
    let data = user_info.get("data").unwrap_or(user_info);
    let Some(td) = data.get("trusted_device").filter(|v| v.is_object()) else {
        return DeviceEval::default();
    };
    let state = text(&td["device_bind_state"]).to_string();
    let reason = text(&td["reason"]).to_string();
    let trusted = td["trusted"].as_bool().unwrap_or(false);
    let flag_relogin = td["needs_relogin"].as_bool().unwrap_or(false);
    let flag_bind = td["needs_bind"].as_bool().unwrap_or(false);

    let needs_relogin = if flag_relogin || state == "suspicious" {
        true
    } else if state == "unbound" || flag_bind {
        false
    } else {
        td["trusted"].as_bool() == Some(false)
    };

    let needs_bind = if state == "suspicious" || flag_relogin {
        false
    } else {
        state == "unbound" || flag_bind
    };

    let bound_device_id =
        if td["bound"].as_bool() == Some(true) || state == "bound" {
            text(&td["device_id"]).to_string()
        } else {
            String::new()
        };

    DeviceEval {
        state,
        trusted,
        needs_relogin,
        needs_bind,
        bound_device_id,
        reason,
    }
}

fn fetch_user_info(token: &str) -> Result<Value, (u16, String)> {
    call_json(base_req("GET", EP_USER_INFO, token, None).call())
}

fn bind_device_once(token: &str, client_device_id: &str) -> Option<String> {
    let body = json!({
        "application": "web",
        "client_device_id": client_device_id,
        "client_device_id_source": "web",
        "client_platform": "web",
        "client_version": "156.0.0.0",
        "device_name": "MacBook Pro",
        "os": "macOS",
        "os_version": "15.5",
        "push_permission": "denied",
    });
    let resp = base_req("POST", EP_BIND_DEVICE, token, Some(client_device_id))
        .set("Content-Type", "application/json")
        .send_string(&body.to_string());
    let val = call_json(resp).ok()?;
    let assigned = text(&val["data"]["device_id"]);
    if assigned.is_empty() {
        None
    } else {
        Some(assigned.to_string())
    }
}

/// 导入或更新小浣熊账号：解析 token → 写 Vault → 落元数据（可选立即读取 user_info 补齐昵称/uid）。
pub fn import_account(
    state: &AppState,
    raw: &str,
    name: Option<String>,
    note: Option<String>,
) -> Result<RaccoonAccountView, String> {
    let mut parsed = parse_import_raw(raw)?;
    let mut eval = DeviceEval::default();
    if let Ok(info) = fetch_user_info(&parsed.access_token) {
        let data = info.get("data").unwrap_or(&info);
        if parsed.uid.is_empty() {
            let u = ["uid", "user_id", "id"]
                .iter()
                .map(|k| text(&data[*k]))
                .find(|s| !s.is_empty())
                .unwrap_or_default();
            if !u.is_empty() {
                parsed.uid = u.to_string();
            }
        }
        if parsed.nickname.is_empty() {
            let n = ["nickname", "name", "user_name"]
                .iter()
                .map(|k| text(&data[*k]))
                .find(|s| !s.is_empty())
                .unwrap_or_default();
            if !n.is_empty() {
                parsed.nickname = n.to_string();
            }
        }
        eval = eval_trusted_device(&info);
    }

    let derived = derive_device_id(&parsed.uid);
    let _pool = state.raccoon_pool_lock();
    let mut rows = accounts(state)?;
    let existing = rows
        .iter()
        .position(|a| !parsed.uid.is_empty() && a.uid == parsed.uid);

    let row = if let Some(idx) = existing {
        let r = &mut rows[idx];
        r.expires_at = parsed.expires_at;
        r.device_id = derived;
        if !parsed.nickname.is_empty() {
            r.nickname = parsed.nickname;
        }
        if !eval.state.is_empty() {
            r.device_bind_state = eval.state;
            r.trusted = eval.trusted;
            r.needs_relogin = eval.needs_relogin;
        }
        if !eval.bound_device_id.is_empty() {
            r.bound_device_id = eval.bound_device_id;
        }
        r
    } else {
        rows.push(RaccoonAccountView {
            id: format!("rc-{}", uuid::Uuid::new_v4().simple()),
            uid: parsed.uid,
            nickname: parsed.nickname,
            expires_at: parsed.expires_at,
            device_id: derived,
            bound_device_id: eval.bound_device_id,
            device_bind_state: if eval.state.is_empty() {
                "unknown".into()
            } else {
                eval.state
            },
            trusted: eval.trusted,
            needs_relogin: eval.needs_relogin,
            enabled: true,
            created_at: crate::fs_utils::now_iso(),
            ..Default::default()
        });
        rows.last_mut().unwrap()
    };

    if let Some(n) = name.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) {
        row.name = n;
    } else if row.name.is_empty() {
        row.name = if !row.nickname.is_empty() {
            row.nickname.clone()
        } else if !row.uid.is_empty() {
            format!("小浣熊 {}", &row.uid[..row.uid.len().min(8)])
        } else {
            "商汤小浣熊".into()
        };
    }
    if let Some(note) = note {
        row.note = note;
    }

    let id = row.id.clone();
    vault::ns_set(
        &state.data_dir,
        VAULT_NS,
        &id,
        &json!({"access_token": parsed.access_token}),
    )?;
    let out = row.clone();
    if let Err(e) = save_accounts(&state.data_dir, &rows) {
        if existing.is_none() {
            vault::ns_remove(&state.data_dir, VAULT_NS, &id);
        }
        return Err(e);
    }
    Ok(out)
}

pub fn update_account(
    state: &AppState,
    id: &str,
    edit: impl FnOnce(&mut RaccoonAccountView) -> Result<(), String>,
) -> Result<RaccoonAccountView, String> {
    let _pool = state.raccoon_pool_lock();
    let mut rows = accounts(state)?;
    let row = rows
        .iter_mut()
        .find(|a| a.id == id)
        .ok_or_else(|| "小浣熊账号不存在".to_string())?;
    edit(row)?;
    let out = row.clone();
    save_accounts(&state.data_dir, &rows)?;
    Ok(out)
}

pub fn remove_account(state: &AppState, id: &str) -> Result<(), String> {
    let _pool = state.raccoon_pool_lock();
    let mut rows = accounts(state)?;
    let idx = rows
        .iter()
        .position(|a| a.id == id)
        .ok_or_else(|| "小浣熊账号不存在".to_string())?;
    rows.remove(idx);
    save_accounts(&state.data_dir, &rows)?;
    vault::ns_remove(&state.data_dir, VAULT_NS, id);
    Ok(())
}

/// 设备健康检查与安全心跳：
/// 1. 读 `user_info.trusted_device`；
/// 2. `suspicious` / `needs_relogin` → 立即停手并标需重登（绝不尝试 bind）；
/// 3. `unbound` → 加锁重查后执行一次 `devices_current_bind`；
/// 4. 发送 `devices_current_heartbeat` 并更新状态。
pub fn heartbeat_account(state: &AppState, id: &str) -> Result<RaccoonHealthResult, String> {
    let row = {
        let _pool = state.raccoon_pool_lock();
        accounts(state)?
            .into_iter()
            .find(|a| a.id == id)
            .ok_or_else(|| "小浣熊账号不存在".to_string())?
    };
    let token = load_token(&state.data_dir, id)?;
    let client_did = if row.device_id.trim().is_empty() {
        derive_device_id(&row.uid)
    } else {
        row.device_id.clone()
    };

    let info = match fetch_user_info(&token) {
        Ok(v) => v,
        Err((401, _)) => {
            let _ = update_account(state, id, |a| {
                a.needs_relogin = true;
                a.trusted = false;
                a.device_bind_state = "expired".into();
                Ok(())
            });
            return Ok(RaccoonHealthResult {
                id: row.id,
                name: row.name,
                device_bind_state: "expired".into(),
                trusted: false,
                needs_relogin: true,
                bound_device_id: row.bound_device_id,
                message: "会话已过期 (HTTP 401)，请在网页端重新登录后重新导入凭据".into(),
            });
        }
        Err((code, msg)) => {
            return Err(format!("读取 user_info 失败 (HTTP {code}): {msg}"));
        }
    };

    let mut eval = eval_trusted_device(&info);
    if eval.needs_relogin {
        let detail = if eval.reason.is_empty() {
            eval.state.clone()
        } else {
            format!("{} / {}", eval.state, eval.reason)
        };
        let msg = format!(
            "会话已不被上游信任（{detail}），已禁止重复绑定，请在网页端重新登录后重新导入凭据"
        );
        let _ = update_account(state, id, |a| {
            a.device_bind_state = if eval.state.is_empty() {
                "suspicious".into()
            } else {
                eval.state.clone()
            };
            a.trusted = false;
            a.needs_relogin = true;
            Ok(())
        });
        return Ok(RaccoonHealthResult {
            id: row.id,
            name: row.name,
            device_bind_state: eval.state,
            trusted: false,
            needs_relogin: true,
            bound_device_id: row.bound_device_id,
            message: msg,
        });
    }

    let mut hb_device_id = if !eval.bound_device_id.is_empty() {
        eval.bound_device_id.clone()
    } else if !row.bound_device_id.is_empty() {
        row.bound_device_id.clone()
    } else {
        client_did.clone()
    };

    if eval.needs_bind {
        let _bind_guard = BIND_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let fresh_eval = fetch_user_info(&token)
            .ok()
            .map(|v| eval_trusted_device(&v))
            .unwrap_or_else(|| eval.clone());
        if !fresh_eval.bound_device_id.is_empty() {
            hb_device_id = fresh_eval.bound_device_id.clone();
            eval = fresh_eval;
        } else if fresh_eval.needs_bind && !fresh_eval.needs_relogin {
            if let Some(assigned) = bind_device_once(&token, &client_did) {
                hb_device_id = assigned;
                eval.state = "bound".into();
                eval.trusted = true;
                eval.needs_bind = false;
            }
        }
    }

    let hb_resp = call_json(base_req("POST", EP_HEARTBEAT, &token, Some(&hb_device_id)).call());
    let (trusted, needs_relogin, msg) = match hb_resp {
        Ok(val) => {
            let data = val.get("data").unwrap_or(&val);
            let td_ok = data["trusted_device"].as_bool().unwrap_or(true);
            let seen = text(&data["last_seen_at"]);
            let m = if !td_ok {
                "心跳已送达，但上游标记设备未受信任，建议网页重登后重导凭据".to_string()
            } else if !seen.is_empty() {
                format!("设备心跳正常（last_seen_at={seen}）")
            } else {
                "设备心跳正常".to_string()
            };
            (td_ok, !td_ok, m)
        }
        Err((code, body)) => {
            let relogin = code == 401
                || body.contains("200811")
                || body.contains("device_bind_required")
                || body.contains("device_session_mismatch");
            let m = if relogin {
                format!("心跳失败 (HTTP {code})：设备会话不匹配，请在网页端重登后重新导入凭据")
            } else {
                format!("心跳失败 (HTTP {code})")
            };
            (false, relogin, m)
        }
    };

    let state_label = if !eval.state.is_empty() {
        eval.state
    } else if trusted {
        "bound".into()
    } else {
        "unknown".into()
    };
    let now_str = crate::fs_utils::now_iso();
    let _ = update_account(state, id, |a| {
        a.device_id = client_did.clone();
        if !hb_device_id.is_empty() && hb_device_id != client_did {
            a.bound_device_id = hb_device_id.clone();
        }
        a.device_bind_state = state_label.clone();
        a.trusted = trusted;
        a.needs_relogin = needs_relogin;
        a.last_heartbeat_at = Some(now_str);
        Ok(())
    });

    Ok(RaccoonHealthResult {
        id: row.id,
        name: row.name,
        device_bind_state: state_label,
        trusted,
        needs_relogin,
        bound_device_id: hb_device_id,
        message: msg,
    })
}

fn cst_offset() -> FixedOffset {
    FixedOffset::east_opt(8 * 3600).unwrap()
}

fn parse_iso_ts(raw: &str) -> Option<DateTime<FixedOffset>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    DateTime::parse_from_rfc3339(trimmed)
        .ok()
        .map(|dt| dt.with_timezone(&cst_offset()))
}

pub(crate) fn build_quota_packages(
    balance: &Value,
    income_items: Option<&[Value]>,
    now_ts: i64,
) -> (Vec<RaccoonCreditPackage>, Option<i64>) {
    let mut packages: Vec<RaccoonCreditPackage> = Vec::new();
    let mut cycle_end: Option<i64> = None;

    if let Some(items) = income_items {
        let mut active_grants: Vec<(i64, f64, String)> = Vec::new();
        let mut rewards: Vec<(Option<i64>, f64, String)> = Vec::new();

        for item in items {
            let biz = text(&item["biz_type"]);
            let pts = num_pos(&item["points"]);
            if pts <= 0.0 {
                continue;
            }
            if biz == "daily_grant" {
                let Some(exp) = parse_iso_ts(text(&item["expire_at"])) else {
                    continue;
                };
                if exp.timestamp() <= now_ts {
                    continue;
                }
                let label = parse_iso_ts(text(&item["grant_at"]))
                    .map(|dt| format!("每日积分 {}", dt.format("%m-%d")))
                    .or_else(|| {
                        parse_iso_ts(text(&item["created_at"]))
                            .map(|dt| format!("每日积分 {}", dt.format("%m-%d %H:%M")))
                    })
                    .unwrap_or_else(|| "每日积分".into());
                active_grants.push((exp.timestamp(), pts, label));
            } else if biz == "reward_grant" {
                let exp = parse_iso_ts(text(&item["expire_at"])).map(|d| d.timestamp());
                let label = parse_iso_ts(text(&item["created_at"]))
                    .map(|dt| format!("奖励积分 {}", dt.format("%m-%d %H:%M")))
                    .unwrap_or_else(|| "奖励积分".into());
                rewards.push((exp, pts, label));
            }
        }

        if !active_grants.is_empty() || !rewards.is_empty() {
            active_grants.sort_by_key(|(exp, _, _)| *exp);
            let daily_pool = num_pos(&balance["daily_points"]);
            let granted_sum: f64 = active_grants.iter().map(|(_, p, _)| *p).sum();
            let remaining_pool = if daily_pool > 0.0 {
                daily_pool
            } else {
                granted_sum
            };
            let mut consume = (granted_sum - remaining_pool).max(0.0);
            for (exp, pts, label) in active_grants {
                let used = consume.min(pts);
                consume -= used;
                if pts - used > 0.0 {
                    cycle_end = Some(cycle_end.map_or(exp, |c| c.min(exp)));
                }
                packages.push(RaccoonCreditPackage {
                    name: label,
                    total: pts,
                    used,
                    end: Some(exp),
                });
            }
            let daily_extra = remaining_pool - granted_sum;
            if daily_extra > 0.0 {
                packages.push(RaccoonCreditPackage {
                    name: "每日积分（流水未覆盖）".into(),
                    total: daily_extra,
                    used: 0.0,
                    end: None,
                });
            }
            for (exp, pts, label) in rewards {
                if let Some(e) = exp {
                    cycle_end = Some(cycle_end.map_or(e, |c| c.min(e)));
                }
                packages.push(RaccoonCreditPackage {
                    name: label,
                    total: pts,
                    used: 0.0,
                    end: exp,
                });
            }
            for (label, key) in [
                ("月度积分", "monthly_points"),
                ("充值积分", "topup_points"),
            ] {
                let v = num_pos(&balance[key]);
                if v > 0.0 {
                    packages.push(RaccoonCreditPackage {
                        name: label.into(),
                        total: v,
                        used: 0.0,
                        end: None,
                    });
                }
            }
            return (packages, cycle_end);
        }
    }

    for (label, key) in [
        ("每日额度", "daily_points"),
        ("奖励积分", "reward_points"),
        ("月度积分", "monthly_points"),
        ("充值积分", "topup_points"),
    ] {
        let v = num_pos(&balance[key]);
        if v > 0.0 {
            packages.push(RaccoonCreditPackage {
                name: label.into(),
                total: v,
                used: 0.0,
                end: None,
            });
        }
    }
    (packages, None)
}

/// 查询小浣熊单账号积分余额 + 逐笔到期阶梯。
pub fn fetch_credits(state: &AppState, row: &RaccoonAccountView) -> RaccoonCreditSnapshot {
    let mut snap = RaccoonCreditSnapshot {
        id: row.id.clone(),
        name: row.name.clone(),
        ..Default::default()
    };
    let token = match load_token(&state.data_dir, &row.id) {
        Ok(t) => t,
        Err(e) => {
            snap.error = Some(e);
            return snap;
        }
    };
    let bal_val = match call_json(base_req("GET", EP_BALANCE, &token, None).call()) {
        Ok(v) => v,
        Err((code, msg)) => {
            snap.remaining = row.credits_remaining.unwrap_or_default();
            snap.total = snap.remaining;
            snap.daily_points = row.daily_points.unwrap_or_default();
            snap.monthly_points = row.monthly_points.unwrap_or_default();
            snap.reward_points = row.reward_points.unwrap_or_default();
            snap.recharge_points = row.recharge_points.unwrap_or_default();
            snap.updated_at = row.credits_updated_at.unwrap_or_default();
            snap.error = Some(if code == 401 {
                "小浣熊登录已失效 (401)，请重新导入 xhx_token".into()
            } else {
                format!("查询余额失败 (HTTP {code}): {msg}")
            });
            return snap;
        }
    };
    let data = bal_val.get("data").unwrap_or(&bal_val);
    let Some(avail) = num_nonneg(&data["available_points"]) else {
        snap.error = Some("余额响应缺少 available_points".into());
        return snap;
    };
    let daily = num_pos(&data["daily_points"]);
    let monthly = num_pos(&data["monthly_points"]);
    let reward = num_pos(&data["reward_points"]);
    let recharge = num_pos(&data["topup_points"]);

    let income_items = call_json(
        base_req(
            "GET",
            &format!("{EP_BILLS}?paging.limit=60&type=income"),
            &token,
            None,
        )
        .call(),
    )
    .ok()
    .and_then(|v| v["data"]["items"].as_array().cloned());

    let now_ts = Utc::now().timestamp();
    let (packages, cycle_end) = build_quota_packages(data, income_items.as_deref(), now_ts);

    snap.remaining = avail;
    snap.total = avail;
    snap.daily_points = daily;
    snap.monthly_points = monthly;
    snap.reward_points = reward;
    snap.recharge_points = recharge;
    snap.cycle_end = cycle_end;
    snap.packages = packages;
    snap.updated_at = now_ts;

    let _ = update_account(state, &row.id, |a| {
        a.credits_remaining = Some(avail);
        a.daily_points = Some(daily);
        a.monthly_points = Some(monthly);
        a.reward_points = Some(reward);
        a.recharge_points = Some(recharge);
        a.credits_updated_at = Some(now_ts);
        Ok(())
    });

    snap
}

/// 合规只读检查今日每日积分状态（绝不调用滑块/领取接口）。
pub fn check_daily_status(state: &AppState, row: &RaccoonAccountView) -> RaccoonDailyStatus {
    let checked_at = crate::fs_utils::now_iso();
    let token = match load_token(&state.data_dir, &row.id) {
        Ok(t) => t,
        Err(e) => {
            return RaccoonDailyStatus {
                id: row.id.clone(),
                name: row.name.clone(),
                status: "relogin".into(),
                points: None,
                message: e,
                checked_at,
            };
        }
    };

    let setting = call_json(base_req("GET", EP_OFFICE_SETTING, &token, None).call());
    let (status, points, message) = match setting {
        Ok(val) => {
            if let Some(claim) = val
                .get("data")
                .and_then(|d| d.get("daily_point_claim"))
                .filter(|v| v.is_object())
            {
                let st = text(&claim["status"]);
                let pts = num_nonneg(&claim["points"]);
                match st {
                    "claimed" => (
                        "claimed".to_string(),
                        pts,
                        "今日每日积分已领取".to_string(),
                    ),
                    "claimable" => (
                        "claimable".to_string(),
                        pts,
                        "今日每日积分可领取（请点击「打开官网领取」完成网页滑块验证）".to_string(),
                    ),
                    other => (
                        "unknown".to_string(),
                        pts,
                        format!("今日每日积分状态：{other}"),
                    ),
                }
            } else {
                // 未灰度老账号回落检查今日 income 流水
                match call_json(
                    base_req(
                        "GET",
                        &format!("{EP_BILLS}?paging.limit=60&type=income"),
                        &token,
                        None,
                    )
                    .call(),
                ) {
                    Ok(bills) => {
                        let today = Utc::now().with_timezone(&cst_offset()).date_naive();
                        let found = bills["data"]["items"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter(|it| text(&it["biz_type"]) == "daily_grant")
                            .filter_map(|it| {
                                let pts = num_pos(&it["points"]);
                                let dt = parse_iso_ts(text(&it["grant_at"]))
                                    .or_else(|| parse_iso_ts(text(&it["created_at"])))?;
                                (pts > 0.0 && dt.date_naive() == today).then_some(pts)
                            })
                            .fold(None::<f64>, |acc, p| Some(acc.map_or(p, |a| a.max(p))));
                        if let Some(pts) = found {
                            (
                                "claimed".to_string(),
                                Some(pts),
                                format!("今日已发放每日积分 +{pts}"),
                            )
                        } else {
                            (
                                "claimable".to_string(),
                                None,
                                "今日尚未发放每日积分（请打开小浣熊网页端查看并领取）".to_string(),
                            )
                        }
                    }
                    Err((401, _)) => (
                        "relogin".to_string(),
                        None,
                        "会话已失效 (401)，请重新导入 xhx_token".to_string(),
                    ),
                    Err((code, _)) => (
                        "error".to_string(),
                        None,
                        format!("读取每日积分流水失败 (HTTP {code})"),
                    ),
                }
            }
        }
        Err((401, _)) => (
            "relogin".to_string(),
            None,
            "会话已失效 (401)，请重新导入 xhx_token".to_string(),
        ),
        Err((code, msg)) => (
            "error".to_string(),
            None,
            format!("查询每日积分状态失败 (HTTP {code}): {msg}"),
        ),
    };

    let _ = update_account(state, &row.id, |a| {
        a.last_daily_status = Some(status.clone());
        if status == "relogin" {
            a.needs_relogin = true;
        }
        Ok(())
    });

    RaccoonDailyStatus {
        id: row.id.clone(),
        name: row.name.clone(),
        status,
        points,
        message,
        checked_at,
    }
}

pub(crate) fn parse_catalog(body: &Value) -> Result<Vec<RaccoonModelInfo>, String> {
    let categories = body
        .get("data")
        .and_then(|d| d.get("categories"))
        .and_then(Value::as_array)
        .ok_or("小浣熊模型目录缺少 categories 字段")?;

    let mut seen: HashSet<String> = HashSet::new();
    let mut out = Vec::new();
    for cat in categories {
        let cat_name = ["name", "title", "category_name"]
            .iter()
            .map(|k| text(&cat[*k]))
            .find(|s| !s.is_empty())
            .unwrap_or("默认")
            .to_string();
        let Some(models) = cat.get("models").and_then(Value::as_array) else {
            continue;
        };
        for item in models {
            let id = ["name", "model_name", "id"]
                .iter()
                .map(|k| text(&item[*k]))
                .find(|s| !s.is_empty())
                .unwrap_or_default();
            if id.is_empty() || !seen.insert(id.to_ascii_lowercase()) {
                continue;
            }
            let display = ["display_name", "title", "name"]
                .iter()
                .map(|k| text(&item[*k]))
                .find(|s| !s.is_empty())
                .unwrap_or(id);
            let tags: HashSet<String> = item
                .get("tags")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(|s| s.to_ascii_lowercase())
                .collect();
            let supports_images = (!tags.is_empty()).then(|| tags.contains("vision"));
            let multiplier = num_nonneg(&item["billing_effective_multiplier"]);
            let max_input_tokens = item
                .get("context_length")
                .or_else(|| item.get("max_input_tokens"))
                .and_then(Value::as_u64)
                .filter(|&v| v > 0);
            out.push(RaccoonModelInfo {
                id: id.to_string(),
                name: display.to_string(),
                category: cat_name.clone(),
                multiplier,
                max_input_tokens,
                supports_images,
                supports_tool_call: Some(true),
            });
        }
    }
    if out.is_empty() {
        return Err("小浣熊模型目录为空".into());
    }
    Ok(out)
}

/// 判定小浣熊模型是否为 0× 免费模型（如 `sn-sensenova-6-9-flash`），
/// 免费模型取号时豁免零积分与保留积分过滤。
pub fn is_free_model(data_dir: &Path, model: &str) -> bool {
    let trimmed = model.trim();
    let stripped = trimmed
        .strip_prefix("raccoon/")
        .or_else(|| trimmed.strip_prefix("Raccoon/"))
        .unwrap_or(trimmed);
    resolve_model(data_dir, stripped)
        .and_then(|m| m.multiplier)
        .is_some_and(|mul| mul <= 0.0)
}

/// 使用任一启用账号同步小浣熊最新模型目录并落库。
pub fn sync_models(state: &AppState) -> Result<Vec<RaccoonModelInfo>, String> {
    let rows = accounts(state)?;
    let mut last_err = "请先导入至少一个小浣熊账号再同步模型目录".to_string();
    for row in rows.iter().filter(|a| a.enabled).chain(rows.iter().filter(|a| !a.enabled)) {
        let Ok(token) = load_token(&state.data_dir, &row.id) else {
            continue;
        };
        match call_json(base_req("GET", EP_MODELS, &token, None).call()) {
            Ok(body) => {
                let parsed = parse_catalog(&body)?;
                store::db(&state.data_dir).kv_set(MODELS_KEY, &parsed)?;
                return Ok(parsed);
            }
            Err((code, msg)) => {
                last_err = format!("同步模型目录失败 (HTTP {code}): {msg}");
            }
        }
    }
    Err(last_err)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_jwt(payload: Value) -> String {
        let h = general_purpose::URL_SAFE_NO_PAD.encode(r#"{"alg":"HS256"}"#);
        let p = general_purpose::URL_SAFE_NO_PAD.encode(payload.to_string());
        format!("{h}.{p}.sig")
    }

    #[test]
    fn parse_import_accepts_jwt_json_and_cookie() {
        let tok = fake_jwt(json!({"sub": "u_42", "name": "Alice", "exp": 1900000000}));
        let p1 = parse_import_raw(&tok).unwrap();
        assert_eq!(p1.uid, "u_42");
        assert_eq!(p1.nickname, "Alice");
        assert_eq!(p1.expires_at, 1900000000);

        let p2 = parse_import_raw(&format!(r#"{{"xhx_token":"{tok}","nickname":"Bob"}}"#)).unwrap();
        assert_eq!(p2.uid, "u_42");
        assert_eq!(p2.nickname, "Bob");

        let p3 = parse_import_raw(&format!("foo=1; xhx_token={tok}; bar=2")).unwrap();
        assert_eq!(p3.access_token, tok);
        assert_eq!(p3.uid, "u_42");
    }

    #[test]
    fn derive_device_id_is_deterministic_and_within_64_chars() {
        let d1 = derive_device_id("user-123");
        let d2 = derive_device_id("user-123");
        assert_eq!(d1, d2);
        assert!(d1.starts_with("dev"));
        assert_eq!(d1.len(), 56);
        assert!(d1.len() <= 64);
    }

    #[test]
    fn trusted_device_never_binds_on_suspicious() {
        let suspicious = json!({"data": {"trusted_device": {
            "device_bind_state": "suspicious",
            "trusted": false,
            "needs_relogin": true,
            "needs_bind": true,
            "reason": "device_session_mismatch"
        }}});
        let e = eval_trusted_device(&suspicious);
        assert!(e.needs_relogin);
        assert!(!e.needs_bind, "suspicious 会话绝不能触发 bind");

        let unbound = json!({"data": {"trusted_device": {
            "device_bind_state": "unbound",
            "trusted": false,
            "needs_bind": true
        }}});
        let e2 = eval_trusted_device(&unbound);
        assert!(!e2.needs_relogin);
        assert!(e2.needs_bind);

        let bound = json!({"data": {"trusted_device": {
            "device_bind_state": "bound",
            "bound": true,
            "trusted": true,
            "device_id": "dev-assigned-1"
        }}});
        let e3 = eval_trusted_device(&bound);
        assert!(!e3.needs_relogin);
        assert!(!e3.needs_bind);
        assert_eq!(e3.bound_device_id, "dev-assigned-1");
    }

    #[test]
    fn quota_packages_allocates_consumption_earliest_first() {
        let bal = json!({"daily_points": 350, "reward_points": 50, "monthly_points": 0, "topup_points": 0});
        let items = vec![
            json!({"biz_type": "daily_grant", "points": 300, "grant_at": "2026-12-18T00:00:00+08:00", "expire_at": "2026-12-25T23:59:59+08:00"}),
            json!({"biz_type": "daily_grant", "points": 300, "grant_at": "2026-12-19T00:00:00+08:00", "expire_at": "2026-12-26T23:59:59+08:00"}),
            json!({"biz_type": "reward_grant", "points": 50, "created_at": "2026-12-10T10:00:00+08:00"}),
        ];
        let now = parse_iso_ts("2026-12-19T12:00:00+08:00").unwrap().timestamp();
        let (pkgs, end) = build_quota_packages(&bal, Some(&items), now);
        assert_eq!(pkgs.len(), 3);
        // 600 granted - 350 remaining = 250 consumed from earliest grant (300 -> 50 left)
        assert_eq!(pkgs[0].used, 250.0);
        assert_eq!(pkgs[1].used, 0.0);
        assert_eq!(end, pkgs[0].end);
    }

    #[test]
    fn catalog_parses_and_deduplicates() {
        let body = json!({"data": {"categories": [
            {"name": "旗舰", "models": [
                {"name": "SenseChat-Pro", "display_name": "商汤旗舰", "billing_effective_multiplier": 0, "tags": ["vision", "reasoning"]},
                {"name": "sensechat-pro", "billing_effective_multiplier": 1}
            ]}
        ]}});
        let list = parse_catalog(&body).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].id, "SenseChat-Pro");
        assert_eq!(list[0].multiplier, Some(0.0));
        assert_eq!(list[0].supports_images, Some(true));
        assert_eq!(list[0].category, "旗舰");
    }

    #[test]
    fn pool_settings_backward_compatible_and_settings_validate() {
        let dir = std::env::temp_dir().join(format!(
            "aiwork_raccoon_cfg_test_{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        // 旧版仅含 enabled 的 JSON 反序列化应保留新字段默认值
        store::db(&dir)
            .kv_set(POOL_CONFIG_KEY, &json!({ "enabled": true }))
            .unwrap();
        let row = load_pool_settings(&dir);
        assert!(row.enabled);
        assert_eq!(row.strategy, "");
        assert_eq!(row.account_concurrency_limit, 1);
        assert_eq!(row.reserve_credits, None);

        // set_pool_enabled 不应覆盖已有策略/并发/保留积分
        let custom = RaccoonPoolSettingsRow {
            enabled: true,
            strategy: "fair_rotation".into(),
            account_concurrency_limit: 3,
            reserve_credits: Some(50.0),
        };
        save_pool_settings(&dir, &custom).unwrap();
        set_pool_enabled(&dir, false).unwrap();
        let after = load_pool_settings(&dir);
        assert!(!after.enabled);
        assert_eq!(after.strategy, "fair_rotation");
        assert_eq!(after.account_concurrency_limit, 3);
        assert_eq!(after.reserve_credits, Some(50.0));

        // RaccoonSettings 默认值与合法性校验
        let def = load_settings(&dir);
        assert!(def.heartbeat_enabled);
        assert_eq!(def.heartbeat_interval_hours, 6);
        assert_eq!(def.catalog_sync_hhmm, "05:55");
        let mut bad = def.clone();
        bad.catalog_sync_hhmm = "25:99".into();
        assert!(save_settings(&dir, &bad).is_err());

        let mut good = def;
        good.heartbeat_interval_hours = 99; // 应 clamp 到 24
        good.credits_sync_interval_hours = 0; // 应 clamp 到 1
        good.catalog_sync_hhmm = "06:15".into();
        good.daily_check_hhmm = "10:00".into();
        good.diag_enabled = true;
        let saved = save_settings(&dir, &good).unwrap();
        assert_eq!(saved.heartbeat_interval_hours, 24);
        assert_eq!(saved.credits_sync_interval_hours, 1);
        assert_eq!(load_settings(&dir), saved);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
