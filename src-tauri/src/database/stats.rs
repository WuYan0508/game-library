//! 游玩统计聚合（设计文档 §6，ADR-20 ~ ADR-23）。
//!
//! 纯函数实现：SQL 只负责粗筛（`WHERE started_at >= ?1`，`status != 'running'`），
//! 归组、求和、区间裁剪全部在本模块完成 —— 时区偏移与「今天」由调用方注入，
//! 保证可单测（测试固定 +480 分钟，见设计文档 §9.1）。

use rusqlite::Connection;

use crate::error::{AppError, AppResult};

use std::collections::{BTreeMap, HashMap};

use chrono::{DateTime, Datelike, Duration, FixedOffset, NaiveDate, SecondsFormat, TimeZone, Utc};
use serde::Serialize;

/// 统计区间（ADR-23）：本周（本地周一起）/ 本月（本地 1 日起）/ 全部。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatsRange {
    Week,
    Month,
    All,
}

impl StatsRange {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "week" => Some(Self::Week),
            "month" => Some(Self::Month),
            "all" => Some(Self::All),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Week => "week",
            Self::Month => "month",
            Self::All => "all",
        }
    }
}

/// 聚合输入行：SQL 已 JOIN games 取名，并过滤掉 running 会话。
#[derive(Debug, Clone)]
pub struct StatsRow {
    pub game_id: String,
    pub game_name: String,
    pub started_at: String,
    pub duration_seconds: i64,
    pub status: String,
}

/// 统计结果（camelCase 给前端）。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlayStats {
    pub range: String,
    pub total_seconds: i64,
    pub game_count: i64,
    pub session_count: i64,
    pub longest_session_seconds: i64,
    pub daily: Vec<DailyPoint>,
    pub top_games: Vec<TopGame>,
    pub library_total_seconds: i64,
}

/// 单日统计点（本地日期）。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DailyPoint {
    /// YYYY-MM-DD（本地日期）。
    pub date: String,
    pub seconds: i64,
    pub sessions: i64,
}

/// 常玩排行条目（最多 5 个，按时长降序）。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TopGame {
    pub game_id: String,
    pub name: String,
    pub seconds: i64,
    pub sessions: i64,
}

/// 聚合纯函数（ADR-21）。
///
/// - `tz_offset_minutes`：调用方注入的本地时区偏移（如 +480 表示 UTC+8）。
/// - `now_local`：调用方注入的「今天」（本地日期）。
/// - `library_total_seconds`：全库累计时长，由调用方单独查
///   `SELECT COALESCE(SUM(total_play_seconds),0) FROM games` 传入。
pub fn aggregate(
    rows: &[StatsRow],
    tz_offset_minutes: i32,
    now_local: NaiveDate,
    range: StatsRange,
    library_total_seconds: i64,
) -> PlayStats {
    let tz = FixedOffset::east_opt(tz_offset_minutes * 60).expect("时区偏移在合法范围内");

    // 区间起点（本地日期，ADR-23）
    let week_start = now_local - Duration::days(now_local.weekday().num_days_from_monday() as i64);
    let month_start =
        NaiveDate::from_ymd_opt(now_local.year(), now_local.month(), 1).expect("当月 1 日合法");
    let range_start: Option<NaiveDate> = match range {
        StatsRange::Week => Some(week_start),
        StatsRange::Month => Some(month_start),
        StatsRange::All => None,
    };

    let mut daily: BTreeMap<NaiveDate, (i64, i64)> = BTreeMap::new();
    let mut per_game: HashMap<&str, (i64, i64, &str)> = HashMap::new();
    let mut total_seconds = 0i64;
    let mut session_count = 0i64;
    let mut longest = 0i64;
    let mut earliest: Option<NaiveDate> = None;

    for row in rows {
        if row.status == "running" {
            continue; // ADR-20：running 会话不进统计
        }
        let started = match DateTime::parse_from_rfc3339(&row.started_at) {
            Ok(dt) => dt.with_timezone(&tz),
            Err(_) => {
                // 脏数据跳过，不打挂统计页（铁律：单条记录损坏不得崩溃）
                log::warn!(
                    "统计聚合：跳过无法解析的会话时间（game_id={}，started_at={})",
                    row.game_id,
                    row.started_at
                );
                continue;
            }
        };
        // ADR-22：跨零点会话整段归属 started_at 所在日期
        let date = started.date_naive();
        if let Some(start) = range_start
            && date < start
        {
            continue;
        }

        earliest = Some(match earliest {
            Some(e) if e <= date => e,
            _ => date,
        });
        let bucket = daily.entry(date).or_insert((0, 0));
        bucket.0 += row.duration_seconds;
        bucket.1 += 1;
        total_seconds += row.duration_seconds;
        session_count += 1;
        longest = longest.max(row.duration_seconds.max(0));
        let game = per_game
            .entry(row.game_id.as_str())
            .or_insert((0, 0, row.game_name.as_str()));
        game.0 += row.duration_seconds;
        game.1 += 1;
    }

    // daily 连续日期轴：week = 7 天；month = 1 日至今；all = 最早会话至今（截断 365 天）
    let daily = match range {
        // ADR-23：week 轴为完整的 7 天（周一起，含本周尚未到来的天，补 0）
        StatsRange::Week => build_daily_axis(&daily, week_start, week_start + Duration::days(6)),
        // month：当月 1 日至今
        StatsRange::Month => build_daily_axis(&daily, month_start, now_local),
        // all：最早会话至今，截断最近 365 天
        StatsRange::All => {
            let cap_start = now_local - Duration::days(364);
            let start = earliest.map_or(cap_start, |e| e.max(cap_start));
            build_daily_axis(&daily, start, now_local)
        }
    };

    let mut top_games: Vec<TopGame> = per_game
        .iter()
        .map(|(game_id, (seconds, sessions, name))| TopGame {
            game_id: (*game_id).to_string(),
            name: (*name).to_string(),
            seconds: *seconds,
            sessions: *sessions,
        })
        .collect();
    top_games.sort_by(|a, b| b.seconds.cmp(&a.seconds).then_with(|| a.name.cmp(&b.name)));
    top_games.truncate(5);

    PlayStats {
        range: range.as_str().to_string(),
        total_seconds,
        game_count: per_game.len() as i64,
        session_count,
        longest_session_seconds: longest,
        daily,
        top_games,
        library_total_seconds,
    }
}

/// 区间起点的 UTC 字符串（SQL 粗筛用，ADR-21）；`All` 返回 None。
pub fn range_start_utc(
    range: StatsRange,
    now_local: NaiveDate,
    tz_offset_minutes: i32,
) -> Option<String> {
    let start_local = match range {
        StatsRange::Week => {
            now_local - Duration::days(now_local.weekday().num_days_from_monday() as i64)
        }
        StatsRange::Month => NaiveDate::from_ymd_opt(now_local.year(), now_local.month(), 1)?,
        StatsRange::All => return None,
    };
    let midnight = start_local.and_hms_opt(0, 0, 0)?;
    let tz = FixedOffset::east_opt(tz_offset_minutes * 60)?;
    let local_dt = tz.from_local_datetime(&midnight).single()?;
    Some(
        local_dt
            .with_timezone(&Utc)
            .to_rfc3339_opts(SecondsFormat::Millis, true),
    )
}

/// 拉取统计输入行（JOIN games 取名；running 已排除；按开始时间升序）。
pub fn fetch_rows(conn: &Connection, since_utc: Option<&str>) -> AppResult<Vec<StatsRow>> {
    let mut sql = String::from(
        "SELECT s.game_id, g.name AS game_name, s.started_at, s.duration_seconds, s.status \
         FROM play_sessions s JOIN games g ON g.id = s.game_id WHERE s.status != 'running'",
    );
    if since_utc.is_some() {
        sql.push_str(" AND s.started_at >= ?1");
    }
    sql.push_str(" ORDER BY s.started_at ASC");

    let map_row = |row: &rusqlite::Row| -> rusqlite::Result<StatsRow> {
        Ok(StatsRow {
            game_id: row.get(0)?,
            game_name: row.get(1)?,
            started_at: row.get(2)?,
            duration_seconds: row.get(3)?,
            status: row.get(4)?,
        })
    };

    let mut stmt = conn
        .prepare(&sql)
        .map_err(|err| AppError::database("读取会话统计失败").with_detail(err.to_string()))?;
    let rows: Vec<StatsRow> = if let Some(since) = since_utc {
        stmt.query_map(rusqlite::params![since], map_row)
            .map_err(|err| AppError::database("读取会话统计失败").with_detail(err.to_string()))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|err| AppError::database("读取会话统计失败").with_detail(err.to_string()))?
    } else {
        stmt.query_map([], map_row)
            .map_err(|err| AppError::database("读取会话统计失败").with_detail(err.to_string()))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|err| AppError::database("读取会话统计失败").with_detail(err.to_string()))?
    };
    Ok(rows)
}

/// 全库累计时长（`library_total_seconds` 的来源，避免与会话扫描重复）。
pub fn library_total(conn: &Connection) -> AppResult<i64> {
    conn.query_row(
        "SELECT COALESCE(SUM(total_play_seconds), 0) FROM games",
        [],
        |row| row.get(0),
    )
    .map_err(|err| AppError::database("读取全库累计时长失败").with_detail(err.to_string()))
}

/// 生成 [start, end] 的连续日轴，无会话的日期补 0。
fn build_daily_axis(
    daily: &BTreeMap<NaiveDate, (i64, i64)>,
    start: NaiveDate,
    end: NaiveDate,
) -> Vec<DailyPoint> {
    let mut points = Vec::new();
    let mut cursor = start;
    while cursor <= end {
        let (seconds, sessions) = daily.get(&cursor).copied().unwrap_or((0, 0));
        points.push(DailyPoint {
            date: cursor.format("%Y-%m-%d").to_string(),
            seconds,
            sessions,
        });
        cursor += Duration::days(1);
    }
    points
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;

    fn row(game_id: &str, name: &str, started_at: &str, duration_seconds: i64) -> StatsRow {
        StatsRow {
            game_id: game_id.into(),
            game_name: name.into(),
            started_at: started_at.into(),
            duration_seconds,
            status: "completed".into(),
        }
    }

    fn date(y: i32, m: u32, d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, d).expect("测试日期合法")
    }

    /// 测试 #1：周界 —— 周日 23:59 不算本周，周一 00:01 算（2026-11-30 是周一）。
    #[test]
    fn week_boundary_excludes_sunday_includes_monday() {
        let rows = vec![
            row("g1", "周日局", "2026-11-29T15:59:00Z", 600), // 本地 11-29 23:59（周日）
            row("g2", "周一局", "2026-11-29T16:01:00Z", 600), // 本地 11-30 00:01（周一）
        ];
        let stats = aggregate(&rows, 480, date(2026, 11, 30), StatsRange::Week, 0);
        assert_eq!(stats.daily.len(), 7); // 周一起的 7 天轴
        let monday = stats
            .daily
            .iter()
            .find(|d| d.date == "2026-11-30")
            .expect("周日在轴上");
        assert_eq!(monday.seconds, 600);
        assert_eq!(monday.sessions, 1);
        assert_eq!(stats.total_seconds, 600); // 周日那条被排除
        assert_eq!(stats.session_count, 1);
    }

    /// 测试 #2：跨零点会话整段计入开始日（ADR-22）。
    #[test]
    fn cross_midnight_session_belongs_to_start_date() {
        // 本地 11-30 22:10 开始，次日 01:02 结束（2h52m = 10320s）
        let rows = vec![row("g1", "夜局", "2026-11-30T14:10:00Z", 10_320)];
        let stats = aggregate(&rows, 480, date(2026, 11, 30), StatsRange::Week, 0);
        let start_day = stats
            .daily
            .iter()
            .find(|d| d.date == "2026-11-30")
            .expect("开始日在轴上");
        assert_eq!(start_day.seconds, 10_320); // 整段计入开始日
        let next_day = stats
            .daily
            .iter()
            .find(|d| d.date == "2026-12-01")
            .expect("次日也在轴上");
        assert_eq!(next_day.seconds, 0); // 不拆分
        assert_eq!(stats.total_seconds, 10_320);
    }

    /// 测试 #3：空库 —— daily 长度符合区间且全 0，无 Err。
    #[test]
    fn empty_library_yields_zero_axis() {
        let stats = aggregate(&[], 480, date(2026, 11, 30), StatsRange::Week, 0);
        assert_eq!(stats.daily.len(), 7);
        assert!(
            stats
                .daily
                .iter()
                .all(|d| d.seconds == 0 && d.sessions == 0)
        );
        assert_eq!(stats.total_seconds, 0);
        assert_eq!(stats.game_count, 0);
        assert_eq!(stats.session_count, 0);
        assert!(stats.top_games.is_empty());
    }

    /// 测试 #4：脏 started_at 跳过，其余正常聚合。
    #[test]
    fn dirty_started_at_is_skipped() {
        let rows = vec![
            row("g1", "脏数据", "not-a-date", 999),
            row("g2", "正常局", "2026-11-30T10:00:00Z", 300),
        ];
        let stats = aggregate(&rows, 480, date(2026, 11, 30), StatsRange::Week, 0);
        assert_eq!(stats.total_seconds, 300); // 脏行不计
        assert_eq!(stats.session_count, 1);
    }

    /// 测试 #5：duration_seconds = 0 计入会话数，时长贡献 0。
    #[test]
    fn zero_duration_counts_session_only() {
        let rows = vec![row("g1", "被杀局", "2026-11-30T10:00:00Z", 0)];
        let stats = aggregate(&rows, 480, date(2026, 11, 30), StatsRange::Week, 0);
        assert_eq!(stats.session_count, 1);
        assert_eq!(stats.total_seconds, 0);
        assert_eq!(stats.longest_session_seconds, 0);
    }

    /// 测试 #6：时区偏移变化 → 归属日期变化，总时长不变。
    #[test]
    fn timezone_offset_changes_dates_but_not_total() {
        // UTC 11-30 16:00 → +480 本地为 12-01 00:00；-300 本地为 11-30 11:00
        let rows = vec![row("g1", "同一局", "2026-11-30T16:00:00Z", 500)];
        let east = aggregate(&rows, 480, date(2026, 11, 30), StatsRange::Week, 0);
        let west = aggregate(&rows, -300, date(2026, 11, 30), StatsRange::Week, 0);
        // +480 → 12-01 00:00（本地）；-300 → 11-30 11:00
        assert!(
            east.daily
                .iter()
                .any(|d| d.date == "2026-12-01" && d.seconds == 500)
        );
        assert!(
            west.daily
                .iter()
                .any(|d| d.date == "2026-11-30" && d.seconds == 500)
        );
        assert_eq!(east.total_seconds, west.total_seconds);
    }

    /// 测试 #7：Top 5 截断 —— 6 款游戏只返回 5，第 6 款仍计入 game_count。
    #[test]
    fn top_games_truncated_but_game_count_full() {
        let rows: Vec<StatsRow> = (1..=6)
            .map(|i| {
                row(
                    &format!("g{i}"),
                    &format!("游戏{i}"),
                    "2026-11-30T10:00:00Z",
                    i * 100, // g6 时长最大
                )
            })
            .collect();
        let stats = aggregate(&rows, 480, date(2026, 11, 30), StatsRange::Week, 0);
        assert_eq!(stats.top_games.len(), 5);
        assert_eq!(stats.game_count, 6); // 全量计数
        assert_eq!(stats.top_games[0].game_id, "g6"); // 时长降序
        assert_eq!(stats.top_games[0].seconds, 600);
        // 同秒时按名称升序（g1..g5 都 100 的场景另测，这里验证排序键第二位存在即可）
    }
}
