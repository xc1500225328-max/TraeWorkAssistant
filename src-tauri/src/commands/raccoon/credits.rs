use std::sync::Mutex;

use tauri::State;

use crate::commands::api_server::{sync_raccoon_pool_if_running, ApiServerRuntime};
use crate::state::AppState;
use crate::tasks::raccoon_common::{self as rc, RaccoonCreditSnapshot, RaccoonDailyStatus};

#[tauri::command]
pub async fn raccoon_credits_fetch(
    state: State<'_, AppState>,
    runtime: State<'_, Mutex<Option<ApiServerRuntime>>>,
    id: Option<String>,
) -> Result<Vec<RaccoonCreditSnapshot>, String> {
    let st = state.inner().clone();
    let out = super::blocking(move || {
        let rows = rc::accounts(&st)?;
        if let Some(id) = id {
            let row = rows
                .iter()
                .find(|a| a.id == id)
                .ok_or("小浣熊账号不存在")?;
            return Ok(vec![rc::fetch_credits(&st, row)]);
        }
        Ok(rows.iter().map(|a| rc::fetch_credits(&st, a)).collect())
    })
    .await?;
    sync_raccoon_pool_if_running(&state, &runtime);
    Ok(out)
}

#[tauri::command]
pub async fn raccoon_daily_status(
    state: State<'_, AppState>,
    id: Option<String>,
) -> Result<Vec<RaccoonDailyStatus>, String> {
    let st = state.inner().clone();
    super::blocking(move || {
        let rows = rc::accounts(&st)?;
        if let Some(id) = id {
            let row = rows
                .iter()
                .find(|a| a.id == id)
                .ok_or("小浣熊账号不存在")?;
            return Ok(vec![rc::check_daily_status(&st, row)]);
        }
        Ok(rows.iter().map(|a| rc::check_daily_status(&st, a)).collect())
    })
    .await
}
