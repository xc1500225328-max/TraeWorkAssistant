use std::sync::Mutex;

use serde::Serialize;
use serde_json::json;
use tauri::State;

use crate::commands::api_server::{sync_minimax_pool_if_running, ApiServerRuntime};
use crate::state::AppState;
use crate::tasks::minimax_common::{self as mm, MiniMaxAccountView, MiniMaxModelInfo};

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
        mm::import_account(&st, zone, &body, &name, note)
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
}

fn pool_config(state: &AppState, enabled: bool) -> Result<MiniMaxPoolConfig, String> {
    let rows = mm::accounts(state)?;
    Ok(MiniMaxPoolConfig {
        enabled,
        account_count: rows.len(),
        enabled_account_count: rows.iter().filter(|a| a.enabled).count(),
        model_count: mm::models(state)?.len(),
    })
}

#[tauri::command(async)]
pub fn minimax_pool_config_get(state: State<AppState>) -> Result<MiniMaxPoolConfig, String> {
    let enabled = mm::pool_enabled(&state.data_dir);
    pool_config(&state, enabled)
}

#[tauri::command(async)]
pub fn minimax_pool_config_set(
    state: State<AppState>,
    runtime: State<Mutex<Option<ApiServerRuntime>>>,
    enabled: bool,
) -> Result<MiniMaxPoolConfig, String> {
    let config = pool_config(&state, enabled)?;
    mm::set_pool_enabled(&state.data_dir, enabled)?;
    sync_minimax_pool_if_running(&state, &runtime);
    Ok(config)
}
