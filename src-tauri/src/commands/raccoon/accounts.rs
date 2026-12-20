use std::sync::Mutex;

use serde::Serialize;
use tauri::State;

use crate::commands::api_server::{sync_raccoon_pool_if_running, ApiServerRuntime};
use crate::state::AppState;
use crate::tasks::raccoon_common::{
    self as rc, RaccoonAccountView, RaccoonHealthResult, RaccoonModelInfo, RaccoonSettings,
};

#[tauri::command(async)]
pub fn raccoon_accounts_list(state: State<AppState>) -> Result<Vec<RaccoonAccountView>, String> {
    rc::accounts(&state)
}

#[tauri::command]
pub async fn raccoon_account_import(
    state: State<'_, AppState>,
    runtime: State<'_, Mutex<Option<ApiServerRuntime>>>,
    raw: String,
    name: Option<String>,
    note: Option<String>,
) -> Result<RaccoonAccountView, String> {
    let st = state.inner().clone();
    let res = super::blocking(move || {
        let imported = rc::import_account(&st, &raw, name, note)?;
        // 导入成功后尽力立即拉取一次积分余额（失败不阻断导入），避免界面先显示「—」
        let snap = rc::fetch_credits(&st, &imported);
        if snap.error.is_none() {
            if let Ok(rows) = rc::accounts(&st) {
                if let Some(fresh) = rows.into_iter().find(|a| a.id == imported.id) {
                    return Ok(fresh);
                }
            }
        }
        Ok(imported)
    })
    .await?;
    sync_raccoon_pool_if_running(&state, &runtime);
    Ok(res)
}

#[tauri::command(async)]
pub fn raccoon_account_update(
    state: State<AppState>,
    runtime: State<Mutex<Option<ApiServerRuntime>>>,
    id: String,
    name: Option<String>,
    note: Option<String>,
    enabled: Option<bool>,
) -> Result<RaccoonAccountView, String> {
    let res = rc::update_account(&state, &id, |row| {
        if let Some(name) = name {
            if name.trim().is_empty() {
                return Err("账号名称不能为空".into());
            }
            row.name = name.trim().into();
        }
        if let Some(note) = note {
            row.note = note;
        }
        if let Some(enabled) = enabled {
            row.enabled = enabled;
        }
        Ok(())
    })?;
    sync_raccoon_pool_if_running(&state, &runtime);
    Ok(res)
}

#[tauri::command]
pub async fn raccoon_account_remove(
    state: State<'_, AppState>,
    runtime: State<'_, Mutex<Option<ApiServerRuntime>>>,
    id: String,
) -> Result<(), String> {
    let st = state.inner().clone();
    super::blocking(move || rc::remove_account(&st, &id)).await?;
    sync_raccoon_pool_if_running(&state, &runtime);
    Ok(())
}

#[tauri::command]
pub async fn raccoon_account_heartbeat(
    state: State<'_, AppState>,
    runtime: State<'_, Mutex<Option<ApiServerRuntime>>>,
    id: String,
) -> Result<RaccoonHealthResult, String> {
    let st = state.inner().clone();
    let res = super::blocking(move || rc::heartbeat_account(&st, &id)).await?;
    sync_raccoon_pool_if_running(&state, &runtime);
    Ok(res)
}

#[tauri::command(async)]
pub fn raccoon_models_list(state: State<AppState>) -> Result<Vec<RaccoonModelInfo>, String> {
    rc::models(&state)
}

#[tauri::command]
pub async fn raccoon_models_sync(
    state: State<'_, AppState>,
) -> Result<Vec<RaccoonModelInfo>, String> {
    let st = state.inner().clone();
    super::blocking(move || rc::sync_models(&st)).await
}

#[derive(Serialize)]
pub struct RaccoonPoolConfig {
    pub enabled: bool,
    pub account_count: usize,
    pub enabled_account_count: usize,
    pub model_count: usize,
    pub strategy: String,
    pub account_concurrency_limit: u32,
    pub reserve_credits: Option<f64>,
    pub reserve_credits_global: f64,
}

fn pool_config(state: &AppState, row: &rc::RaccoonPoolSettingsRow) -> Result<RaccoonPoolConfig, String> {
    let rows = rc::accounts(state)?;
    let reserve_credits_global =
        crate::api_server::dispatch::load_policy(&state.data_dir).reserve_credits;
    Ok(RaccoonPoolConfig {
        enabled: row.enabled,
        account_count: rows.len(),
        enabled_account_count: rows.iter().filter(|a| a.enabled && !a.needs_relogin).count(),
        model_count: rc::models(state)?.len(),
        strategy: row.strategy.clone(),
        account_concurrency_limit: row.account_concurrency_limit,
        reserve_credits: row.reserve_credits,
        reserve_credits_global,
    })
}

fn normalize_strategy(raw: &str) -> Result<String, String> {
    let t = raw.trim().to_ascii_lowercase();
    match t.as_str() {
        "" => Ok(String::new()),
        "expire_first" | "credit_first" | "fair_rotation" | "random" | "weighted" | "p2c" => Ok(t),
        "fair" => Ok("fair_rotation".into()),
        _ => Err(format!("不支持的调度策略：{raw}")),
    }
}

#[tauri::command(async)]
pub fn raccoon_pool_config_get(state: State<AppState>) -> Result<RaccoonPoolConfig, String> {
    let row = rc::load_pool_settings(&state.data_dir);
    pool_config(&state, &row)
}

#[tauri::command(async)]
pub fn raccoon_pool_config_set(
    state: State<AppState>,
    runtime: State<Mutex<Option<ApiServerRuntime>>>,
    enabled: bool,
) -> Result<RaccoonPoolConfig, String> {
    rc::set_pool_enabled(&state.data_dir, enabled)?;
    let row = rc::load_pool_settings(&state.data_dir);
    sync_raccoon_pool_if_running(&state, &runtime);
    pool_config(&state, &row)
}

#[tauri::command(async)]
pub fn raccoon_pool_config_update(
    state: State<AppState>,
    runtime: State<Mutex<Option<ApiServerRuntime>>>,
    enabled: Option<bool>,
    strategy: Option<String>,
    account_concurrency_limit: Option<u32>,
    reserve_credits: Option<f64>,
    reset_reserve_credits: Option<bool>,
) -> Result<RaccoonPoolConfig, String> {
    let mut row = rc::load_pool_settings(&state.data_dir);
    if let Some(en) = enabled {
        row.enabled = en;
    }
    if let Some(strat) = strategy {
        row.strategy = normalize_strategy(&strat)?;
    }
    if let Some(limit) = account_concurrency_limit {
        row.account_concurrency_limit = limit.min(32);
    }
    if reset_reserve_credits == Some(true) {
        row.reserve_credits = None;
    } else if let Some(v) = reserve_credits {
        if !v.is_finite() || v < 0.0 {
            return Err("保留积分必须为非负数字".into());
        }
        row.reserve_credits = Some(v);
    }
    rc::save_pool_settings(&state.data_dir, &row)?;
    sync_raccoon_pool_if_running(&state, &runtime);
    pool_config(&state, &row)
}

#[tauri::command(async)]
pub fn raccoon_pool_clear_cooldowns(
    runtime: State<Mutex<Option<ApiServerRuntime>>>,
) -> Result<usize, String> {
    let guard = runtime.lock().unwrap_or_else(|e| e.into_inner());
    match guard.as_ref() {
        Some(rt) => Ok(rt.shared.raccoon_pool.clear_cooldowns()),
        None => Ok(0),
    }
}

#[tauri::command(async)]
pub fn raccoon_settings_get(state: State<AppState>) -> RaccoonSettings {
    rc::load_settings(&state.data_dir)
}

#[tauri::command(async)]
pub fn raccoon_settings_set(
    state: State<AppState>,
    settings: RaccoonSettings,
) -> Result<RaccoonSettings, String> {
    rc::save_settings(&state.data_dir, &settings)
}

#[tauri::command]
pub async fn raccoon_heartbeat_all(
    state: State<'_, AppState>,
    runtime: State<'_, Mutex<Option<ApiServerRuntime>>>,
) -> Result<Vec<RaccoonHealthResult>, String> {
    let st = state.inner().clone();
    let res = super::blocking(move || rc::heartbeat_all_accounts(&st)).await?;
    sync_raccoon_pool_if_running(&state, &runtime);
    Ok(res)
}
