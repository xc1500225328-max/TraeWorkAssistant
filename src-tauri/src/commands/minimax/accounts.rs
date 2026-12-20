use std::sync::Mutex;

use serde::Serialize;
use serde_json::json;
use tauri::State;

use crate::commands::api_server::{sync_minimax_pool_if_running, ApiServerRuntime};
use crate::state::AppState;
use crate::tasks::minimax_common::{
    self as mm, MiniMaxAccountView, MiniMaxModelInfo, MiniMaxRefreshBatchResult, MiniMaxSettings,
};

#[tauri::command(async)]
pub fn minimax_accounts_list(state: State<AppState>) -> Result<Vec<MiniMaxAccountView>, String> {
    mm::accounts(&state)
}

#[tauri::command]
pub async fn minimax_account_add_manual(
    state: State<'_, AppState>,
    runtime: State<'_, Mutex<Option<ApiServerRuntime>>>,
    name: String,
    access_token: String,
    region: Option<String>,
    refresh_token: Option<String>,
    note: Option<String>,
) -> Result<MiniMaxAccountView, String> {
    let zone = mm::region(region.as_deref())?;
    let st = state.inner().clone();
    let res = super::blocking(move || {
        let body = json!({"access_token":access_token, "refresh_token":refresh_token});
        let imported = mm::import_account(&st, zone, &body, &name, note)?;
        // 添加成功后尽力立即查一次积分余额（失败不阻断导入）
        let snap = mm::credits(&st, &imported);
        if snap.error.is_none() {
            if let Ok(rows) = mm::accounts(&st) {
                if let Some(fresh) = rows.into_iter().find(|a| a.id == imported.id) {
                    return Ok(fresh);
                }
            }
        }
        Ok(imported)
    })
    .await?;
    sync_minimax_pool_if_running(&state, &runtime);
    Ok(res)
}

#[tauri::command(async)]
pub fn minimax_account_update(
    state: State<AppState>,
    runtime: State<Mutex<Option<ApiServerRuntime>>>,
    id: String,
    name: Option<String>,
    note: Option<String>,
    enabled: Option<bool>,
    region: Option<String>,
) -> Result<MiniMaxAccountView, String> {
    let res = mm::update_account(&state, &id, |row| {
        if let Some(zone) = region {
            let zone = mm::region(Some(&zone))?;
            if row.region != zone {
                // 切区后必须重新确认身份，不能沿用旧区域的数字 ID 发放积分。
                row.region = zone.into();
                row.account.clear();
                row.account_id.clear();
                row.real_user_id.clear();
                row.credits_remaining = None;
                row.credits_total = None;
                row.credits_updated_at = None;
                row.last_checkin_at = None;
                row.last_checkin_status = None;
                row.last_checkin_credit = None;
            }
        }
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
    sync_minimax_pool_if_running(&state, &runtime);
    Ok(res)
}

#[tauri::command]
pub async fn minimax_account_remove(
    state: State<'_, AppState>,
    runtime: State<'_, Mutex<Option<ApiServerRuntime>>>,
    id: String,
) -> Result<(), String> {
    let st = state.inner().clone();
    super::blocking(move || mm::remove_account(&st, &id)).await?;
    sync_minimax_pool_if_running(&state, &runtime);
    Ok(())
}

#[tauri::command]
pub async fn minimax_account_refresh_token(
    state: State<'_, AppState>,
    id: String,
) -> Result<MiniMaxAccountView, String> {
    let st = state.inner().clone();
    super::blocking(move || mm::refresh_token(&st, &id)).await
}

#[tauri::command(async)]
pub fn minimax_models_list(state: State<AppState>) -> Result<Vec<MiniMaxModelInfo>, String> {
    mm::models(&state)
}

#[tauri::command]
pub async fn minimax_models_sync(
    state: State<'_, AppState>,
    region: Option<String>,
) -> Result<Vec<MiniMaxModelInfo>, String> {
    let zone = mm::region(region.as_deref())?;
    let st = state.inner().clone();
    super::blocking(move || mm::sync_models(&st, zone)).await
}

#[derive(Serialize)]
pub struct MiniMaxPoolConfig {
    pub enabled: bool,
    pub account_count: usize,
    pub enabled_account_count: usize,
    pub model_count: usize,
    pub strategy: String,
    pub account_concurrency_limit: u32,
    pub reserve_credits: Option<f64>,
    pub reserve_credits_global: f64,
}

fn pool_config(state: &AppState, row: &mm::MiniMaxPoolSettingsRow) -> Result<MiniMaxPoolConfig, String> {
    let rows = mm::accounts(state)?;
    let reserve_credits_global =
        crate::api_server::dispatch::load_policy(&state.data_dir).reserve_credits;
    Ok(MiniMaxPoolConfig {
        enabled: row.enabled,
        account_count: rows.len(),
        enabled_account_count: rows.iter().filter(|a| a.enabled).count(),
        model_count: mm::models(state)?.len(),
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
pub fn minimax_pool_config_get(state: State<AppState>) -> Result<MiniMaxPoolConfig, String> {
    let row = mm::load_pool_settings(&state.data_dir);
    pool_config(&state, &row)
}

#[tauri::command(async)]
pub fn minimax_pool_config_set(
    state: State<AppState>,
    runtime: State<Mutex<Option<ApiServerRuntime>>>,
    enabled: bool,
) -> Result<MiniMaxPoolConfig, String> {
    mm::set_pool_enabled(&state.data_dir, enabled)?;
    let row = mm::load_pool_settings(&state.data_dir);
    sync_minimax_pool_if_running(&state, &runtime);
    pool_config(&state, &row)
}

#[tauri::command(async)]
pub fn minimax_pool_config_update(
    state: State<AppState>,
    runtime: State<Mutex<Option<ApiServerRuntime>>>,
    enabled: Option<bool>,
    strategy: Option<String>,
    account_concurrency_limit: Option<u32>,
    reserve_credits: Option<f64>,
    reset_reserve_credits: Option<bool>,
) -> Result<MiniMaxPoolConfig, String> {
    let mut row = mm::load_pool_settings(&state.data_dir);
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
    mm::save_pool_settings(&state.data_dir, &row)?;
    sync_minimax_pool_if_running(&state, &runtime);
    pool_config(&state, &row)
}

#[tauri::command(async)]
pub fn minimax_pool_clear_cooldowns(
    runtime: State<Mutex<Option<ApiServerRuntime>>>,
) -> Result<usize, String> {
    let guard = runtime.lock().unwrap_or_else(|e| e.into_inner());
    match guard.as_ref() {
        Some(rt) => Ok(rt.shared.minimax_pool.clear_cooldowns()),
        None => Ok(0),
    }
}

#[tauri::command(async)]
pub fn minimax_settings_get(state: State<AppState>) -> MiniMaxSettings {
    mm::load_settings(&state.data_dir)
}

#[tauri::command(async)]
pub fn minimax_settings_set(
    state: State<AppState>,
    settings: MiniMaxSettings,
) -> Result<MiniMaxSettings, String> {
    mm::save_settings(&state.data_dir, &settings)
}

#[tauri::command]
pub async fn minimax_refresh_tokens_all(
    state: State<'_, AppState>,
    runtime: State<'_, Mutex<Option<ApiServerRuntime>>>,
) -> Result<MiniMaxRefreshBatchResult, String> {
    let st = state.inner().clone();
    let res = super::blocking(move || mm::refresh_tokens_all(&st)).await?;
    sync_minimax_pool_if_running(&state, &runtime);
    Ok(res)
}
