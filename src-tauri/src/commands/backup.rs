//! 备份与恢复的 Tauri 命令（阶段 C 后端 + 阶段 D/E 扩展）。

use serde::Serialize;
use tauri::{AppHandle, State};

use crate::backup;
use crate::database::Db;
use crate::error::{AppError, AppResult};
use crate::tracker::session::SessionManager;

fn local_tz_offset_minutes() -> i32 {
    chrono::Local::now().offset().local_minus_utc() / 60
}

fn app_version_of(app: &AppHandle) -> String {
    app.package_info().version.to_string()
}

/// 手动立即备份。
#[tauri::command]
pub fn create_backup(app: AppHandle, db: State<'_, Db>) -> AppResult<backup::BackupInfo> {
    let data_dir = app_data_dir(&app)?;
    backup::create_backup(
        &db,
        &data_dir,
        backup::BackupKind::Manual,
        &app_version_of(&app),
        i64::from(crate::database::CURRENT_SCHEMA_VERSION),
        local_tz_offset_minutes(),
        Some(&app),
    )
}

/// 列出全部备份。
#[tauri::command]
pub fn list_backups(app: AppHandle) -> AppResult<Vec<backup::BackupInfo>> {
    backup::list_backups(&app_data_dir(&app)?)
}

/// 备份详情（含 manifest 与资源清单）。
#[tauri::command]
pub fn get_backup_details(app: AppHandle, id: String) -> AppResult<backup::BackupDetails> {
    backup::get_backup_details(&app_data_dir(&app)?, &id)
}

/// 删除一份备份。
#[tauri::command]
pub fn delete_backup(app: AppHandle, id: String) -> AppResult<()> {
    backup::delete_backup(&app_data_dir(&app)?, &id, Some(&app))
}

/// 读取备份设置。
#[tauri::command]
pub fn get_backup_settings(app: AppHandle) -> AppResult<backup::BackupSettings> {
    Ok(backup::read_backup_settings(&app_data_dir(&app)?))
}

/// 更新备份设置（保留份数白名单：7 / 14 / 30）。
#[tauri::command]
pub fn update_backup_settings(
    app: AppHandle,
    auto_enabled: bool,
    keep_count: i64,
) -> AppResult<()> {
    if !matches!(keep_count, 7 | 14 | 30) {
        return Err(AppError::invalid_argument("保留份数只支持 7 / 14 / 30"));
    }
    let data_dir = app_data_dir(&app)?;
    backup::write_backup_settings(
        &data_dir,
        &backup::BackupSettings {
            auto_enabled,
            keep_count,
        },
    )
}

/// 在资源管理器中打开备份目录。
#[tauri::command]
pub fn open_backup_dir(app: AppHandle) -> AppResult<String> {
    use crate::backup::BACKUPS_DIR_NAME;
    let dir = app_data_dir(&app)?.join(BACKUPS_DIR_NAME);
    std::fs::create_dir_all(&dir).map_err(|err| {
        AppError::internal("无法创建备份目录").with_detail(format!("{}: {err}", dir.display()))
    })?;
    // explorer 对「已打开的窗口」返回非零退出码，不视为失败
    let _ = std::process::Command::new("explorer").arg(&dir).spawn();
    Ok(dir.to_string_lossy().into_owned())
}

/// `app_data_dir` 从 commands::mod 导入（与现有命令一致）。
use crate::commands::app_data_dir;

/// 恢复指定备份（活动会话互斥、恢复前安全备份、失败回滚）。
#[tauri::command]
pub fn restore_backup(
    app: AppHandle,
    db: State<'_, Db>,
    sessions: State<'_, SessionManager>,
    id: String,
) -> AppResult<backup::RestoreResult> {
    let has_active = !sessions.active_sessions().is_empty();
    backup::restore_backup(
        &db,
        &app_data_dir(&app)?,
        has_active,
        &id,
        &app_version_of(&app),
        i64::from(crate::database::CURRENT_SCHEMA_VERSION),
        local_tz_offset_minutes(),
        Some(&app),
    )
}
