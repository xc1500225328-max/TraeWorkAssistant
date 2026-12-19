//! MiniMax 签到以东八区自然日为准。跳过和发放是两种独立的记录。

use std::sync::Mutex;

use chrono::{DateTime, Duration, FixedOffset, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::minimax_common::{self as mm, MiniMaxAccountView};
use crate::{state::AppState, store};

const RESULTS: &str = "minimax_checkin_results";
const RETENTION: u32 = 90;
static ROUND: Mutex<()> = Mutex::new(());

#[derive(Serialize, Deserialize, Clone)]
pub struct MiniMaxCheckinRecord {
    pub id: String,
    pub account_id: String,
    pub name: String,
    pub region: String,
    pub status: String,
    pub credit: Option<f64>,
    pub message: String,
    pub time: String,
}

#[derive(Serialize, Default)]
pub struct MiniMaxCheckinSummary {
    pub total: usize,
    pub claimed: usize,
    pub already: usize,
    pub failed: usize,
    pub skipped: usize,
    pub total_points: f64,
    pub records: Vec<MiniMaxCheckinRecord>,
}

fn cst() -> DateTime<FixedOffset> {
    Utc::now().with_timezone(&FixedOffset::east_opt(8 * 3600).unwrap())
}

fn cutoff(days: u32) -> String {
    let age = days.clamp(1, RETENTION) - 1;
    (cst().date_naive() - Duration::days(age.into())).to_string()
}

pub fn results(state: &AppState, days: u32) -> Result<Vec<MiniMaxCheckinRecord>, String> {
    let _pool = state.minimax_pool_lock();
    let mut rows: Vec<MiniMaxCheckinRecord> = mm::read_kv(state, RESULTS)?;
    // 即使不再发起签到，打开历史也会清理过期记录。查询天数只影响返回值。
    if prune(&mut rows) {
        store::db(&state.data_dir).kv_set(RESULTS, &rows)?;
    }
    let since = cutoff(days);
    rows.retain(|r| r.time >= since);
    Ok(rows)
}

fn prune(rows: &mut Vec<MiniMaxCheckinRecord>) -> bool {
    let oldest = cutoff(RETENTION);
    let count = rows.len();
    rows.retain(|r| r.time >= oldest);
    rows.len() != count
}

fn parse_claim(body: &Value) -> Result<(&'static str, Option<f64>, String), String> {
    let data = &body["data"];
    let points = data["points"].as_f64();
    match data["claim_result"].as_u64() {
        Some(1) => Ok(("claimed", points, "签到成功".into())),
        Some(2) => Ok(("already", points, "今日已签".into())),
        _ => Err("MiniMax 未返回有效签到回执".into()),
    }
}

fn checked_today(history: &[MiniMaxCheckinRecord], row: &MiniMaxAccountView, date: &str) -> bool {
    history.iter().any(|r| {
        r.account_id == row.id
            && r.region == row.region
            && r.time.starts_with(date)
            && matches!(r.status.as_str(), "claimed" | "already")
    })
}

// 同一条 SQL 提交历史与账号摘要，避免异常退出后两者分离。持池锁重读最新账号，
// 保留签到请求期间的改名、积分同步和续期结果，也不复活已移除的账号。
fn persist(state: &AppState, history: &[MiniMaxCheckinRecord]) -> Result<(), String> {
    let _pool = state.minimax_pool_lock();
    let record = &history[0];
    let mut rows = mm::accounts(state)?;
    let db = store::db(&state.data_dir);
    let target = rows
        .iter_mut()
        .find(|a| a.id == record.account_id && a.region == record.region);
    let Some(row) = target.filter(|_| record.status != "skipped") else {
        return db.kv_set(RESULTS, &history);
    };
    row.last_checkin_at = Some(record.time.clone());
    row.last_checkin_status = Some(record.status.clone());
    row.last_checkin_credit = record.credit;
    let accounts = serde_json::to_string(&rows).map_err(|e| e.to_string())?;
    let records = serde_json::to_string(history).map_err(|e| e.to_string())?;
    db.with_conn(|conn| {
        conn.execute(
            "INSERT INTO kv(key, content, updated_at) VALUES
             (?1, ?2, datetime('now','localtime')), (?3, ?4, datetime('now','localtime'))
             ON CONFLICT(key) DO UPDATE SET content=excluded.content, updated_at=excluded.updated_at",
            rusqlite::params![mm::ACCOUNTS, accounts, RESULTS, records],
        )?;
        Ok(())
    })
}

pub fn run(
    state: &AppState,
    user_ids: Option<Vec<String>>,
    skip_checked_in: bool,
    mut progress: impl FnMut(String),
) -> Result<MiniMaxCheckinSummary, String> {
    let _round = match ROUND.try_lock() {
        Ok(g) => g,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(_) => return Err("MiniMax 签到正在执行".into()),
    };
    let mut rows = mm::accounts(state)?;
    if let Some(ids) = user_ids {
        rows.retain(|a| ids.contains(&a.id));
    }
    let mut history = results(state, RETENTION)?;
    let mut summary = MiniMaxCheckinSummary {
        total: rows.len(),
        ..Default::default()
    };
    progress(format!("开始签到，共 {} 个账号", summary.total));
    for (index, row) in rows.iter().enumerate() {
        let today = cst().date_naive().to_string();
        let (status, credit, message) = if !row.enabled {
            ("skipped", None, "账号已停用".to_owned())
        } else if skip_checked_in && checked_today(&history, row, &today) {
            ("skipped", None, "跳过今日已签账号".to_owned())
        } else {
            mm::claim(state, row)
                .and_then(|v| parse_claim(&v))
                .unwrap_or_else(|e| ("failed", None, e))
        };
        match status {
            "claimed" => {
                summary.claimed += 1;
                summary.total_points += credit.unwrap_or_default();
            }
            "already" => summary.already += 1,
            "skipped" => summary.skipped += 1,
            _ => summary.failed += 1,
        }
        let record = MiniMaxCheckinRecord {
            id: uuid::Uuid::new_v4().to_string(),
            account_id: row.id.clone(),
            name: row.name.clone(),
            region: row.region.clone(),
            status: status.into(),
            credit,
            message,
            time: cst().format("%Y-%m-%d %H:%M:%S").to_string(),
        };
        // 批量签到可能跨过东八区午夜。
        prune(&mut history);
        history.insert(0, record.clone());
        persist(state, &history)?;
        let reward = credit.map(|n| format!("（{n} 积分）")).unwrap_or_default();
        progress(format!(
            "[{}/{}] {} · {}{}",
            index + 1,
            summary.total,
            row.name,
            record.message,
            reward
        ));
        summary.records.push(record);
    }
    progress(format!("签到结束，新增 {} 积分", summary.total_points));
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_explicit_receipts_succeed() {
        for (code, expected) in [(1, "claimed"), (2, "already")] {
            let value = json!({"data":{"claim_result":code,"points":400.5}});
            let (status, points, _) = parse_claim(&value).unwrap();
            assert_eq!(status, expected);
            assert_eq!(points, Some(400.5));
        }
        for code in [json!(null), json!(true), json!("1"), json!(3)] {
            assert!(parse_claim(&json!({"data":{"claim_result":code}})).is_err());
        }
        assert!(parse_claim(&json!({"data":{"points":400}})).is_err());
    }

    #[test]
    fn skip_never_seals_a_day_or_erases_a_success() {
        let row = MiniMaxAccountView {
            id: "local".into(),
            region: "cn".into(),
            ..Default::default()
        };
        let mut rec = MiniMaxCheckinRecord {
            id: "r".into(),
            account_id: row.id.clone(),
            name: String::new(),
            region: "cn".into(),
            status: "skipped".into(),
            credit: None,
            message: String::new(),
            time: "2026-12-19 00:00:01".into(),
        };
        assert!(!checked_today(&[rec.clone()], &row, "2026-12-19"));
        let skip = rec.clone();
        rec.status = "already".into();
        assert!(checked_today(&[skip, rec.clone()], &row, "2026-12-19"));
        assert!(!checked_today(&[rec], &row, "2026-12-20"));
    }
}
