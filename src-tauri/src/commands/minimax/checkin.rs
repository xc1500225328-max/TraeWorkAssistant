use std::collections::HashSet;
use std::sync::Mutex;

use tauri::{AppHandle, State};

use crate::commands::api_server::{sync_minimax_pool_if_running, ApiServerRuntime};
use crate::state::AppState;
use crate::tasks::minimax_checkin::{self, MiniMaxCheckinRecord, MiniMaxCheckinSummary};
use crate::tasks::minimax_common as mm;

#[tauri::command]
pub async fn minimax_checkin_start(
    app: AppHandle,
    state: State<'_, AppState>,
    runtime: State<'_, Mutex<Option<ApiServerRuntime>>>,
    user_ids: Option<Vec<String>>,
    skip_checked_in: Option<bool>,
) -> Result<MiniMaxCheckinSummary, String> {
    let st = state.inner().clone();
    let summary = super::blocking(move || {
        let summary = minimax_checkin::run(&st, user_ids, skip_checked_in.unwrap_or(true), |line| {
            crate::events::emit_logged(
                &app,
                "minimax-checkin-progress",
                line.into(),
                Some(&st.data_dir),
            );
        })?;
        // 签到后尽力刷新本轮新签或尚未查询过积分的账号余额（失败不阻断签到结果）
        let claimed_ids: HashSet<&str> = summary
            .records
            .iter()
            .filter(|r| r.status == "claimed")
            .map(|r| r.account_id.as_str())
            .collect();
        if let Ok(rows) = mm::accounts(&st) {
            for row in rows {
                if claimed_ids.contains(row.id.as_str()) || row.credits_updated_at.is_none() {
                    let _ = mm::credits(&st, &row);
                }
            }
        }
        Ok(summary)
    })
    .await?;
    sync_minimax_pool_if_running(&state, &runtime);
    Ok(summary)
}

#[tauri::command(async)]
pub fn minimax_checkin_results(
    state: State<AppState>,
    days: Option<u32>,
) -> Result<Vec<MiniMaxCheckinRecord>, String> {
    minimax_checkin::results(&state, days.unwrap_or(30))
}
