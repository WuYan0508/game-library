//! 启动与会话命令（对应 docs/architecture.md §7.1「启动与会话」）。

use serde::Serialize;
use tauri::State;

use crate::database::Db;
use crate::database::games;
use crate::database::session_history;
use crate::error::{AppError, AppResult};
use crate::tracker::session::{ActiveSessionDto, SessionEnded, SessionManager, SessionStarted};

/// 从应用内启动游戏，并开始跟踪这次会话。
///
/// 失败返回结构化错误；同一游戏已有活动会话时返回 `AlreadyRunning`。
#[tauri::command]
pub fn launch_game(
    app: tauri::AppHandle,
    db: State<'_, Db>,
    sessions: State<'_, SessionManager>,
    game_id: String,
) -> AppResult<SessionStarted> {
    let game = db.with_conn(|conn| games::get(conn, &game_id))?;
    let started = sessions.start(&game);
    if started.is_ok() {
        // 最近启动列表变化 —— 刷新托盘菜单
        crate::update_tray_menu(&app);
    }
    started
}

/// 当前正在被跟踪的会话。
#[tauri::command]
pub fn get_active_sessions(sessions: State<'_, SessionManager>) -> Vec<ActiveSessionDto> {
    sessions.active_sessions()
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StopTrackingResult {
    /// 是否真的停掉了一个会话（false 表示该游戏本来就没在跟踪）。
    pub stopped: bool,
    pub session: Option<SessionEnded>,
}

/// 停止跟踪。
///
/// **只停表，绝不结束游戏进程** —— 用户可能只是不想继续计时了。
#[tauri::command]
pub fn stop_tracking(
    sessions: State<'_, SessionManager>,
    game_id: String,
) -> AppResult<StopTrackingResult> {
    let session = sessions.stop_tracking(&game_id)?;
    Ok(StopTrackingResult {
        stopped: session.is_some(),
        session,
    })
}

/// 手动补记一次游玩（ADR-25/26）。
#[tauri::command]
pub fn add_manual_session(
    db: State<'_, Db>,
    game_id: String,
    started_at: String,
    duration_seconds: i64,
) -> AppResult<session_history::SessionListItem> {
    db.with_tx(|tx| {
        session_history::add_manual(
            tx,
            &game_id,
            &started_at,
            duration_seconds,
            local_tz_offset_minutes(),
        )
    })
}

/// 删除会话并回写累计值（ADR-31）。不支持改时长（ADR-34）。
#[tauri::command]
pub fn delete_session(
    db: State<'_, Db>,
    session_id: String,
) -> AppResult<session_history::DeleteSessionResult> {
    db.with_tx(|tx| session_history::delete_session(tx, &session_id, local_tz_offset_minutes()))
}

/// 时间线 / 单游戏明细共用的分页查询（ADR-26 / 28 / 29）。
#[tauri::command]
pub fn list_sessions(
    db: State<'_, Db>,
    range: String,
    game_id: Option<String>,
    before: Option<String>,
    limit: Option<i32>,
) -> AppResult<session_history::SessionPage> {
    let parsed = crate::database::stats::StatsRange::parse(&range)
        .ok_or_else(|| AppError::invalid_argument("不支持的统计区间"))?;
    let tz = local_tz_offset_minutes();
    db.with_conn(|conn| {
        session_history::list_sessions(
            conn,
            parsed,
            game_id.as_deref(),
            before.as_deref(),
            limit.unwrap_or(crate::database::sessions::LIST_LIMIT_DEFAULT as i32),
            tz,
        )
    })
}

/// 本地时区偏移（分钟）。
fn local_tz_offset_minutes() -> i32 {
    chrono::Local::now().offset().local_minus_utc() / 60
}
