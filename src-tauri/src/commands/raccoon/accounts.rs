use std::sync::Mutex;

use serde::Serialize;
use tauri::State;

use crate::commands::api_server::{sync_raccoon_pool_if_running, ApiServerRuntime};
use crate::state::AppState;
use crate::tasks::raccoon_common::{
    self as rc, RaccoonAccountView, RaccoonHealthResult, RaccoonModelInfo,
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
    let res = super::blocking(move || rc::import_account(&st, &raw, name, note)).await?;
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
}

fn pool_config(state: &AppState, enabled: bool) -> Result<RaccoonPoolConfig, String> {
    let rows = rc::accounts(state)?;
    Ok(RaccoonPoolConfig {
        enabled,
        account_count: rows.len(),
        enabled_account_count: rows.iter().filter(|a| a.enabled && !a.needs_relogin).count(),
        model_count: rc::models(state)?.len(),
    })
}

#[tauri::command(async)]
pub fn raccoon_pool_config_get(state: State<AppState>) -> Result<RaccoonPoolConfig, String> {
    let enabled = rc::pool_enabled(&state.data_dir);
    pool_config(&state, enabled)
}

#[tauri::command(async)]
pub fn raccoon_pool_config_set(
    state: State<AppState>,
    runtime: State<Mutex<Option<ApiServerRuntime>>>,
    enabled: bool,
) -> Result<RaccoonPoolConfig, String> {
    let config = pool_config(&state, enabled)?;
    rc::set_pool_enabled(&state.data_dir, enabled)?;
    sync_raccoon_pool_if_running(&state, &runtime);
    Ok(config)
}
