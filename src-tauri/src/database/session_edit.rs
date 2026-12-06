//! 会话修正链路（设计文档 ADR-26，S2）：
//! 补记 / 改时长 / 删除 —— 全部在事务内完成「改会话 + 差值回写累计值」，
//! 并保持 `games.last_played_at` 与 `MAX(ended_at)` 的不变式。
//!
//! 约束（ADR-26）：
//! - 只允许修改 / 删除 `status != 'running'` 的会话（running 由追踪器持有）；
//! - `duration_seconds` 夹到 >= 0；回写后累计值为负 → 报一致性错误；
//! - 删除会话后重算 `last_played_at = MAX(ended_at)`（无剩余会话则置 NULL）；
//! - 手动补记 `origin = 'manual'`、`status = 'completed'`，进程字段仅占位。
//!
//! 三个函数均在 `Db::with_tx` 传入的事务内执行（`&Connection` 即事务），
//! 事务的开启与提交由调用方负责。

use chrono::{DateTime, Duration as ChronoDuration, SecondsFormat, Utc};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;

use crate::error::{AppError, AppResult};

use super::games::now_utc;
use super::models::PlaySession;
use super::sessions::{self, STATUS_RUNNING};

/// 手动补记的时长下限（1 分钟）。
const MANUAL_DURATION_MIN: i64 = 60;
/// 手动补记的时长上限（24 小时）。
const MANUAL_DURATION_MAX: i64 = 86_400;

/// 会话历史 DTO（墙钟与计时口径分别展示，ADR-20）。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GameSessionDto {
    pub id: String,
    pub game_id: String,
    pub started_at: String,
    pub ended_at: Option<String>,
    pub duration_seconds: i64,
    /// 墙钟跨度（ended_at - started_at）；ended_at 缺失时按 started_at + duration 兜底。
    pub wall_clock_seconds: i64,
    pub status: String,
    pub origin: String,
}

/// 删除会话的结果（前端提示文案依据）。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteSessionResult {
    /// 被删除会话的时长（用于「累计时长已同步减少 X」文案）。
    pub freed_seconds: i64,
    /// 是否发生了最近游玩时间回退（删除的是该游戏最后一次会话）。
    pub last_played_rolled_back: bool,
}

/// PlaySession → DTO（墙钟由后端计算，避免前端重复解析时区）。
#[must_use]
pub fn to_dto(session: &PlaySession) -> GameSessionDto {
    let wall_clock_seconds = match &session.ended_at {
        Some(ended) => {
            match (
                DateTime::parse_from_rfc3339(ended),
                DateTime::parse_from_rfc3339(&session.started_at),
            ) {
                (Ok(ended), Ok(started)) => (ended - started).num_seconds().max(0),
                // 脏数据兜底（§6.3）：ended_at 解析失败时按 started_at + duration
                _ => session.duration_seconds,
            }
        }
        None => session.duration_seconds,
    };
    GameSessionDto {
        id: session.id.clone(),
        game_id: session.game_id.clone(),
        started_at: session.started_at.clone(),
        ended_at: session.ended_at.clone(),
        duration_seconds: session.duration_seconds,
        wall_clock_seconds,
        status: session.status.clone(),
        origin: session.origin.clone(),
    }
}

fn db_tx_error(err: rusqlite::Error) -> AppError {
    AppError::database("保存会话记录失败").with_detail(err.to_string())
}

fn get_in_tx(tx: &Connection, session_id: &str) -> AppResult<PlaySession> {
    tx.query_row(
        &format!(
            "SELECT {} FROM play_sessions WHERE id = ?1",
            PlaySession::COLUMNS
        ),
        params![session_id],
        PlaySession::from_row,
    )
    .optional()
    .map_err(|err| db_tx_error(err))?
    .ok_or_else(|| AppError::not_found("找不到该会话记录"))
}

/// 重算 `games.last_played_at = MAX(ended_at)`（无剩余已完成会话则置 NULL）。
fn recompute_last_played(tx: &Connection, game_id: &str) -> AppResult<Option<String>> {
    tx.execute(
        "UPDATE games SET last_played_at = (SELECT MAX(ended_at) FROM play_sessions \
         WHERE game_id = ?1 AND status != 'running') WHERE id = ?1",
        params![game_id],
    )
    .map_err(|err| AppError::database("重算最近游玩时间失败").with_detail(err.to_string()))?;
    let last: Option<String> = tx
        .query_row(
            "SELECT last_played_at FROM games WHERE id = ?1",
            params![game_id],
            |row| row.get(0),
        )
        .map_err(|err| AppError::database("读取最近游玩时间失败").with_detail(err.to_string()))?;
    Ok(last)
}

/// 差值回写累计时长。回写后为负 → 一致性错误（ADR-26）。
fn apply_total_delta(tx: &Connection, game_id: &str, delta: i64) -> AppResult<()> {
    let total: i64 = tx
        .query_row(
            "SELECT total_play_seconds FROM games WHERE id = ?1",
            params![game_id],
            |row| row.get(0),
        )
        .map_err(|err| AppError::database("读取累计时长失败").with_detail(err.to_string()))?;
    if total + delta < 0 {
        return Err(AppError::invalid_argument(
            "累计时长与会话记录不一致，请先运行一致性校验",
        ));
    }
    tx.execute(
        "UPDATE games SET total_play_seconds = total_play_seconds + ?1 WHERE id = ?2",
        params![delta, game_id],
    )
    .map_err(|err| AppError::database("回写累计时长失败").with_detail(err.to_string()))?;
    Ok(())
}

/// 手动补记一次游玩（ADR-25）。须在事务内调用。
///
/// - `started_at`：RFC3339 字符串（带本地时区偏移亦可）；不能在未来；
/// - `duration_seconds`：1 分钟 ~ 24 小时；
/// - 写入 `origin = 'manual'`、`status = 'completed'`，`ended_at = started_at + duration`；
/// - 同事务回写累计值，并保持 `last_played_at` 不变式。
pub fn add_manual(
    tx: &Connection,
    game_id: &str,
    started_at: &str,
    duration_seconds: i64,
) -> AppResult<GameSessionDto> {
    if !(MANUAL_DURATION_MIN..=MANUAL_DURATION_MAX).contains(&duration_seconds) {
        return Err(AppError::invalid_argument(
            "补记时长需在 1 分钟到 24 小时之间",
        ));
    }
    let started = DateTime::parse_from_rfc3339(started_at)
        .map_err(|_| AppError::invalid_argument("开始时间格式无效"))?
        .with_timezone(&Utc);
    if started > Utc::now() {
        return Err(AppError::invalid_argument("开始时间不能在未来"));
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
         created_at, origin) VALUES (?1, ?2, ?3, ?4, ?5, 0, NULL, 'completed', 0, 'manual', ?6, 'manual')",
        params![id, game_id, started_utc, ended_utc, duration_seconds, now_utc()],
    )
    .map_err(|err| db_tx_error(err))?;

    apply_total_delta(tx, game_id, duration_seconds)?;
    recompute_last_played(tx, game_id)?;

    let session = get_in_tx(tx, &id)?;
    Ok(to_dto(&session))
}

/// 改写会话时长（ADR-26）：同事务差值回写累计值。须在事务内调用。
///
/// 只允许 `status != 'running'` 的会话；新值 >= 0；`ended_at` 不变（只改计时口径，
/// 墙钟跨度照旧展示，差值由会话历史解释）。
pub fn update_duration(
    tx: &Connection,
    session_id: &str,
    duration_seconds: i64,
) -> AppResult<GameSessionDto> {
    let session = get_in_tx(tx, session_id)?;
    if session.status == STATUS_RUNNING {
        return Err(AppError::invalid_argument("该游戏正在计时，请先停止计时"));
    }
    if duration_seconds < 0 {
        return Err(AppError::invalid_argument("时长不能为负数"));
    }
    let delta = duration_seconds - session.duration_seconds;
    apply_total_delta(tx, &session.game_id, delta)?;
    tx.execute(
        "UPDATE play_sessions SET duration_seconds = ?1 WHERE id = ?2",
        params![duration_seconds, session_id],
    )
    .map_err(|err| db_tx_error(err))?;

    let updated = get_in_tx(tx, session_id)?;
    Ok(to_dto(&updated))
}

/// 删除会话（ADR-26）：同事务差值回写累计值，并重算最近游玩时间。须在事务内调用。
///
/// 若删除的是该游戏最后一次会话，`last_played_at` 回退到上一次记录（或置 NULL）。
pub fn delete_session(tx: &Connection, session_id: &str) -> AppResult<DeleteSessionResult> {
    let session = get_in_tx(tx, session_id)?;
    if session.status == STATUS_RUNNING {
        return Err(AppError::invalid_argument("该游戏正在计时，请先停止计时"));
    }
    let old_ended = session.ended_at.clone();

    tx.execute(
        "DELETE FROM play_sessions WHERE id = ?1",
        params![session_id],
    )
    .map_err(|err| db_tx_error(err))?;
    // delta = -旧时长（ADR-26）
    apply_total_delta(tx, &session.game_id, -session.duration_seconds)?;
    let last = recompute_last_played(tx, &session.game_id)?;

    let rolled_back = match (&last, &old_ended) {
        (Some(new_last), Some(old)) => new_last.as_str() < old.as_str(),
        (None, _) => true, // 已无剩余会话 → 回退到空
        _ => false,
    };
    Ok(DeleteSessionResult {
        freed_seconds: session.duration_seconds,
        last_played_rolled_back: rolled_back,
    })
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

    fn last_played_of(db: &Db, game_id: &str) -> Option<String> {
        db.with_conn(|conn| {
            Ok(conn
                .query_row(
                    "SELECT last_played_at FROM games WHERE id = ?1",
                    params![game_id],
                    |row| row.get(0),
                )
                .expect("最近游玩"))
        })
        .expect("查询失败")
    }

    /// 测试 #10：补记写入 —— origin=manual、status=completed、时长与 ended_at 正确。
    #[test]
    fn manual_session_fields_are_correct() {
        let db = Db::open_in_memory().expect("内存库");
        let game = db
            .with_conn(|conn| games::insert(conn, &sample("补记目标", "C://g.exe")))
            .expect("插入游戏");

        let dto = db
            .with_tx(|tx| add_manual(tx, &game.id, "2026-12-01T10:00:00Z", 5400))
            .expect("补记应成功");

        assert_eq!(dto.game_id, game.id);
        assert_eq!(dto.duration_seconds, 5400);
        assert_eq!(dto.status, "completed");
        assert_eq!(dto.origin, "manual");
        assert_eq!(dto.wall_clock_seconds, 5400); // ended = started + duration
        assert!(
            dto.ended_at
                .as_deref()
                .is_some_and(|e| e.starts_with("2026-12-01T11:30"))
        );
        let stored = db
            .with_conn(|conn| get_in_tx(conn, &dto.id))
            .expect("查回存储行");
        assert_eq!(stored.process_id, 0);
        assert_eq!(stored.process_start_identity, "manual");
    }

    /// 测试 #11：补记累加 —— 事务后 total_play_seconds 增加等量。
    #[test]
    fn manual_session_accumulates_total() {
        let db = Db::open_in_memory().expect("内存库");
        let game = db
            .with_conn(|conn| games::insert(conn, &sample("累加目标", "C://g.exe")))
            .expect("插入游戏");
        assert_eq!(total_of(&db, &game.id), 0);

        db.with_tx(|tx| add_manual(tx, &game.id, "2026-12-01T10:00:00Z", 5400))
            .expect("补记应成功");
        assert_eq!(total_of(&db, &game.id), 5400);
        // last_played_at 保持不变式：等于本次会话的 ended_at
        assert!(
            last_played_of(&db, &game.id)
                .expect("最近游玩应有值")
                .starts_with("2026-12-01T11:30")
        );
    }

    /// 测试 #12：改时长 —— 会话与累计值同步变化，ended_at 不变。
    #[test]
    fn update_duration_adjusts_session_and_total() {
        let db = Db::open_in_memory().expect("内存库");
        let game = db
            .with_conn(|conn| games::insert(conn, &sample("改写目标", "C://g.exe")))
            .expect("插入游戏");
        let dto = db
            .with_tx(|tx| add_manual(tx, &game.id, "2026-12-01T10:00:00Z", 5400))
            .expect("补记应成功");

        let updated = db
            .with_tx(|tx| update_duration(tx, &dto.id, 7200))
            .expect("改写应成功");
        assert_eq!(updated.duration_seconds, 7200);
        assert_eq!(total_of(&db, &game.id), 7200); // 5400 + delta(1800)
        assert_eq!(updated.ended_at, dto.ended_at); // ended_at 不变
    }

    /// 测试 #13：删除会话 —— 累计值同步减少。
    #[test]
    fn delete_session_decreases_total() {
        let db = Db::open_in_memory().expect("内存库");
        let game = db
            .with_conn(|conn| games::insert(conn, &sample("删除目标", "C://g.exe")))
            .expect("插入游戏");
        let dto = db
            .with_tx(|tx| add_manual(tx, &game.id, "2026-12-01T10:00:00Z", 5400))
            .expect("补记应成功");

        let result = db
            .with_tx(|tx| delete_session(tx, &dto.id))
            .expect("删除应成功");
        assert_eq!(result.freed_seconds, 5400);
        assert_eq!(total_of(&db, &game.id), 0);
    }

    /// 测试 #14：删除最后一次会话 —— last_played_at 回退到上一次记录。
    #[test]
    fn delete_last_session_rolls_back_last_played() {
        let db = Db::open_in_memory().expect("内存库");
        let game = db
            .with_conn(|conn| games::insert(conn, &sample("回退目标", "C://g.exe")))
            .expect("插入游戏");

        let _first = db
            .with_tx(|tx| add_manual(tx, &game.id, "2026-12-01T10:00:00Z", 3600))
            .expect("第一次补记");
        let second = db
            .with_tx(|tx| add_manual(tx, &game.id, "2026-12-02T10:00:00Z", 3600))
            .expect("第二次补记");
        assert!(
            last_played_of(&db, &game.id)
                .as_deref()
                .is_some_and(|v| v.starts_with("2026-12-02"))
        );

        let result = db
            .with_tx(|tx| delete_session(tx, &second.id))
            .expect("删除应成功");
        assert!(result.last_played_rolled_back);
        let last = last_played_of(&db, &game.id).expect("应回退到第一次记录");
        assert!(last.starts_with("2026-12-01")); // 回退到上一次记录
        assert_eq!(total_of(&db, &game.id), 3600);
    }

    /// 测试 #15：running 会话不可改 / 不可删。
    #[test]
    fn running_session_cannot_be_modified() {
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

        let update_err = db
            .with_tx(|tx| update_duration(tx, &running.id, 600))
            .expect_err("running 会话不可改时长");
        assert!(update_err.message().contains("请先停止计时"));
        let delete_err = db
            .with_tx(|tx| delete_session(tx, &running.id))
            .expect_err("running 会话不可删除");
        assert!(delete_err.message().contains("请先停止计时"));
    }

    /// 校验：补记时长越界 / 开始时间在未来 / 回写致负。
    #[test]
    fn manual_session_validations() {
        let db = Db::open_in_memory().expect("内存库");
        let game = db
            .with_conn(|conn| games::insert(conn, &sample("校验目标", "C://g.exe")))
            .expect("插入游戏");

        // 时长 30 秒（低于下限）
        let err = db
            .with_tx(|tx| add_manual(tx, &game.id, "2026-01-01T10:00:00Z", 30))
            .expect_err("低于下限应报错");
        assert!(err.message().contains("1 分钟到 24 小时"));
        // 时长 25 小时（超上限）
        let err = db
            .with_tx(|tx| add_manual(tx, &game.id, "2026-01-01T10:00:00Z", 90_001))
            .expect_err("超上限应报错");
        assert!(err.message().contains("1 分钟到 24 小时"));
        // 开始时间在未来
        let err = db
            .with_tx(|tx| add_manual(tx, &game.id, "2099-01-01T10:00:00Z", 3600))
            .expect_err("未来时间应报错");
        assert!(err.message().contains("不能在未来"));

        // 回写致负：手工把累计值改小，再删大时长会话
        let dto = db
            .with_tx(|tx| add_manual(tx, &game.id, "2026-01-01T10:00:00Z", 3600))
            .expect("补记应成功");
        db.with_conn(|conn| {
            conn.execute(
                "UPDATE games SET total_play_seconds = 100 WHERE id = ?1",
                params![game.id],
            )
            .expect("制造不一致");
            Ok(())
        })
        .expect("制造不一致");
        let err = db
            .with_tx(|tx| delete_session(tx, &dto.id))
            .expect_err("回写致负应报错");
        assert!(err.message().contains("不一致"));
    }
}
