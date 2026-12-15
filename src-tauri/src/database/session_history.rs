//! 会话历史的读取与修正（session-history 设计文档 ADR-26 ~ ADR-34）。
//!
//! - `list_sessions`：游标分页（`(started_at, id)`，`|` 连接），全库时间线与
//!   单游戏明细共用一条命令（ADR-26）；`running` 会话一律排除（ADR-27）；
//!   `day_totals` 为本页涉及日期的**全量**当日小计，可能包含本页之外的记录，
//!   因此它不等于 `items` 的求和（ADR-29，勿“优化”掉）。
//! - `add_manual`：手动补记（ADR-30），`origin = 'manual'`、`status = 'completed'`，
//!   `tracked_seconds` 与 `duration_seconds` 一致（避免下游读到 0），
//!   `ended_at = started_at + duration`，进程字段仅占位（对 manual 无意义）。
//! - `delete_session`：同事务减法回写累计值（ADR-31 只剩减法路径），
//!   并重算 `last_played_at = MAX(ended_at)`（无剩余则置 NULL）。
//! - 不提供改时长（ADR-34）：修正 = 删除 + 补记。
//!
//! 全部函数在 `Db::with_tx` 传入的事务内执行（`&Connection` 即事务）。

use chrono::{
    DateTime, Duration as ChronoDuration, FixedOffset, NaiveDate, SecondsFormat, TimeZone, Utc,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;

use crate::error::{AppError, AppResult};

use super::games::now_utc;
use super::models::PlaySession;
use super::sessions::{self, STATUS_RUNNING};
use super::stats::StatsRange;

/// 手动补记的时长下限（1 分钟）。
const MANUAL_DURATION_MIN: i64 = 60;
/// 手动补记的时长上限（24 小时）。
const MANUAL_DURATION_MAX: i64 = 86_400;
/// 分页上限。
const LIST_LIMIT_MAX: i64 = 100;
/// 分页默认值。
const LIST_LIMIT_DEFAULT: i64 = 20;
/// 会话历史行（跨游戏时间线与单游戏明细共用，ADR-32）。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionListItem {
    pub id: String,
    pub game_id: String,
    /// 跨游戏时间线要显示是哪款游戏（JOIN games 一次取回）。
    pub game_name: String,
    pub icon_path: Option<String>,
    pub cover_path: Option<String>,
    pub started_at: String,
    pub ended_at: Option<String>,
    /// YYYY-MM-DD 本地日期，前端直接用作分组键。
    pub local_date: String,
    pub duration_seconds: i64,
    /// ended_at - started_at，仅展示；缺失时按 started_at + duration 兜底。
    pub wall_clock_seconds: i64,
    pub status: String,
    pub origin: String,
}

/// 本页涉及日期的全量当日小计（ADR-29）。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DayTotal {
    /// YYYY-MM-DD 本地日期。
    pub date: String,
    pub seconds: i64,
    pub sessions: i64,
}

/// 分页结果（ADR-28）。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionPage {
    pub items: Vec<SessionListItem>,
    /// 下一页游标；None 表示没有更多。
    pub next_before: Option<String>,
    pub day_totals: Vec<DayTotal>,
}

/// 删除会话的结果。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteSessionResult {
    /// 被删除的那条记录（前端展示「累计减少 X」）。
    pub removed: SessionListItem,
    /// 删除后该游戏的累计时长。
    pub total_play_seconds: i64,
    /// 是否因删除最后一次会话而回退了最近游玩时间。
    pub last_played_rewound: bool,
}

fn db_tx_error(err: rusqlite::Error) -> AppError {
    AppError::database("保存会话记录失败").with_detail(err.to_string())
}

/// RFC3339 UTC 字符串 → 本地日期字符串（tz 由调用方注入，ADR-21）。
fn local_date_of(started_at: &str, tz: &FixedOffset) -> Option<String> {
    let dt = DateTime::parse_from_rfc3339(started_at).ok()?;
    Some(dt.with_timezone(tz).format("%Y-%m-%d").to_string())
}

/// 逐行构建 SessionListItem（含 local_date / wall_clock）。
#[allow(clippy::too_many_arguments)]
fn build_item(
    id: &str,
    game_id: &str,
    game_name: &str,
    icon_path: Option<String>,
    cover_path: Option<String>,
    started_at: &str,
    ended_at: Option<String>,
    duration_seconds: i64,
    status: &str,
    origin: &str,
    tz: &FixedOffset,
) -> Option<SessionListItem> {
    let local_date = local_date_of(started_at, tz)?;
    let started = DateTime::parse_from_rfc3339(started_at).ok()?;
    let wall_clock_seconds = match ended_at
        .as_deref()
        .and_then(|e| DateTime::parse_from_rfc3339(e).ok())
    {
        Some(ended) => (ended - started).num_seconds().max(0),
        None => duration_seconds, // ended_at 缺失（脏数据）兜底
    };
    Some(SessionListItem {
        id: id.to_string(),
        game_id: game_id.to_string(),
        game_name: game_name.to_string(),
        icon_path,
        cover_path,
        started_at: started_at.to_string(),
        ended_at,
        local_date,
        duration_seconds,
        wall_clock_seconds,
        status: status.to_string(),
        origin: origin.to_string(),
    })
}

/// 查询单条会话并组装 DTO（tz 注入）。
fn get_item(conn: &Connection, session_id: &str, tz: &FixedOffset) -> AppResult<SessionListItem> {
    let row = conn
        .query_row(
            "SELECT s.id, s.game_id, g.name, g.icon_path, g.cover_path, s.started_at, s.ended_at, \
             s.duration_seconds, s.status, s.origin FROM play_sessions s \
             JOIN games g ON g.id = s.game_id WHERE s.id = ?1",
            params![session_id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, Option<String>>(6)?,
                    row.get::<_, i64>(7)?,
                    row.get::<_, String>(8)?,
                    row.get::<_, String>(9)?,
                ))
            },
        )
        .optional()
        .map_err(|err| db_tx_error(err))?
        .ok_or_else(|| AppError::not_found("找不到该会话记录"))?;
    let (
        id,
        game_id,
        game_name,
        icon_path,
        cover_path,
        started_at,
        ended_at,
        duration,
        status,
        origin,
    ) = row;
    build_item(
        &id,
        &game_id,
        &game_name,
        icon_path,
        cover_path,
        &started_at,
        ended_at,
        duration,
        &status,
        &origin,
        tz,
    )
    .ok_or_else(|| AppError::database("会话时间解析失败"))
}

/// 启用清理所需特权不在此模块；以下是查询与修正的核心实现。

/// 时间线 / 单游戏明细共用的分页查询（ADR-26 / 28 / 29）。
///
/// - `range`：区间起点粗筛（ADR-23 口径）；
/// - `game_id`：None = 全库；
/// - `before`：游标 `"started_at|id"`，非法或 None = 第一页；
/// - `limit`：夹到 1..=100；
/// - `tz_offset_minutes`：本地日期换算偏移。
pub fn list_sessions(
    conn: &Connection,
    range: StatsRange,
    game_id: Option<&str>,
    before: Option<&str>,
    limit: i32,
    tz_offset_minutes: i32,
) -> AppResult<SessionPage> {
    let tz = FixedOffset::east_opt(tz_offset_minutes * 60)
        .ok_or_else(|| AppError::invalid_argument("时区偏移无效"))?;

    let limit = limit.clamp(1, LIST_LIMIT_MAX as i32) as i64;
    let since = stats_range_start_utc(range, now_local_date(tz_offset_minutes)?, tz_offset_minutes);

    // 游标解析：非法 → 第一页（不报错）
    let cursor = before
        .and_then(|raw| raw.split_once('|'))
        .map(|(a, b)| (a.to_string(), b.to_string()));

    let since_param = since.unwrap_or_default();
    let game_param = game_id.unwrap_or_default();
    let (cursor_started, cursor_id) = cursor
        .clone()
        .map_or((String::new(), String::new()), |(a, b)| (a, b));

    let sql = "SELECT s.id, s.game_id, g.name, g.icon_path, g.cover_path, s.started_at, s.ended_at, \
               s.duration_seconds, s.status, s.origin \
               FROM play_sessions s JOIN games g ON g.id = s.game_id \
               WHERE s.status != 'running' \
                 AND (?1 = '' OR s.started_at >= ?1) \
                 AND (?2 = '' OR s.game_id = ?2) \
                 AND (?3 = '' OR s.started_at < ?3 OR (s.started_at = ?3 AND s.id < ?4)) \
               ORDER BY s.started_at DESC, s.id DESC \
               LIMIT ?5";

    let mut stmt = conn
        .prepare(sql)
        .map_err(|err| AppError::database("读取会话历史失败").with_detail(err.to_string()))?;
    let mapped = stmt
        .query_map(
            params![
                since_param,
                game_param,
                cursor_started,
                cursor_id,
                limit + 1
            ],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, Option<String>>(6)?,
                    row.get::<_, i64>(7)?,
                    row.get::<_, String>(8)?,
                    row.get::<_, String>(9)?,
                ))
            },
        )
        .map_err(|err| AppError::database("读取会话历史失败").with_detail(err.to_string()))?;

    let mut items: Vec<SessionListItem> = Vec::new();
    for raw in mapped {
        let (
            id,
            game_id,
            game_name,
            icon_path,
            cover_path,
            started_at,
            ended_at,
            duration,
            status,
            origin,
        ) =
            raw.map_err(|err| AppError::database("读取会话历史失败").with_detail(err.to_string()))?;
        if let Some(item) = build_item(
            &id,
            &game_id,
            &game_name,
            icon_path,
            cover_path,
            &started_at,
            ended_at,
            duration,
            &status,
            &origin,
            &tz,
        ) {
            items.push(item);
        } else {
            // 脏 started_at：跳过该行并记 warn，不阻断整页
            log::warn!("会话历史：跳过无法解析时间的记录（game_id={game_id}）");
        }
    }

    // limit + 1 判定：多取一行才有下一页
    let next_before = if items.len() as i64 > limit {
        items.truncate(limit as usize);
        let last = items.last().expect("截断后必有元素");
        Some(format!("{}|{}", last.started_at, last.id))
    } else {
        None
    };

    // day_totals：本页涉及日期（本地）的**全量**当日小计（ADR-29）
    let day_totals = if items.is_empty() {
        Vec::new()
    } else {
        let newest_local = items.first().expect("非空").local_date.clone();
        let oldest_local = items.last().expect("非空").local_date.clone();
        let utc_start = local_date_to_utc(&oldest_local, tz_offset_minutes)?;
        // 上界取「最新日期的次日 00:00（本地）」，即开区间
        let newest_date = NaiveDate::parse_from_str(&newest_local, "%Y-%m-%d")
            .map_err(|_| AppError::invalid_argument("日期解析失败"))?;
        let utc_end = local_date_to_utc(
            &(newest_date + ChronoDuration::days(1))
                .format("%Y-%m-%d")
                .to_string(),
            tz_offset_minutes,
        )?;

        let mut stmt = conn
            .prepare(
                "SELECT s.started_at, s.duration_seconds FROM play_sessions s \
                 WHERE s.status != 'running' AND s.started_at >= ?1 AND s.started_at < ?2 \
                   AND (?3 = '' OR s.game_id = ?3)",
            )
            .map_err(|err| AppError::database("读取当日小计失败").with_detail(err.to_string()))?;
        let raw_rows: Vec<(String, i64)> = stmt
            .query_map(params![utc_start, utc_end, game_param], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            })
            .map_err(|err| AppError::database("读取当日小计失败").with_detail(err.to_string()))?
            .collect::<Result<_, _>>()
            .map_err(|err| AppError::database("读取当日小计失败").with_detail(err.to_string()))?;

        let mut totals: std::collections::BTreeMap<String, (i64, i64)> =
            std::collections::BTreeMap::new();
        for (started_at, duration) in raw_rows {
            if let Some(date) = local_date_of(&started_at, &tz) {
                let bucket = totals.entry(date).or_insert((0, 0));
                bucket.0 += duration;
                bucket.1 += 1;
            }
        }
        totals
            .into_iter()
            .rev()
            .map(|(date, (seconds, sessions))| DayTotal {
                date,
                seconds,
                sessions,
            })
            .collect()
    };

    Ok(SessionPage {
        items,
        next_before,
        day_totals,
    })
}

/// 本地日期 00:00（本地）对应的 UTC 字符串。
fn local_date_to_utc(date_str: &str, tz_offset_minutes: i32) -> AppResult<String> {
    let date = NaiveDate::parse_from_str(date_str, "%Y-%m-%d")
        .map_err(|_| AppError::invalid_argument("日期解析失败"))?;
    let midnight = date.and_hms_opt(0, 0, 0).expect("零点合法");
    let tz = FixedOffset::east_opt(tz_offset_minutes * 60)
        .ok_or_else(|| AppError::invalid_argument("时区偏移无效"))?;
    let local_dt = tz
        .from_local_datetime(&midnight)
        .single()
        .ok_or_else(|| AppError::invalid_argument("本地时间换算失败"))?;
    Ok(local_dt
        .with_timezone(&Utc)
        .to_rfc3339_opts(SecondsFormat::Millis, true))
}

/// 当前本地日期（供命令层取 now_local）。
#[allow(dead_code)]
fn now_local_date(tz_offset_minutes: i32) -> AppResult<NaiveDate> {
    let tz = FixedOffset::east_opt(tz_offset_minutes * 60)
        .ok_or_else(|| AppError::invalid_argument("时区偏移无效"))?;
    Ok(Utc::now().with_timezone(&tz).date_naive())
}

fn stats_range_start_utc(
    range: StatsRange,
    now_local: NaiveDate,
    tz_offset_minutes: i32,
) -> Option<String> {
    super::stats::range_start_utc(range, now_local, tz_offset_minutes)
}

/// 手动补记（ADR-30 / 31）。须在事务内调用。
///
/// - 校验：时长 1 分钟 ~ 24 小时；开始时间不能晚于现在；
/// - 字段约定：`origin = 'manual'`、`status = 'completed'`、
///   `ended_at = started_at + duration`、`tracked_seconds = duration`（保持两列一致），
///   `process_id = 0`、`process_start_identity = 'manual'` 仅占位（对 manual 无意义）；
/// - 同事务回写累计值并重算最近游玩时间。
pub fn add_manual(
    tx: &Connection,
    game_id: &str,
    started_at: &str,
    duration_seconds: i64,
    tz_offset_minutes: i32,
) -> AppResult<SessionListItem> {
    if !(MANUAL_DURATION_MIN..=MANUAL_DURATION_MAX).contains(&duration_seconds) {
        return Err(AppError::invalid_argument(
            "补记时长需在 1 分钟到 24 小时之间",
        ));
    }
    let started = DateTime::parse_from_rfc3339(started_at)
        .map_err(|_| AppError::invalid_argument("开始时间格式无效"))?
        .with_timezone(&Utc);
    if started > Utc::now() {
        return Err(AppError::invalid_argument("开始时间不能晚于现在"));
    }
    let _game_name: String = tx
        .query_row(
            "SELECT name FROM games WHERE id = ?1",
            params![game_id],
            |row| row.get(0),
        )
        .map_err(|_| AppError::not_found("找不到该游戏记录"))?;

    let ended = started + ChronoDuration::seconds(duration_seconds);
    let started_utc = started.to_rfc3339_opts(SecondsFormat::Millis, true);
    let ended_utc = ended.to_rfc3339_opts(SecondsFormat::Millis, true);
    let id = sessions::new_id();

    tx.execute(
        "INSERT INTO play_sessions (id, game_id, started_at, ended_at, duration_seconds, \
         tracked_seconds, last_heartbeat_at, status, process_id, process_start_identity, \
         created_at, origin) VALUES (?1, ?2, ?3, ?4, ?5, ?5, NULL, 'completed', 0, 'manual', ?6, 'manual')",
        params![id, game_id, started_utc, ended_utc, duration_seconds, now_utc()],
    )
    .map_err(db_tx_error)?;

    apply_total_delta(tx, game_id, duration_seconds)?;
    recompute_last_played(tx, game_id)?;

    get_item(tx, &id, &tz_for(tz_offset_minutes))
}

/// 删除会话（ADR-31）。须在事务内调用。
///
/// 差值只有减法路径（不支持改时长，ADR-34）；回写致负 → 一致性错误并整体回滚；
/// 删除后重算最近游玩时间。
pub fn delete_session(
    tx: &Connection,
    session_id: &str,
    tz_offset_minutes: i32,
) -> AppResult<DeleteSessionResult> {
    let removed = get_item(tx, session_id, &tz_for(tz_offset_minutes))?;
    if removed.status == STATUS_RUNNING {
        return Err(AppError::invalid_argument("该游戏正在计时，请先停止计时"));
    }

    tx.execute(
        "DELETE FROM play_sessions WHERE id = ?1 AND status != 'running'",
        params![session_id],
    )
    .map_err(db_tx_error)?;
    apply_total_delta(tx, &removed.game_id, -removed.duration_seconds)?;
    let last = recompute_last_played(tx, &removed.game_id)?;
    let total_play_seconds: i64 = tx
        .query_row(
            "SELECT total_play_seconds FROM games WHERE id = ?1",
            params![removed.game_id],
            |row| row.get(0),
        )
        .map_err(db_tx_error)?;

    let last_played_rewound = match (&last, &removed.ended_at) {
        (Some(new_last), Some(old)) => new_last.as_str() < old.as_str(),
        (None, _) => true,
        _ => false,
    };
    Ok(DeleteSessionResult {
        removed,
        total_play_seconds,
        last_played_rewound,
    })
}

/// 差值回写累计时长（ADR-31，只有减法语义由调用方保证；回写致负 → 一致性错误）。
fn apply_total_delta(tx: &Connection, game_id: &str, delta: i64) -> AppResult<()> {
    let total: i64 = tx
        .query_row(
            "SELECT total_play_seconds FROM games WHERE id = ?1",
            params![game_id],
            |row| row.get(0),
        )
        .map_err(db_tx_error)?;
    if total + delta < 0 {
        return Err(AppError::invalid_argument(
            "累计时长与会话记录不一致，请先运行一致性校验",
        ));
    }
    tx.execute(
        "UPDATE games SET total_play_seconds = total_play_seconds + ?1 WHERE id = ?2",
        params![delta, game_id],
    )
    .map_err(db_tx_error)?;
    Ok(())
}

/// 重算 `games.last_played_at = MAX(ended_at)`（无剩余已完成会话则置 NULL）。
fn recompute_last_played(tx: &Connection, game_id: &str) -> AppResult<Option<String>> {
    tx.execute(
        "UPDATE games SET last_played_at = (SELECT MAX(ended_at) FROM play_sessions \
         WHERE game_id = ?1 AND status != 'running') WHERE id = ?1",
        params![game_id],
    )
    .map_err(db_tx_error)?;
    let last: Option<String> = tx
        .query_row(
            "SELECT last_played_at FROM games WHERE id = ?1",
            params![game_id],
            |row| row.get(0),
        )
        .map_err(db_tx_error)?;
    Ok(last)
}

fn tz_for(tz_offset_minutes: i32) -> FixedOffset {
    FixedOffset::east_opt(tz_offset_minutes * 60).expect("时区偏移合法")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database::Db;
    use crate::database::games::{self, InsertGame, now_utc};
    use crate::database::models::SourceType;
    use crate::database::sessions::{self, InsertSession};

    fn sample<'a>(name: &'a str, launch_path: &'a str) -> InsertGame<'a> {
        InsertGame {
            id: sessions::new_id(),
            name,
            original_name: name,
            source_type: SourceType::Exe,
            source_path: launch_path,
            launch_path,
            launch_args: "",
            working_directory: None,
            cover_path: None,
            icon_path: None,
            is_launcher: false,
        }
    }

    fn insert_raw(
        conn: &Connection,
        id: &str,
        game_id: &str,
        started_at: &str,
        duration: i64,
        status: &str,
        origin: &str,
    ) {
        conn.execute(
            "INSERT INTO play_sessions (id, game_id, started_at, ended_at, duration_seconds, \
             tracked_seconds, last_heartbeat_at, status, process_id, process_start_identity, \
             created_at, origin) VALUES (?1, ?2, ?3, NULL, ?4, ?4, NULL, ?5, 0, 'test', ?6, ?7)",
            params![id, game_id, started_at, duration, status, now_utc(), origin],
        )
        .expect("插入测试会话");
    }

    fn total_of(db: &Db, game_id: &str) -> i64 {
        db.with_conn(|conn| {
            Ok(conn
                .query_row(
                    "SELECT total_play_seconds FROM games WHERE id = ?1",
                    params![game_id],
                    |row| row.get(0),
                )
                .expect("累计值"))
        })
        .expect("查询失败")
    }

    /// 测试 #1：补记写入 —— origin/status/duration/tracked 一致，进程字段占位。
    #[test]
    fn manual_session_fields_are_correct() {
        let db = Db::open_in_memory().expect("内存库");
        let game = db
            .with_conn(|conn| games::insert(conn, &sample("补记目标", "C://g.exe")))
            .expect("插入游戏");

        let item = db
            .with_tx(|tx| add_manual(tx, &game.id, "2026-12-01T10:00:00Z", 5400, 480))
            .expect("补记应成功");

        assert_eq!(item.game_id, game.id);
        assert_eq!(item.duration_seconds, 5400);
        assert_eq!(item.status, "completed");
        assert_eq!(item.origin, "manual");
        assert_eq!(item.wall_clock_seconds, 5400);
        assert!(
            item.ended_at
                .as_deref()
                .is_some_and(|e| e.starts_with("2026-12-01T11:30"))
        );
        assert_eq!(item.local_date, "2026-12-01");

        let stored = db
            .with_conn(|conn| {
                Ok(
                    conn.query_row(
                        "SELECT tracked_seconds, process_id, process_start_identity FROM play_sessions WHERE id = ?1",
                        params![item.id],
                        |row| {
                            Ok((
                                row.get::<_, i64>(0)?,
                                row.get::<_, i64>(1)?,
                                row.get::<_, String>(2)?,
                            ))
                        },
                    )
                    .expect("查回存储行"),
                )
            })
            .expect("查询失败");
        assert_eq!(stored.0, 5400); // tracked 与 duration 一致（ADR-30 字段约定）
        assert_eq!(stored.1, 0); // 占位
        assert_eq!(stored.2, "manual"); // 占位
    }

    /// 测试 #2：补记累加 —— total_play_seconds 增加等量。
    #[test]
    fn manual_session_accumulates_total() {
        let db = Db::open_in_memory().expect("内存库");
        let game = db
            .with_conn(|conn| games::insert(conn, &sample("累加目标", "C://g.exe")))
            .expect("插入游戏");
        assert_eq!(total_of(&db, &game.id), 0);

        db.with_tx(|tx| add_manual(tx, &game.id, "2026-12-01T10:00:00Z", 5400, 480))
            .expect("补记应成功");
        assert_eq!(total_of(&db, &game.id), 5400);
    }

    /// 测试 #3：补记时长越界（0 / 25 小时）→ InvalidArgument 且库未变。
    #[test]
    fn manual_duration_out_of_range_rejected() {
        let db = Db::open_in_memory().expect("内存库");
        let game = db
            .with_conn(|conn| games::insert(conn, &sample("越界目标", "C://g.exe")))
            .expect("插入游戏");

        for duration in [0, 90_001] {
            let err = db
                .with_tx(|tx| add_manual(tx, &game.id, "2026-01-01T10:00:00Z", duration, 480))
                .expect_err("越界应报错");
            assert!(err.message().contains("1 分钟到 24 小时"));
        }
        assert_eq!(total_of(&db, &game.id), 0);
        let count: i64 = db
            .with_conn(|conn| {
                Ok(conn
                    .query_row("SELECT COUNT(*) FROM play_sessions", [], |row| row.get(0))
                    .expect("计数"))
            })
            .expect("查询失败");
        assert_eq!(count, 0); // 库未变
    }

    /// 测试 #4：补记开始时间在未来 → InvalidArgument。
    #[test]
    fn manual_future_start_rejected() {
        let db = Db::open_in_memory().expect("内存库");
        let game = db
            .with_conn(|conn| games::insert(conn, &sample("未来目标", "C://g.exe")))
            .expect("插入游戏");
        let err = db
            .with_tx(|tx| add_manual(tx, &game.id, "2099-01-01T10:00:00Z", 3600, 480))
            .expect_err("未来时间应报错");
        assert!(err.message().contains("不能晚于现在"));
    }

    /// 测试 #5：删除会话 —— 会话消失，累计值减去该段。
    #[test]
    fn delete_session_removes_and_decreases() {
        let db = Db::open_in_memory().expect("内存库");
        let game = db
            .with_conn(|conn| games::insert(conn, &sample("删除目标", "C://g.exe")))
            .expect("插入游戏");
        let item = db
            .with_tx(|tx| add_manual(tx, &game.id, "2026-12-01T10:00:00Z", 5400, 480))
            .expect("补记应成功");

        let result = db
            .with_tx(|tx| delete_session(tx, &item.id, 480))
            .expect("删除应成功");
        assert_eq!(result.total_play_seconds, 0);
        assert!(result.last_played_rewound); // 唯一会话被删 → 最近游玩回退到空

        let count: i64 = db
            .with_conn(|conn| {
                Ok(conn
                    .query_row("SELECT COUNT(*) FROM play_sessions", [], |row| row.get(0))
                    .expect("计数"))
            })
            .expect("查询失败");
        assert_eq!(count, 0);
    }

    /// 测试 #6：删除最后一次会话 —— last_played_at 回退到上一条；rewound = true。
    #[test]
    fn delete_last_session_rewinds_last_played() {
        let db = Db::open_in_memory().expect("内存库");
        let game = db
            .with_conn(|conn| games::insert(conn, &sample("回退目标", "C://g.exe")))
            .expect("插入游戏");

        let _first = db
            .with_tx(|tx| add_manual(tx, &game.id, "2026-12-01T10:00:00Z", 3600, 480))
            .expect("第一次补记");
        let second = db
            .with_tx(|tx| add_manual(tx, &game.id, "2026-12-02T10:00:00Z", 3600, 480))
            .expect("第二次补记");
        assert!(last_played_startswith(&db, &game.id, "2026-12-02"));

        let result = db
            .with_tx(|tx| delete_session(tx, &second.id, 480))
            .expect("删除应成功");
        assert!(result.last_played_rewound);
        assert!(last_played_startswith(&db, &game.id, "2026-12-01"));
    }

    fn last_played_startswith(db: &Db, game_id: &str, prefix: &str) -> bool {
        db.with_conn(|conn| {
            Ok(conn
                .query_row(
                    "SELECT last_played_at FROM games WHERE id = ?1",
                    params![game_id],
                    |row| row.get::<_, Option<String>>(0),
                )
                .expect("最近游玩")
                .is_some_and(|v| v.starts_with(prefix)))
        })
        .expect("查询失败")
    }

    /// 测试 #7：删除 running 会话 → InvalidArgument，库未修改。
    #[test]
    fn running_session_cannot_be_deleted() {
        let db = Db::open_in_memory().expect("内存库");
        let game = db
            .with_conn(|conn| games::insert(conn, &sample("运行中目标", "C://g.exe")))
            .expect("插入游戏");
        let running = db
            .with_conn(|conn| {
                sessions::insert(
                    conn,
                    &InsertSession {
                        id: sessions::new_id(),
                        game_id: &game.id,
                        started_at: &now_utc(),
                        process_id: 100,
                        process_start_identity: "test",
                    },
                )
            })
            .expect("插入 running 会话");

        let err = db
            .with_tx(|tx| delete_session(tx, &running.id, 480))
            .expect_err("running 会话不可删除");
        assert!(err.message().contains("请先停止计时"));
        let count: i64 = db
            .with_conn(|conn| {
                Ok(conn
                    .query_row("SELECT COUNT(*) FROM play_sessions", [], |row| row.get(0))
                    .expect("计数"))
            })
            .expect("查询失败");
        assert_eq!(count, 1); // 库未修改
    }

    /// 测试 #8：回写导致负数 → InvalidArgument 且事务回滚（会话保持原值）。
    #[test]
    fn negative_total_rolls_back() {
        let db = Db::open_in_memory().expect("内存库");
        let game = db
            .with_conn(|conn| games::insert(conn, &sample("不一致目标", "C://g.exe")))
            .expect("插入游戏");
        let item = db
            .with_tx(|tx| add_manual(tx, &game.id, "2026-12-01T10:00:00Z", 3600, 480))
            .expect("补记应成功");

        // 制造不一致：累计值 100 < 会话时长 3600
        db.with_conn(|conn| {
            conn.execute(
                "UPDATE games SET total_play_seconds = 100 WHERE id = ?1",
                params![game.id],
            )
            .expect("制造不一致");
            Ok(())
        })
        .expect("更新失败");

        let err = db
            .with_tx(|tx| delete_session(tx, &item.id, 480))
            .expect_err("回写致负应报错");
        assert!(err.message().contains("不一致"));

        // 事务回滚：会话保持原值
        let still_there = db
            .with_conn(|conn| {
                Ok(conn
                    .query_row(
                        "SELECT duration_seconds FROM play_sessions WHERE id = ?1",
                        params![item.id],
                        |row| row.get::<_, i64>(0),
                    )
                    .expect("会话仍在"))
            })
            .expect("查询失败");
        assert_eq!(still_there, 3600i64);
    }

    /// 测试 #9：游标分页 —— 25 条，首屏 20 + 次屏 5，并集无重复、无遗漏。
    #[test]
    fn cursor_pagination_covers_all() {
        let db = Db::open_in_memory().expect("内存库");
        let game = db
            .with_conn(|conn| games::insert(conn, &sample("分页目标", "C://g.exe")))
            .expect("插入游戏");
        db.with_conn(|conn| {
            for i in 0..25u32 {
                let second = format!("{:02}", i);
                insert_raw(
                    conn,
                    &format!("row-{i:02}"),
                    &game.id,
                    &format!("2026-12-01T10:00:{second}Z"),
                    60,
                    "completed",
                    "app",
                );
            }
            Ok(())
        })
        .expect("插入失败");

        let page1 = db
            .with_conn(|conn| list_sessions(conn, StatsRange::All, None, None, 20, 480))
            .expect("第一页");
        assert_eq!(page1.items.len(), 20);
        let cursor = page1.next_before.clone().expect("应还有下一页");

        let page2 = db
            .with_conn(|conn| list_sessions(conn, StatsRange::All, None, Some(&cursor), 20, 480))
            .expect("第二页");
        assert_eq!(page2.items.len(), 5);
        assert!(page2.next_before.is_none()); // 恰好取完

        // 并集无重复、无遗漏
        let mut seen: Vec<&str> = page1.items.iter().map(|i| i.id.as_str()).collect();
        seen.extend(page2.items.iter().map(|i| i.id.as_str()));
        seen.sort();
        seen.dedup();
        assert_eq!(seen.len(), 25);
    }

    /// 测试 #10：同秒多条会话 —— 游标带 id，翻页不漏行。
    #[test]
    fn same_second_sessions_not_skipped() {
        let db = Db::open_in_memory().expect("内存库");
        let game = db
            .with_conn(|conn| games::insert(conn, &sample("同秒目标", "C://g.exe")))
            .expect("插入游戏");
        // 25 条同一秒的会话，id 固定升序便于断言
        db.with_conn(|conn| {
            for i in 1..=25u32 {
                insert_raw(
                    conn,
                    &format!("s{i:02}"),
                    &game.id,
                    "2026-12-01T10:00:00.000Z",
                    60,
                    "completed",
                    "app",
                );
            }
            Ok(())
        })
        .expect("插入失败");

        let page1 = db
            .with_conn(|conn| list_sessions(conn, StatsRange::All, None, None, 20, 480))
            .expect("第一页");
        assert_eq!(page1.items.len(), 20);
        let cursor = page1.next_before.clone().expect("应还有下一页");
        assert!(cursor.contains("|"));

        let page2 = db
            .with_conn(|conn| list_sessions(conn, StatsRange::All, None, Some(&cursor), 20, 480))
            .expect("第二页");
        assert_eq!(page2.items.len(), 5);

        let mut seen: Vec<&str> = page1.items.iter().map(|i| i.id.as_str()).collect();
        seen.extend(page2.items.iter().map(|i| i.id.as_str()));
        seen.sort();
        seen.dedup();
        assert_eq!(seen.len(), 25); // 不漏不重
    }

    /// 测试 #11：gameId 过滤 —— 只返回该游戏；dayTotals 也只统计该游戏。
    #[test]
    fn game_filter_filters_rows_and_day_totals() {
        let db = Db::open_in_memory().expect("内存库");
        let game_a = db
            .with_conn(|conn| games::insert(conn, &sample("游戏甲", "C:////a.exe")))
            .expect("插入 a");
        let game_b = db
            .with_conn(|conn| games::insert(conn, &sample("游戏乙", "C:////b.exe")))
            .expect("插入 b");
        db.with_conn(|conn| {
            insert_raw(
                conn,
                "row-a",
                &game_a.id,
                "2026-12-01T10:00:00Z",
                600,
                "completed",
                "app",
            );
            insert_raw(
                conn,
                "row-b",
                &game_b.id,
                "2026-12-01T11:00:00Z",
                900,
                "completed",
                "app",
            );
            Ok(())
        })
        .expect("插入失败");

        let page = db
            .with_conn(|conn| list_sessions(conn, StatsRange::All, Some(&game_a.id), None, 20, 480))
            .expect("查询");
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].game_id, game_a.id);
        let day = page
            .day_totals
            .iter()
            .find(|d| d.date == "2026-12-01")
            .expect("当日小计");
        assert_eq!(day.seconds, 600); // 只统计该游戏
        assert_eq!(day.sessions, 1);
    }

    /// 测试 #12：dayTotals 跨页稳定 —— 某天 3 条分散两页，两页组头合计一致。
    #[test]
    fn day_totals_stable_across_pages() {
        let db = Db::open_in_memory().expect("内存库");
        let game = db
            .with_conn(|conn| games::insert(conn, &sample("跨页目标", "C:////g.exe")))
            .expect("插入游戏");
        // 11-30 共 22 条（DESC 排序下页边界落在 11-30 内部：切成 17 + 5）
        // + 12-01 共 3 条 → dayTotals 的 11-30 在两页里都必须是全量 22 条
        db.with_conn(|conn| {
            for i in 0..22u32 {
                insert_raw(
                    conn,
                    &format!("n{i:02}"),
                    &game.id,
                    &format!("2026-11-30T10:00:{:02}Z", i),
                    60,
                    "completed",
                    "app",
                );
            }
            for i in 0..3u32 {
                insert_raw(
                    conn,
                    &format!("d{i:02}"),
                    &game.id,
                    &format!("2026-12-01T10:00:{:02}Z", i),
                    60,
                    "completed",
                    "app",
                );
            }
            Ok(())
        })
        .expect("插入失败");

        let page1 = db
            .with_conn(|conn| list_sessions(conn, StatsRange::All, None, None, 20, 480))
            .expect("第一页");
        assert_eq!(page1.items.len(), 20);
        let cursor = page1.next_before.clone().expect("应还有下一页");
        let page2 = db
            .with_conn(|conn| list_sessions(conn, StatsRange::All, None, Some(&cursor), 20, 480))
            .expect("第二页");

        // 两页的 11-30 小计都必须是全量 22 条（该天被切分在两页）
        let day30_p1 = page1
            .day_totals
            .iter()
            .find(|d| d.date == "2026-11-30")
            .expect("第一页 dayTotals 应含 11-30");
        assert_eq!(day30_p1.sessions, 22);
        let day30_p2 = page2
            .day_totals
            .iter()
            .find(|d| d.date == "2026-11-30")
            .expect("第二页 dayTotals 应含 11-30");
        assert_eq!(day30_p2.sessions, 22); // 跨页稳定
        // 12-01 的 3 条全部在第一页
        let day1_p1 = page1
            .day_totals
            .iter()
            .find(|d| d.date == "2026-12-01")
            .expect("第一页 dayTotals 应含 12-01");
        assert_eq!(day1_p1.sessions, 3);
    }

    /// 测试 #13：running 不出现在任意页结果中。
    #[test]
    fn running_sessions_never_appear() {
        let db = Db::open_in_memory().expect("内存库");
        let game = db
            .with_conn(|conn| games::insert(conn, &sample("运行排除目标", "C:////g.exe")))
            .expect("插入游戏");
        db.with_conn(|conn| {
            for i in 0..3u32 {
                insert_raw(
                    conn,
                    &format!("c{i:02}"),
                    &game.id,
                    &format!("2026-12-01T10:00:{:02}Z", i),
                    60,
                    "completed",
                    "app",
                );
            }
            insert_raw(
                conn,
                "row-running",
                &game.id,
                "2026-12-01T11:00:00Z",
                0,
                "running",
                "app",
            );
            Ok(())
        })
        .expect("插入失败");

        let page = db
            .with_conn(|conn| list_sessions(conn, StatsRange::All, None, None, 20, 480))
            .expect("查询");
        assert_eq!(page.items.len(), 3); // running 被排除
        assert!(page.items.iter().all(|item| item.status != "running"));
    }

    /// 测试 #14：游标格式非法 → 退化为第一页，不报错。
    #[test]
    fn invalid_cursor_degrades_to_first_page() {
        let db = Db::open_in_memory().expect("内存库");
        let game = db
            .with_conn(|conn| games::insert(conn, &sample("非法游标目标", "C:////g.exe")))
            .expect("插入游戏");
        db.with_conn(|conn| {
            for i in 0..3u32 {
                insert_raw(
                    conn,
                    &format!("c{i:02}"),
                    &game.id,
                    &format!("2026-12-01T10:00:{:02}Z", i),
                    60,
                    "completed",
                    "app",
                );
            }
            Ok(())
        })
        .expect("插入失败");

        let page = db
            .with_conn(|conn| {
                list_sessions(conn, StatsRange::All, None, Some("garbage-cursor"), 20, 480)
            })
            .expect("非法游标应退化为第一页");
        assert_eq!(page.items.len(), 3);
        assert!(page.next_before.is_none());
    }
}
