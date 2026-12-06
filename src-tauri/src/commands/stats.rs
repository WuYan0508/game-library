//! 统计页主查询（S3）。

use serde::Serialize;
use tauri::State;

use crate::database::stats;
use crate::database::Db;
use crate::error::{AppError, AppResult};

/// 统计页主查询结果。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlayStatsDto {
    pub range: String,
    pub total_seconds: i64,
    pub game_count: i64,
    pub session_count: i64,
    pub longest_session_seconds: i64,
    pub daily: Vec<stats::DailyPoint>,
    pub top_games: Vec<stats::TopGame>,
    pub library_total_seconds: i64,
}

/// 统计页主查询（`range`: "week" | "month" | "all"）。
#[tauri::command]
pub fn get_play_stats(db: State<'_, Db>, range: String) -> AppResult<PlayStatsDto> {
    let range = stats::StatsRange::parse(&range)
        .ok_or_else(|| AppError::invalid_argument("不支持的统计区间"))?;
    let now = chrono::Local::now();
    let tz_offset_minutes = now.offset().local_minus_utc() / 60;
    let now_local = now.date_naive();

    db.with_conn(|conn| {
        let since = stats::range_start_utc(range, now_local, tz_offset_minutes);
        let rows = stats::fetch_rows(conn, since.as_deref())?;
        let library_total = stats::library_total(conn)?;
        let mut value = stats::aggregate(&rows, tz_offset_minutes, now_local, range, library_total);
        // library_total_seconds 已由 aggregate 透传；这里保证 DTO 字段一一对应
        Ok(PlayStatsDto {
            range: value.range,
            total_seconds: value.total_seconds,
            game_count: value.game_count,
            session_count: value.session_count,
            longest_session_seconds: value.longest_session_seconds,
            daily: std::mem::take(&mut value.daily),
            top_games: std::mem::take(&mut value.top_games),
            library_total_seconds: value.library_total_seconds,
        })
    })
}
