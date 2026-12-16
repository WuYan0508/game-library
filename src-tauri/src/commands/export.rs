//! 导出迁移包的 Tauri 命令（阶段 C；导入命令在阶段 D/E 追加）。

use tauri::{AppHandle, State};

use crate::database::Db;
use crate::error::AppResult;
use crate::export_import;

fn app_version_of(app: &AppHandle) -> String {
    app.package_info().version.to_string()
}

/// 导出游戏库为 `.gamelibrary` 迁移包（目标已存在则拒绝）。
#[tauri::command]
pub fn export_library(
    app: AppHandle,
    db: State<'_, Db>,
    save_path: String,
) -> AppResult<export_import::ExportResult> {
    let data_dir = crate::commands::app_data_dir(&app)?;
    export_import::export_library(
        &db,
        &data_dir,
        std::path::Path::new(&save_path),
        &app_version_of(&app),
        i64::from(crate::database::CURRENT_SCHEMA_VERSION),
        Some(&app),
    )
}

/// 解析迁移包：安全解包 → 校验 → 路径状态 → 重复匹配（不写正式数据库）。
#[tauri::command]
pub fn inspect_import_package(
    app: AppHandle,
    db: State<'_, Db>,
    path: String,
) -> AppResult<export_import::ImportTaskHandle> {
    let _ = app;
    export_import::inspect_import_package(&db, std::path::Path::new(&path))
}

/// 取消导入任务（清理临时目录）。
#[tauri::command]
pub fn cancel_library_import(task_id: String) -> AppResult<()> {
    export_import::cancel_library_import(&task_id)
}

/// 单款重定位：以新路径更新任务内条目（不写正式数据库）。
#[tauri::command]
pub fn relocate_import_game(
    app: AppHandle,
    db: State<'_, Db>,
    task_id: String,
    entry_id: String,
    new_path: String,
) -> AppResult<export_import::PreviewGame> {
    let _ = app;
    export_import::relocate_import_game(&db, &task_id, &entry_id, &new_path)
}
