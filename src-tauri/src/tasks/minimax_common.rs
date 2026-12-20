//! MiniMax Code 的协议、Vault 凭证和 SQLite 元数据。所有时间戳（签名除外）为 Unix 秒。

use std::path::Path;
use std::sync::Mutex;

use chrono::{Local, Utc};
use md5::{Digest, Md5};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::{state::AppState, store, vault};

pub(super) const ACCOUNTS: &str = "minimax_accounts";
const MODELS: &str = "minimax_models";
pub const POOL_CONFIG_KEY: &str = "minimax_pool_config";
pub const SETTINGS_KEY: &str = "minimax_settings";
const NS: &str = "minimax";
pub const CLIENT_ID: &str = "mcode-public";
pub const SCOPE: &str = "agent.default";
pub const AUDIENCE: &str = "agent-backend";
const UNAUTHORIZED: &str = "MiniMax 登录已失效 (401)，请重新登录";

struct Hosts {
    mavis: &'static str,
    oauth: &'static str,
    matrix: &'static str,
    gateway: &'static str,
    #[allow(dead_code)] // 开放平台与账号、签到的根地址分开，供后续网关使用。
    open_platform: &'static str,
}

pub fn region(value: Option<&str>) -> Result<&'static str, String> {
    match value
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "" | "cn" => Ok("cn"),
        "en" => Ok("en"),
        _ => Err("MiniMax 区域仅支持 cn 或 en".into()),
    }
}

fn hosts(zone: &str) -> Hosts {
    if zone == "en" {
        Hosts {
            mavis: "https://agent.minimax.io",
            oauth: "https://account.minimax.io",
            matrix: "https://agent.minimax.io",
            gateway: "https://agent.minimax.io",
            open_platform: "https://platform.minimax.io",
        }
    } else {
        Hosts {
            mavis: "https://agent.minimax.cn",
            oauth: "https://account.minimax.cn",
            matrix: "https://agent.minimaxi.com",
            gateway: "https://agent.minimaxi.com",
            open_platform: "https://www.minimaxi.com",
        }
    }
}

#[derive(Clone, Serialize, Deserialize, Default)]
pub struct MiniMaxAccountView {
    pub id: String,
    pub name: String,
    pub region: String,
    pub account: String,
    pub account_id: String,
    pub real_user_id: String,
    pub has_refresh_token: bool,
    pub expires_at: i64,
    pub issued_at: i64,
    pub credits_remaining: Option<f64>,
    pub credits_total: Option<f64>,
    pub credits_updated_at: Option<i64>,
    pub last_checkin_at: Option<String>,
    pub last_checkin_status: Option<String>,
    pub last_checkin_credit: Option<f64>,
    pub enabled: bool,
    pub note: String,
    pub created_at: String,
}

pub fn read_kv<T: serde::de::DeserializeOwned + Default>(
    state: &AppState,
    key: &str,
) -> Result<T, String> {
    match store::db(&state.data_dir).kv_get_raw_checked(key)? {
        Some(raw) => serde_json::from_str(&raw).map_err(|_| format!("MiniMax 数据损坏 ({key})")),
        None => Ok(T::default()),
    }
}

pub fn accounts(state: &AppState) -> Result<Vec<MiniMaxAccountView>, String> {
    read_kv(state, ACCOUNTS)
}

fn save_accounts(state: &AppState, rows: &[MiniMaxAccountView]) -> Result<(), String> {
    store::db(&state.data_dir).kv_set(ACCOUNTS, &rows)
}

fn find<'a>(
    rows: &'a mut [MiniMaxAccountView],
    id: &str,
) -> Result<&'a mut MiniMaxAccountView, String> {
    rows.iter_mut()
        .find(|a| a.id == id)
        .ok_or_else(|| "MiniMax 账号不存在".into())
}

pub fn update_account(
    state: &AppState,
    id: &str,
    edit: impl FnOnce(&mut MiniMaxAccountView) -> Result<(), String>,
) -> Result<MiniMaxAccountView, String> {
    let _pool = state.minimax_pool_lock();
    let mut rows = accounts(state)?;
    let row = find(&mut rows, id)?;
    edit(row)?;
    let result = row.clone();
    save_accounts(state, &rows)?;
    Ok(result)
}

pub fn remove_account(state: &AppState, id: &str) -> Result<(), String> {
    let _pool = state.minimax_pool_lock();
    let mut rows = accounts(state)?;
    let index = rows
        .iter()
        .position(|a| a.id == id)
        .ok_or("MiniMax 账号不存在")?;
    rows.remove(index);
    save_accounts(state, &rows)?;
    vault::ns_remove(&state.data_dir, NS, id);
    Ok(())
}

pub fn text(v: &Value) -> &str {
    v.as_str().unwrap_or_default().trim()
}

fn number(v: &Value) -> Option<f64> {
    v.as_f64()
        .or_else(|| text(v).parse().ok())
        .filter(|n| n.is_finite())
}

fn identifier(v: &Value) -> String {
    v.as_u64()
        .map(|n| n.to_string())
        .unwrap_or_else(|| text(v).to_owned())
}

fn numeric_id(s: &str) -> bool {
    s.bytes().all(|b| b.is_ascii_digit()) && s.bytes().any(|b| b != b'0')
}

#[derive(Default)]
struct Profile {
    account_id: String,
    real_user_id: String,
    account: String,
}

impl Profile {
    fn parse(body: &Value) -> Self {
        let data = body.get("data").unwrap_or(body);
        let info = data.get("userInfo").unwrap_or(data);
        let field = |keys: &[&str]| {
            [info, data, body]
                .into_iter()
                .flat_map(|obj| keys.iter().map(move |k| identifier(&obj[*k])))
                .find(|s| !s.is_empty())
                .unwrap_or_default()
        };
        let mut real_user_id = field(&["realUserID", "real_user_id"]);
        if !numeric_id(&real_user_id) {
            real_user_id.clear();
        }
        let mut account_id = field(&["userID", "user_id", "account_id", "userId"]);
        if account_id.is_empty() {
            account_id.clone_from(&real_user_id);
        }
        let mut account = field(&["name", "nickname", "account", "username", "email"]);
        if account.is_empty() {
            let digits: String = field(&["phone"])
                .chars()
                .filter(char::is_ascii_digit)
                .collect();
            if digits.len() >= 7 {
                account = format!("{}****{}", &digits[..3], &digits[digits.len() - 4..]);
            }
        }
        Self {
            account_id,
            real_user_id,
            account,
        }
    }

    fn apply(self, row: &mut MiniMaxAccountView) {
        if !self.account_id.is_empty() {
            row.account_id = self.account_id;
        }
        if !self.real_user_id.is_empty() {
            row.real_user_id = self.real_user_id;
        }
        if !self.account.is_empty() {
            row.account = self.account;
        }
    }
}

// 凭证对只在内存和 Vault 中出现，禁止塞入账号 DTO 或透传上游响应到日志。
struct Tokens {
    access: String,
    refresh: String,
    issued: i64,
    expires: i64,
}

impl Tokens {
    fn parse(body: &Value, previous: &str) -> Result<Self, String> {
        let access = text(&body["access_token"]);
        if access.is_empty() || !access.bytes().all(|b| b.is_ascii_graphic()) {
            return Err("MiniMax access_token 缺失或格式无效".into());
        }
        let kind = text(&body["token_type"]);
        if !kind.is_empty() && !kind.eq_ignore_ascii_case("bearer") {
            return Err("MiniMax 仅支持 Bearer 凭证".into());
        }
        let refresh = text(&body["refresh_token"]);
        let ttl = number(&body["expires_in"]).unwrap_or_default() as i64;
        let issued = if ttl > 0 { Utc::now().timestamp() } else { 0 };
        Ok(Self {
            access: access.to_owned(),
            refresh: if refresh.is_empty() {
                previous
            } else {
                refresh
            }
            .to_owned(),
            issued,
            expires: issued.saturating_add(ttl.max(0)),
        })
    }

    fn store(&self, state: &AppState, row: &mut MiniMaxAccountView) -> Result<(), String> {
        let value = json!({"access_token": self.access, "refresh_token": self.refresh});
        vault::ns_set(&state.data_dir, NS, &row.id, &value)?;
        row.has_refresh_token = !self.refresh.is_empty();
        row.issued_at = self.issued;
        row.expires_at = self.expires;
        Ok(())
    }
}

fn load_tokens(state: &AppState, id: &str) -> Result<Tokens, String> {
    let value =
        vault::ns_get_checked(&state.data_dir, NS, id)?.ok_or("MiniMax 凭证缺失，请重新登录")?;
    Tokens::parse(&value, "")
}

// 同账号重登与续期不能交错消费轮转票据。网络请求不持有池锁。
static REFRESH: Mutex<()> = Mutex::new(());

pub fn import_account(
    state: &AppState,
    zone: &str,
    body: &Value,
    name: &str,
    note: Option<String>,
) -> Result<MiniMaxAccountView, String> {
    let mut tokens = Tokens::parse(body, "")?;
    let mut incoming = MiniMaxAccountView {
        id: format!("mm-{}", uuid::Uuid::new_v4().simple()),
        region: zone.into(),
        created_at: crate::fs_utils::now_iso(),
        enabled: true,
        ..Default::default()
    };
    Profile::parse(body).apply(&mut incoming);
    // 设备码只能兑换一次。身份接口暂不可用时先保住凭证，签到时再补查。
    if let Ok(profile) = profile(zone, &tokens.access) {
        profile.apply(&mut incoming);
    }
    let _refresh = REFRESH.lock().unwrap_or_else(|e| e.into_inner());
    let _pool = state.minimax_pool_lock();
    let mut rows = accounts(state)?;
    let existing = rows.iter().position(|a| {
        a.region == zone
            && ((!incoming.account_id.is_empty() && a.account_id == incoming.account_id)
                || (!incoming.real_user_id.is_empty() && a.real_user_id == incoming.real_user_id))
    });
    let row = if let Some(index) = existing {
        let row = &mut rows[index];
        if tokens.refresh.is_empty() && row.has_refresh_token {
            tokens.refresh = load_tokens(state, &row.id)?.refresh;
        }
        Profile {
            account_id: incoming.account_id,
            real_user_id: incoming.real_user_id,
            account: incoming.account,
        }
        .apply(row);
        row
    } else {
        rows.push(incoming);
        rows.last_mut().unwrap()
    };
    if !name.trim().is_empty() {
        row.name = name.trim().into();
    } else if row.name.is_empty() {
        row.name = [&row.account, &row.account_id]
            .into_iter()
            .find(|s| !s.is_empty())
            .cloned()
            .unwrap_or_else(|| "MiniMax Code".into());
    }
    if let Some(note) = note {
        row.note = note;
    }
    tokens.store(state, row)?;
    let result = row.clone();
    if let Err(e) = save_accounts(state, &rows) {
        if existing.is_none() {
            vault::ns_remove(&state.data_dir, NS, &result.id);
        }
        return Err(e);
    }
    Ok(result)
}

fn request(method: &str, url: &str) -> ureq::Request {
    super::http_agent(30)
        .request(method, url)
        .set("Accept", "application/json")
        .set("User-Agent", "MiniMaxAgent")
}

fn json_response(response: Result<ureq::Response, ureq::Error>) -> Result<Value, String> {
    let response = match response {
        Ok(r) => r,
        Err(ureq::Error::Status(401, _)) => return Err(UNAUTHORIZED.into()),
        Err(ureq::Error::Status(code, _)) => return Err(format!("MiniMax HTTP {code}")),
        Err(ureq::Error::Transport(_)) => return Err("无法连接 MiniMax，请检查网络".into()),
    };
    let body: Value = response
        .into_json()
        .map_err(|_| "MiniMax 响应不是有效 JSON")?;
    for code in [
        &body["base_resp"]["status_code"],
        &body["statusInfo"]["code"],
    ] {
        match code.as_i64() {
            Some(401) => return Err(UNAUTHORIZED.into()),
            Some(n) if n != 0 => return Err(format!("MiniMax 业务错误 {n}")),
            _ => {}
        }
    }
    Ok(body)
}

/// 设备流在 HTTP 400 中也会携带 authorization_pending 等可恢复状态。
pub fn oauth_form(zone: &str, path: &str, form: &[(&str, &str)]) -> Result<(u16, Value), String> {
    let response = match request("POST", &format!("{}{path}", hosts(zone).oauth)).send_form(form) {
        Ok(r) | Err(ureq::Error::Status(_, r)) => r,
        Err(_) => return Err("MiniMax 授权服务连接失败".into()),
    };
    let status = response.status();
    let body = response.into_json().unwrap_or(Value::Null);
    Ok((status, body))
}

fn md5_hex(s: &str) -> String {
    format!("{:x}", Md5::digest(s.as_bytes()))
}

fn signature(path_query: &str, body: Option<&str>, ms: i64) -> (String, String, String) {
    let second = (ms / 1000).to_string();
    let encoded = urlencoding::encode(path_query)
        .replace("%21", "!")
        .replace("%27", "'")
        .replace("%28", "(")
        .replace("%29", ")")
        .replace("%2A", "*");
    let yy = md5_hex(&format!(
        "{encoded}_{}{}ooui",
        body.unwrap_or("{}"),
        md5_hex(&ms.to_string())
    ));
    let sig = md5_hex(&format!(
        "{second}I*7Cf%WZ#S&%1RlZJ&C2{}",
        body.unwrap_or("")
    ));
    (yy, second, sig)
}

#[derive(Clone, Copy)]
enum Endpoint {
    Profile,
    Membership,
    Claim,
}

fn query(zone: &str, user: &str, gateway: bool, ms: i64, offset: i32) -> String {
    let language = if zone == "en" { "en" } else { "zh" };
    let mut pairs = url::form_urlencoded::Serializer::new(String::new());
    pairs
        .append_pair("device_platform", if gateway { "web" } else { "mcode" })
        .append_pair("biz_id", "3")
        .append_pair("app_id", "3001")
        .append_pair("version_code", "22201");
    if gateway {
        pairs
            .append_pair("is_desktop", "1")
            .append_pair("desktop_version", "2.2.1");
    }
    pairs
        .append_pair("unix", &ms.to_string())
        .append_pair("timezone_offset", &offset.to_string())
        .append_pair("sys_language", language)
        .append_pair("lang", language)
        .append_pair("device_id", "0")
        .append_pair("os_name", "win32")
        .append_pair("browser_name", "mcode")
        .append_pair("user_id", if user.is_empty() { "0" } else { user })
        .append_pair("client", "mcode");
    pairs.finish()
}

fn signed(zone: &str, access: &str, user: &str, endpoint: Endpoint) -> Result<Value, String> {
    let h = hosts(zone);
    let (host, path, body) = match endpoint {
        Endpoint::Profile => (h.matrix, "/v1/api/user/info", None),
        Endpoint::Membership => (
            h.matrix,
            "/matrix/api/v1/commerce/get_membership_info",
            Some("{}"),
        ),
        Endpoint::Claim => (h.gateway, "/minimax-cloud/api/v1/signin/claim", Some("{}")),
    };
    let now = Local::now();
    let ms = now.timestamp_millis();
    let params = query(
        zone,
        user,
        matches!(endpoint, Endpoint::Claim),
        ms,
        now.offset().local_minus_utc(),
    );
    let path_query = format!("{path}?{params}");
    let (yy, second, sig) = signature(&path_query, body, ms);
    let req = request(
        if body.is_some() { "POST" } else { "GET" },
        &format!("{host}{path_query}"),
    )
    .set("Content-Type", "application/json")
    .set("Authorization", &format!("Bearer {access}"))
    .set("yy", &yy)
    .set("x-timestamp", &second)
    .set("x-signature", &sig);
    json_response(match body {
        Some(payload) => req.send_string(payload),
        None => req.call(),
    })
}

fn profile(zone: &str, access: &str) -> Result<Profile, String> {
    signed(zone, access, "", Endpoint::Profile).map(|v| Profile::parse(&v))
}

fn credentials(state: &AppState, id: &str) -> Result<(MiniMaxAccountView, Tokens), String> {
    let _pool = state.minimax_pool_lock();
    let row = find(&mut accounts(state)?, id)?.clone();
    region(Some(&row.region))?;
    let tokens = load_tokens(state, id)?;
    Ok((row, tokens))
}

fn refresh(
    state: &AppState,
    id: &str,
    rejected: Option<&str>,
) -> Result<(MiniMaxAccountView, Tokens), String> {
    let _refresh = REFRESH.lock().unwrap_or_else(|e| e.into_inner());
    let (account, old) = credentials(state, id)?;
    if rejected.is_some_and(|access| access != old.access) {
        // 另一请求已续期，复用新票，避免再次轮转。
        return Ok((account, old));
    }
    if old.refresh.is_empty() {
        return Err("缺少 MiniMax refresh_token，请重新登录".into());
    }
    let (status, data) = oauth_form(
        &account.region,
        "/oauth2/token",
        &[
            ("grant_type", "refresh_token"),
            ("refresh_token", &old.refresh),
            ("client_id", CLIENT_ID),
            ("scope", SCOPE),
            ("audience", AUDIENCE),
        ],
    )?;
    if !matches!(status, 200..=299) || data["error"].is_string() {
        return Err(format!("MiniMax 续期失败 (HTTP {status})，请检查登录状态"));
    }
    let tokens = Tokens::parse(&data, &old.refresh)?;
    let updated = update_account(state, id, |a| {
        same_region(a, &account)?;
        tokens.store(state, a)
    })?;
    Ok((updated, tokens))
}

pub fn refresh_token(state: &AppState, id: &str) -> Result<MiniMaxAccountView, String> {
    refresh(state, id, None).map(|(row, _)| row)
}

pub fn same_region(
    current: &MiniMaxAccountView,
    original: &MiniMaxAccountView,
) -> Result<(), String> {
    if current.region != original.region {
        return Err("MiniMax 账号区域已变更，请重试".into());
    }
    Ok(())
}

// 同一操作（包括补查身份、主请求、兜底）共用一次 401 重试预算。
struct Client<'a> {
    state: &'a AppState,
    account: MiniMaxAccountView,
    tokens: Tokens,
    retried: bool,
}

impl<'a> Client<'a> {
    fn new(state: &'a AppState, row: &MiniMaxAccountView) -> Result<Self, String> {
        let (account, tokens) = credentials(state, &row.id)?;
        same_region(&account, row)?;
        Ok(Self {
            state,
            account,
            tokens,
            retried: false,
        })
    }

    fn call<T>(
        &mut self,
        f: impl Fn(&MiniMaxAccountView, &str) -> Result<T, String>,
    ) -> Result<T, String> {
        let result = f(&self.account, &self.tokens.access);
        if matches!(&result, Err(e) if e == UNAUTHORIZED)
            && !self.retried
            && !self.tokens.refresh.is_empty()
        {
            self.retried = true;
            let (row, tokens) = refresh(self.state, &self.account.id, Some(&self.tokens.access))?;
            same_region(&row, &self.account)?;
            self.account = row;
            self.tokens = tokens;
            return f(&self.account, &self.tokens.access);
        }
        result
    }

    fn resolve_id(&mut self) -> Result<(), String> {
        if numeric_id(&self.account.real_user_id) {
            return Ok(());
        }
        let found = self.call(|a, token| profile(&a.region, token))?;
        self.account = update_account(self.state, &self.account.id, |row| {
            same_region(row, &self.account)?;
            found.apply(row);
            Ok(())
        })?;
        Ok(())
    }
}

pub fn claim(state: &AppState, row: &MiniMaxAccountView) -> Result<Value, String> {
    let mut client = Client::new(state, row)?;
    client.resolve_id()?;
    client.call(|a, token| {
        if !numeric_id(&a.real_user_id) {
            return Err("MiniMax 缺少数字 realUserID，未发起签到".into());
        }
        signed(&a.region, token, &a.real_user_id, Endpoint::Claim)
    })
}

#[derive(Serialize)]
pub struct MiniMaxCreditPackage {
    pub name: String,
    pub total: f64,
    pub used: f64,
    pub end: Option<i64>,
}

#[derive(Default, Serialize)]
pub struct MiniMaxCreditSnapshot {
    pub id: String,
    pub name: String,
    pub region: String,
    pub remaining: f64,
    pub total: f64,
    pub source: String,
    pub cycle_end: Option<i64>,
    pub packages: Vec<MiniMaxCreditPackage>,
    pub error: Option<String>,
    pub updated_at: i64,
}

fn ledger(body: &Value) -> Option<MiniMaxCreditSnapshot> {
    let data = body.get("data").unwrap_or(body);
    let mut snap = MiniMaxCreditSnapshot {
        source: "ledger".into(),
        ..Default::default()
    };
    let rows = match data.get("details") {
        Some(Value::Array(items)) => items,
        None | Some(Value::Null) if number(&data["total_count"]) == Some(0.0) => return Some(snap),
        _ => return None,
    };
    for item in rows {
        let left = number(&item["remaining_amount"])?.max(0.0);
        let total = number(&item["granted_amount"]).unwrap_or(left).max(left);
        let end = number(&item["expire_at_ms"])
            .map(|ms| (ms / 1000.0) as i64)
            .filter(|&s| s > 0);
        snap.remaining += left;
        snap.total += total;
        if left > 0.0 {
            snap.cycle_end = snap.cycle_end.into_iter().chain(end).min();
        }
        let name = match text(&item["name"]) {
            "" => end
                .and_then(|t| chrono::DateTime::from_timestamp(t, 0))
                .map(|dt| dt.with_timezone(&Local).format("%m-%d").to_string())
                .unwrap_or_else(|| "grant".into()),
            s => s.into(),
        };
        snap.packages.push(MiniMaxCreditPackage {
            name,
            total,
            used: total - left,
            end,
        });
    }
    snap.packages.sort_by_key(|p| p.end.unwrap_or(i64::MAX));
    Some(snap)
}

fn membership(body: &Value) -> Option<MiniMaxCreditSnapshot> {
    let data = body.get("data").unwrap_or(body);
    let summary = &data["op_credit_summary"];
    let op_remaining = number(&summary["total_remaining_amount"]).map(|n| n.max(0.0));
    let legacy_remaining = [
        "total_remains_credit",
        "opcredit_balance",
        "daily_login_gift_credit_remaining",
    ]
    .iter()
    .filter_map(|k| number(&data[*k]))
    .map(|n| n.max(0.0))
    .reduce(f64::max);

    let remaining = match (op_remaining, legacy_remaining) {
        (Some(op), Some(leg)) if op <= 0.0 && leg > 0.0 => leg,
        (Some(op), _) => op,
        (None, Some(leg)) => leg,
        (None, None) => return None,
    };
    let mut snap = MiniMaxCreditSnapshot {
        remaining,
        total: remaining,
        source: "membership".into(),
        ..Default::default()
    };
    for (name, key) in [
        ("free", "free_remaining_amount"),
        ("purchased", "purchased_remaining_amount"),
    ] {
        if let Some(total) = number(&summary[key]).filter(|n| *n > 0.0) {
            snap.packages.push(MiniMaxCreditPackage {
                name: name.into(),
                total,
                used: 0.0,
                end: None,
            });
        }
    }
    Some(snap)
}

fn fetch_balance(
    state: &AppState,
    row: &MiniMaxAccountView,
) -> Result<MiniMaxCreditSnapshot, String> {
    let mut client = Client::new(state, row)?;
    let result = client.call(|a, access| {
        let mut url = format!(
            "{}/minimax-cloud/api/v1/credit/details?page_number=1&page_size=100",
            hosts(&a.region).matrix
        );
        if numeric_id(&a.real_user_id) {
            url.push_str("&user_id=");
            url.push_str(&a.real_user_id);
        }
        json_response(
            request("GET", &url)
                .set("Authorization", &format!("Bearer {access}"))
                .call(),
        )
    });
    let ledger_snap = result.as_ref().ok().and_then(ledger);
    if let Some(ref snap) = ledger_snap {
        if snap.remaining > 0.0 || !snap.packages.is_empty() {
            return Ok(MiniMaxCreditSnapshot {
                id: snap.id.clone(),
                name: snap.name.clone(),
                region: snap.region.clone(),
                remaining: snap.remaining,
                total: snap.total,
                source: snap.source.clone(),
                cycle_end: snap.cycle_end,
                packages: snap
                    .packages
                    .iter()
                    .map(|p| MiniMaxCreditPackage {
                        name: p.name.clone(),
                        total: p.total,
                        used: p.used,
                        end: p.end,
                    })
                    .collect(),
                error: snap.error.clone(),
                updated_at: snap.updated_at,
            });
        }
    }
    match client.call(|a, token| signed(&a.region, token, &a.account_id, Endpoint::Membership)) {
        Ok(body) => {
            if let Some(mem) = membership(&body) {
                if mem.remaining > 0.0 || ledger_snap.is_none() {
                    return Ok(mem);
                }
            }
            ledger_snap.ok_or_else(|| "MiniMax 账本与会员信息均未返回可用积分".into())
        }
        Err(e) => ledger_snap.ok_or(e),
    }
}

pub fn credits(state: &AppState, row: &MiniMaxAccountView) -> MiniMaxCreditSnapshot {
    let mut snap = match fetch_balance(state, row) {
        Ok(mut fresh) => {
            fresh.updated_at = Utc::now().timestamp();
            if let Err(e) = update_account(state, &row.id, |a| {
                same_region(a, row)?;
                a.credits_remaining = Some(fresh.remaining);
                a.credits_total = Some(fresh.total);
                a.credits_updated_at = Some(fresh.updated_at);
                Ok(())
            }) {
                fresh.error = Some(e);
            }
            fresh
        }
        Err(e) => MiniMaxCreditSnapshot {
            remaining: row.credits_remaining.unwrap_or_default(),
            total: row.credits_total.unwrap_or_default(),
            updated_at: row.credits_updated_at.unwrap_or_default(),
            source: "cache".into(),
            error: Some(e),
            ..Default::default()
        },
    };
    snap.id.clone_from(&row.id);
    snap.name.clone_from(&row.name);
    snap.region.clone_from(&row.region);
    snap
}

#[derive(Clone, Serialize, Deserialize, Default)]
pub struct MiniMaxModelInfo {
    pub id: String,
    pub name: String,
    pub max_input_tokens: Option<u64>,
    pub max_output_tokens: Option<u64>,
    pub supports_images: Option<bool>,
    pub supports_tool_call: Option<bool>,
    pub supports_reasoning: Option<bool>,
}

fn static_models() -> Vec<MiniMaxModelInfo> {
    ["MiniMax-M4", "MiniMax-M3.1-Flash", "MiniMax-M3"]
        .into_iter()
        .map(|id| MiniMaxModelInfo {
            id: id.into(),
            name: id.replace('-', " "),
            max_input_tokens: Some(1_000_000),
            max_output_tokens: Some(128_000),
            ..Default::default()
        })
        .collect()
}

fn catalog(body: &Value) -> Option<Vec<MiniMaxModelInfo>> {
    let providers = body.get("data").unwrap_or(body)["providers"].as_array()?;
    let provider = providers
        .iter()
        .find(|p| p["providerId"] == "minimax")
        .or_else(|| providers.iter().find(|p| p["providerId"].is_null()))?;
    let cfg = &provider["config"];
    let models = cfg["models"].as_object()?;
    let whitelist = cfg["whitelist"].as_array().filter(|ids| !ids.is_empty());
    let order = cfg["model_order"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str);
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for id in order.chain(models.keys().map(String::as_str)) {
        if !seen.insert(id) || whitelist.is_some_and(|ids| !ids.iter().any(|v| v == id)) {
            continue;
        }
        let Some(raw) = models
            .get(id)
            .filter(|v| v.is_object() && v["enabled"] != false)
        else {
            continue;
        };
        let options = raw["context_window_options"]
            .as_array()
            .into_iter()
            .flatten();
        let context = std::iter::once(&raw["limit"]["context"])
            .chain(options)
            .filter_map(Value::as_u64)
            .max();
        let name = text(&raw["name"]);
        out.push(MiniMaxModelInfo {
            id: id.into(),
            name: if name.is_empty() { id } else { name }.into(),
            max_input_tokens: context,
            max_output_tokens: raw["limit"]["output"].as_u64(),
            supports_images: raw["modalities"]["input"]
                .as_array()
                .map(|a| a.iter().any(|m| m == "image")),
            supports_tool_call: raw["tool_call"].as_bool(),
            supports_reasoning: raw["reasoning"].as_bool(),
        });
    }
    (!out.is_empty()).then_some(out)
}

pub fn models(state: &AppState) -> Result<Vec<MiniMaxModelInfo>, String> {
    let stored: Vec<MiniMaxModelInfo> = read_kv(state, MODELS)?;
    Ok(if stored.is_empty() {
        static_models()
    } else {
        stored
    })
}

fn default_minimax_concurrency() -> u32 {
    1
}

fn default_mm_true() -> bool {
    true
}

fn default_mm_checkin_hhmm() -> String {
    "09:15".into()
}

fn default_mm_renew_hours() -> u32 {
    6
}

fn default_mm_credits_hours() -> u32 {
    2
}

fn default_mm_catalog_hhmm() -> String {
    "05:52".into()
}

/// MiniMax 网关上游池配置（落库 `minimax_pool_config`，兼容旧版仅含 `enabled` 的 JSON）。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MiniMaxPoolSettingsRow {
    #[serde(default)]
    pub enabled: bool,
    /// 调度策略：空串 = 跟随全局 / expire_first / credit_first / fair_rotation / random / weighted / p2c
    #[serde(default)]
    pub strategy: String,
    /// 单账号并发上限（默认 1；0 = 不限）
    #[serde(default = "default_minimax_concurrency")]
    pub account_concurrency_limit: u32,
    /// 池级保留积分（None = 跟随全局 dispatch_policy.reserve_credits）
    #[serde(default)]
    pub reserve_credits: Option<f64>,
}

impl Default for MiniMaxPoolSettingsRow {
    fn default() -> Self {
        Self {
            enabled: false,
            strategy: String::new(),
            account_concurrency_limit: default_minimax_concurrency(),
            reserve_credits: None,
        }
    }
}

pub fn load_pool_settings(data_dir: &Path) -> MiniMaxPoolSettingsRow {
    store::db(data_dir)
        .kv_get_raw_checked(POOL_CONFIG_KEY)
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str::<MiniMaxPoolSettingsRow>(&raw).ok())
        .unwrap_or_default()
}

pub fn save_pool_settings(data_dir: &Path, row: &MiniMaxPoolSettingsRow) -> Result<(), String> {
    store::db(data_dir).kv_set(POOL_CONFIG_KEY, row)
}

/// 网关读取 MiniMax 上游总开关（与 `minimax_pool_config_get/set` 同源）。
pub fn pool_enabled(data_dir: &Path) -> bool {
    load_pool_settings(data_dir).enabled
}

pub fn set_pool_enabled(data_dir: &Path, enabled: bool) -> Result<(), String> {
    let mut row = load_pool_settings(data_dir);
    row.enabled = enabled;
    save_pool_settings(data_dir, &row)
}

/// MiniMax 环境与后台调度配置（落库 `minimax_settings`）。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MiniMaxSettings {
    #[serde(default = "default_mm_true")]
    pub auto_checkin: bool,
    #[serde(default = "default_mm_checkin_hhmm")]
    pub checkin_hhmm: String,
    #[serde(default = "default_mm_true")]
    pub token_renew_enabled: bool,
    #[serde(default = "default_mm_renew_hours")]
    pub token_renew_interval_hours: u32,
    #[serde(default = "default_mm_true")]
    pub credits_sync_enabled: bool,
    #[serde(default = "default_mm_credits_hours")]
    pub credits_sync_interval_hours: u32,
    #[serde(default = "default_mm_true")]
    pub catalog_sync_enabled: bool,
    #[serde(default = "default_mm_catalog_hhmm")]
    pub catalog_sync_hhmm: String,
    #[serde(default)]
    pub diag_enabled: bool,
}

impl Default for MiniMaxSettings {
    fn default() -> Self {
        Self {
            auto_checkin: true,
            checkin_hhmm: default_mm_checkin_hhmm(),
            token_renew_enabled: true,
            token_renew_interval_hours: default_mm_renew_hours(),
            credits_sync_enabled: true,
            credits_sync_interval_hours: default_mm_credits_hours(),
            catalog_sync_enabled: true,
            catalog_sync_hhmm: default_mm_catalog_hhmm(),
            diag_enabled: false,
        }
    }
}

pub fn load_settings(data_dir: &Path) -> MiniMaxSettings {
    let mut s = store::db(data_dir)
        .kv_get_raw_checked(SETTINGS_KEY)
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str::<MiniMaxSettings>(&raw).ok())
        .unwrap_or_default();
    s.token_renew_interval_hours = s.token_renew_interval_hours.clamp(1, 24);
    s.credits_sync_interval_hours = s.credits_sync_interval_hours.clamp(1, 24);
    if !super::raccoon_common::is_valid_hhmm(&s.checkin_hhmm) {
        s.checkin_hhmm = default_mm_checkin_hhmm();
    }
    if !super::raccoon_common::is_valid_hhmm(&s.catalog_sync_hhmm) {
        s.catalog_sync_hhmm = default_mm_catalog_hhmm();
    }
    s
}

pub fn save_settings(data_dir: &Path, input: &MiniMaxSettings) -> Result<MiniMaxSettings, String> {
    let checkin_hhmm = input.checkin_hhmm.trim().to_string();
    if !super::raccoon_common::is_valid_hhmm(&checkin_hhmm) {
        return Err(format!("签到时刻格式无效：{checkin_hhmm}（应为 HH:MM）"));
    }
    let catalog_hhmm = input.catalog_sync_hhmm.trim().to_string();
    if !super::raccoon_common::is_valid_hhmm(&catalog_hhmm) {
        return Err(format!("模型同步时刻格式无效：{catalog_hhmm}（应为 HH:MM）"));
    }
    let normalized = MiniMaxSettings {
        auto_checkin: input.auto_checkin,
        checkin_hhmm,
        token_renew_enabled: input.token_renew_enabled,
        token_renew_interval_hours: input.token_renew_interval_hours.clamp(1, 24),
        credits_sync_enabled: input.credits_sync_enabled,
        credits_sync_interval_hours: input.credits_sync_interval_hours.clamp(1, 24),
        catalog_sync_enabled: input.catalog_sync_enabled,
        catalog_sync_hhmm: catalog_hhmm,
        diag_enabled: input.diag_enabled,
    };
    store::db(data_dir).kv_set(SETTINGS_KEY, &normalized)?;
    Ok(normalized)
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct MiniMaxRefreshBatchResult {
    pub total: usize,
    pub refreshed: usize,
    pub failed: usize,
}

/// 批量刷新全部启用且带 refresh_token 的 MiniMax 账号凭证。
pub fn refresh_tokens_all(state: &AppState) -> Result<MiniMaxRefreshBatchResult, String> {
    let rows = accounts(state)?;
    let mut out = MiniMaxRefreshBatchResult::default();
    for row in rows {
        if !row.enabled || !row.has_refresh_token {
            continue;
        }
        out.total += 1;
        match refresh_token(state, &row.id) {
            Ok(_) => out.refreshed += 1,
            Err(_) => out.failed += 1,
        }
    }
    Ok(out)
}

/// 网关按目录读取账号列表（不依赖 AppState）。
pub fn accounts_for_dir(data_dir: &Path) -> Vec<MiniMaxAccountView> {
    store::db(data_dir)
        .kv_get_raw_checked(ACCOUNTS)
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

/// 网关按目录读取模型列表（空库回退官方静态三模型）。
pub fn models_for_dir(data_dir: &Path) -> Vec<MiniMaxModelInfo> {
    let stored: Vec<MiniMaxModelInfo> = store::db(data_dir)
        .kv_get_raw_checked(MODELS)
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default();
    if stored.is_empty() {
        static_models()
    } else {
        stored
    }
}

/// 按精确 ID 或大小写不敏感匹配 MiniMax 目录条目，返回官方上游模型 ID。
pub fn resolve_model(data_dir: &Path, model: &str) -> Option<MiniMaxModelInfo> {
    let key = model.trim();
    if key.is_empty() {
        return None;
    }
    let list = models_for_dir(data_dir);
    list.iter()
        .find(|m| m.id.eq_ignore_ascii_case(key))
        .cloned()
        .or_else(|| {
            let norm = key.to_ascii_lowercase().replace('_', "-");
            list.into_iter()
                .find(|m| m.id.to_ascii_lowercase().replace('_', "-") == norm)
        })
}

/// MiniMax 免费可用模型判定：0 积分免费账号对 `MiniMax-M3`、`MiniMax-M3.1-Flash`
/// 同样为 `available`，调度时可豁免零积分与保留积分过滤（付费模型如 `MiniMax-M4` 不豁免）。
pub fn is_free_model(model: &str) -> bool {
    let trimmed = model.trim();
    let stripped = trimmed
        .strip_prefix("minimax/")
        .or_else(|| trimmed.strip_prefix("MiniMax/"))
        .unwrap_or(trimmed);
    let norm = stripped.to_ascii_lowercase().replace('_', "-");
    matches!(norm.as_str(), "minimax-m3" | "minimax-m3.1-flash")
}

/// 网关请求期从 Vault 解析出的 MiniMax 凭证快照（零落盘、不入日志）。
#[derive(Clone)]
pub struct MiniMaxCreds {
    pub name: String,
    pub access_token: String,
    pub has_refresh_token: bool,
    pub mavis_host: String,
}

fn load_tokens_for_dir(data_dir: &Path, id: &str) -> Result<Tokens, String> {
    let value = vault::ns_get_checked(data_dir, NS, id)?.ok_or("MiniMax 凭证缺失，请重新登录")?;
    Tokens::parse(&value, "")
}

/// 网关按账号 ID 解析凭证与 Mavis 聊天主机。
pub fn load_creds_for_dir(data_dir: &Path, id: &str) -> Result<MiniMaxCreds, String> {
    let _pool = crate::state::minimax_pool_lock_global();
    let rows = accounts_for_dir(data_dir);
    let row = rows
        .into_iter()
        .find(|a| a.id == id)
        .ok_or_else(|| "MiniMax 账号不存在".to_string())?;
    let zone = region(Some(&row.region))?;
    let tokens = load_tokens_for_dir(data_dir, id)?;
    Ok(MiniMaxCreds {
        name: row.name,
        access_token: tokens.access,
        has_refresh_token: !tokens.refresh.is_empty(),
        mavis_host: hosts(zone).mavis.to_string(),
    })
}

/// 网关收到上游 401 时复用同一刷新互斥锁轮转 OAuth 票据并回写 Vault 与元数据。
pub fn refresh_for_dir(
    data_dir: &Path,
    id: &str,
    rejected_access: &str,
) -> Result<MiniMaxCreds, String> {
    let _refresh = REFRESH.lock().unwrap_or_else(|e| e.into_inner());
    let (account, old) = {
        let _pool = crate::state::minimax_pool_lock_global();
        let rows = accounts_for_dir(data_dir);
        let row = rows
            .into_iter()
            .find(|a| a.id == id)
            .ok_or_else(|| "MiniMax 账号不存在".to_string())?;
        region(Some(&row.region))?;
        let tokens = load_tokens_for_dir(data_dir, id)?;
        (row, tokens)
    };
    if !rejected_access.is_empty() && rejected_access != old.access {
        let zone = region(Some(&account.region))?;
        return Ok(MiniMaxCreds {
            name: account.name,
            access_token: old.access,
            has_refresh_token: !old.refresh.is_empty(),
            mavis_host: hosts(zone).mavis.to_string(),
        });
    }
    if old.refresh.is_empty() {
        return Err("缺少 MiniMax refresh_token，请重新登录".into());
    }
    let (status, data) = oauth_form(
        &account.region,
        "/oauth2/token",
        &[
            ("grant_type", "refresh_token"),
            ("refresh_token", &old.refresh),
            ("client_id", CLIENT_ID),
            ("scope", SCOPE),
            ("audience", AUDIENCE),
        ],
    )?;
    if !matches!(status, 200..=299) || data["error"].is_string() {
        return Err(format!("MiniMax 续期失败 (HTTP {status})，请检查登录状态"));
    }
    let tokens = Tokens::parse(&data, &old.refresh)?;
    let zone = {
        let _pool = crate::state::minimax_pool_lock_global();
        let mut rows = accounts_for_dir(data_dir);
        let row = find(&mut rows, id)?;
        same_region(row, &account)?;
        let value = json!({"access_token": tokens.access, "refresh_token": tokens.refresh});
        vault::ns_set(data_dir, NS, &row.id, &value)?;
        row.has_refresh_token = !tokens.refresh.is_empty();
        row.issued_at = tokens.issued;
        row.expires_at = tokens.expires;
        let zone = region(Some(&row.region))?;
        store::db(data_dir).kv_set(ACCOUNTS, &rows)?;
        zone
    };
    Ok(MiniMaxCreds {
        name: account.name,
        access_token: tokens.access,
        has_refresh_token: !tokens.refresh.is_empty(),
        mavis_host: hosts(zone).mavis.to_string(),
    })
}

pub fn sync_models(state: &AppState, zone: &str) -> Result<Vec<MiniMaxModelInfo>, String> {
    let url = format!(
        "{}/mavis/api/v1/models?region={zone}&buildEnv=prod",
        hosts(zone).mavis
    );
    let items = json_response(request("GET", &url).call())
        .ok()
        .as_ref()
        .and_then(catalog)
        .unwrap_or_else(static_models);
    store::db(&state.data_dir).kv_set(MODELS, &items)?;
    Ok(items)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attribution_get_and_empty_post() {
        let path = "/v1/api/user/info?a=1&b=2";
        let (yy, second, sig) = signature(path, None, 1_700_000_000_123);
        assert_eq!(yy, "f29b9578185e4a16332b785e280b7f82");
        assert_eq!(second, "1700000000");
        assert_eq!(sig, "05064c6d0266350eeac121b673536c14");
        let post = signature(path, Some("{}"), 1_700_000_000_123);
        assert_eq!(post.0, yy);
        assert_eq!(post.2, "b0c74b46e28053fb22e53239b1061505");
    }

    #[test]
    fn query_order_is_part_of_the_signature() {
        assert_eq!(
            query("cn", "", false, 123, 28800),
            concat!(
                "device_platform=mcode&biz_id=3&app_id=3001&version_code=22201&unix=123",
                "&timezone_offset=28800&sys_language=zh&lang=zh&device_id=0",
                "&os_name=win32&browser_name=mcode&user_id=0&client=mcode"
            )
        );
        assert_eq!(query("en", "456", true, 123, -3600), concat!(
            "device_platform=web&biz_id=3&app_id=3001&version_code=22201",
            "&is_desktop=1&desktop_version=2.2.1&unix=123&timezone_offset=-3600",
            "&sys_language=en&lang=en&device_id=0&os_name=win32&browser_name=mcode&user_id=456&client=mcode"
        ));
    }

    #[test]
    fn profile_separates_ids_and_masks_phone() {
        let profile = Profile::parse(&json!({"data":{"userInfo":{
            "userID":"abc","realUserID":9876543210u64,"phone":"18612346203"
        }}}));
        assert_eq!(profile.account_id, "abc");
        assert_eq!(profile.real_user_id, "9876543210");
        assert_eq!(profile.account, "186****6203");
        assert!(Profile::parse(&json!({"realUserID":"abc"}))
            .real_user_id
            .is_empty());
    }

    #[test]
    fn rotation_preserves_refresh_only_when_absent() {
        let old = Tokens::parse(&json!({"access_token":"a","expires_in":1800}), "old").unwrap();
        assert_eq!(old.expires - old.issued, 1800);
        assert_eq!(old.refresh, "old");
        let new = Tokens::parse(&json!({"access_token":"b","refresh_token":"new"}), "old").unwrap();
        assert_eq!(new.refresh, "new");
        assert_eq!(new.expires, 0);
    }

    #[test]
    fn ledger_totals_and_earliest_unspent_grant() {
        let snap = ledger(&json!({"details":[
            {"granted_amount":"20", "remaining_amount":"5.5","expire_at_ms":"1900000000000"},
            {"granted_amount":10, "remaining_amount":0,"expire_at_ms":1700000000000i64},
            {"granted_amount":"8", "remaining_amount":"4","expire_at_ms":1800000000123i64}
        ]}))
        .unwrap();
        assert_eq!(snap.remaining, 9.5);
        assert_eq!(snap.total, 38.0);
        assert_eq!(snap.cycle_end, Some(1800000000));
        assert_eq!(snap.packages[2].used, 14.5);
        assert_eq!(ledger(&json!({"total_count":0})).unwrap().remaining, 0.0);
        assert!(ledger(&json!({"details":[{}]})).is_none());
        let fallback = membership(&json!({"data":{"op_credit_summary":{
            "total_remaining_amount":"16.25"
        }}}))
        .unwrap();
        assert_eq!(fallback.remaining, 16.25);
        assert_eq!(fallback.source, "membership");

        let legacy = membership(&json!({
            "op_credit_summary": null,
            "total_remains_credit": 400
        }))
        .unwrap();
        assert_eq!(legacy.remaining, 400.0);
        assert!(is_free_model("MiniMax-M3"));
        assert!(is_free_model("minimax/minimax-m3.1-flash"));
        assert!(!is_free_model("MiniMax-M4"));
    }

    #[test]
    fn catalog_filters_orders_and_preserves_capabilities() {
        let items = catalog(&json!({"providers":[{"providerId":"other"},{
            "providerId":"minimax","config":{
                "models":{
                    "a":{}, "b":{"name":"B","limit":{"context":128000,"output":64000},
                        "context_window_options":[256000,1000000],"modalities":{"input":["image","text"]},
                        "tool_call":true,"reasoning":false},
                    "c":{"enabled":false},"d":{}
                },
                "whitelist":["a","b","c"], "model_order":["c","b","b","d"]
            }
        }]})).unwrap();
        assert_eq!(
            items.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
            ["b", "a"]
        );
        assert_eq!(items[0].max_input_tokens, Some(1_000_000));
        assert_eq!(items[0].max_output_tokens, Some(64000));
        assert_eq!(items[0].supports_images, Some(true));
        assert_eq!(items[0].supports_tool_call, Some(true));
        assert_eq!(items[0].supports_reasoning, Some(false));
        assert!(catalog(&json!({})).is_none());
    }

    #[test]
    fn minimax_pool_settings_and_env_settings_roundtrip() {
        let dir = std::env::temp_dir().join(format!(
            "aiwork_minimax_cfg_test_{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        store::db(&dir)
            .kv_set(POOL_CONFIG_KEY, &json!({ "enabled": true }))
            .unwrap();
        let row = load_pool_settings(&dir);
        assert!(row.enabled);
        assert_eq!(row.strategy, "");
        assert_eq!(row.account_concurrency_limit, 1);
        assert_eq!(row.reserve_credits, None);

        save_pool_settings(
            &dir,
            &MiniMaxPoolSettingsRow {
                enabled: true,
                strategy: "p2c".into(),
                account_concurrency_limit: 4,
                reserve_credits: Some(25.0),
            },
        )
        .unwrap();
        set_pool_enabled(&dir, false).unwrap();
        let after = load_pool_settings(&dir);
        assert!(!after.enabled);
        assert_eq!(after.strategy, "p2c");
        assert_eq!(after.account_concurrency_limit, 4);
        assert_eq!(after.reserve_credits, Some(25.0));

        let def = load_settings(&dir);
        assert!(def.auto_checkin);
        assert_eq!(def.checkin_hhmm, "09:15");
        let mut bad = def.clone();
        bad.checkin_hhmm = "99:00".into();
        assert!(save_settings(&dir, &bad).is_err());

        let mut good = def;
        good.token_renew_interval_hours = 0;
        good.credits_sync_interval_hours = 100;
        good.catalog_sync_hhmm = "06:00".into();
        good.diag_enabled = true;
        let saved = save_settings(&dir, &good).unwrap();
        assert_eq!(saved.token_renew_interval_hours, 1);
        assert_eq!(saved.credits_sync_interval_hours, 24);
        assert_eq!(load_settings(&dir), saved);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
