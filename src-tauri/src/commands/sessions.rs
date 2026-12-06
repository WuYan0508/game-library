//! 启动与会话命令（对应 docs/architecture.md §7.1「启动与会话」）。

use serde::Serialize;
use tauri::State;

use crate::database::Db;
use crate::database::games;
use crate::database::session_edit;
use crate::error::AppResult;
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
) -> AppResult<session_edit::GameSessionDto> {
    db.with_tx(|tx| session_edit::add_manual(tx, &game_id, &started_at, duration_seconds))
}

/// 改写会话时长（ADR-26）。
#[tauri::command]
pub fn update_session_duration(
    db: State<'_, Db>,
    session_id: String,
    duration_seconds: i64,
) -> AppResult<session_edit::GameSessionDto> {
    db.with_tx(|tx| session_edit::update_duration(tx, &session_id, duration_seconds))
}

/// 删除会话并回写累计值（ADR-26）。
#[tauri::command]
pub fn delete_session(
    db: State<'_, Db>,
    session_id: String,
) -> AppResult<session_edit::DeleteSessionResult> {
    db.with_tx(|tx| session_edit::delete_session(tx, &session_id))
}
