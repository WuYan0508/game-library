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
