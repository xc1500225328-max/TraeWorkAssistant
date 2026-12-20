use std::sync::Mutex;

use tauri::State;

use crate::commands::api_server::{sync_minimax_pool_if_running, ApiServerRuntime};
use crate::state::AppState;
use crate::tasks::minimax_common::{self as mm, MiniMaxCreditSnapshot};

#[tauri::command]
pub async fn minimax_credits_fetch(
    state: State<'_, AppState>,
    runtime: State<'_, Mutex<Option<ApiServerRuntime>>>,
    id: Option<String>,
) -> Result<Vec<MiniMaxCreditSnapshot>, String> {
    let st = state.inner().clone();
    let out = super::blocking(move || {
        let rows = mm::accounts(&st)?;
        if let Some(id) = id {
            let row = rows
                .iter()
                .find(|a| a.id == id)
                .ok_or("MiniMax 账号不存在")?;
            return Ok(vec![mm::credits(&st, row)]);
        }
        Ok(rows.iter().map(|a| mm::credits(&st, a)).collect())
    })
    .await?;
    sync_minimax_pool_if_running(&state, &runtime);
    Ok(out)
}
