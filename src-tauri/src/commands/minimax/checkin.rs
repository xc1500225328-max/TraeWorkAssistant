use tauri::{AppHandle, State};

use crate::state::AppState;
use crate::tasks::minimax_checkin::{self, MiniMaxCheckinRecord, MiniMaxCheckinSummary};

#[tauri::command]
pub async fn minimax_checkin_start(
    app: AppHandle,
    state: State<'_, AppState>,
    user_ids: Option<Vec<String>>,
    skip_checked_in: Option<bool>,
) -> Result<MiniMaxCheckinSummary, String> {
    let st = state.inner().clone();
    super::blocking(move || {
        minimax_checkin::run(&st, user_ids, skip_checked_in.unwrap_or(true), |line| {
            crate::events::emit_logged(
                &app,
                "minimax-checkin-progress",
                line.into(),
                Some(&st.data_dir),
            );
        })
    })
    .await
}

#[tauri::command(async)]
pub fn minimax_checkin_results(
    state: State<AppState>,
    days: Option<u32>,
) -> Result<Vec<MiniMaxCheckinRecord>, String> {
    minimax_checkin::results(&state, days.unwrap_or(30))
}
