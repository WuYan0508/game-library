//! 导出迁移包的 Tauri 命令（阶段 C；导入命令在阶段 D/E 追加）。

use tauri::{AppHandle, State};

use crate::commands::app_data_dir;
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
    overwrite: Option<bool>,
) -> AppResult<export_import::ExportResult> {
    let data_dir = crate::commands::app_data_dir(&app)?;
    export_import::export_library(
        &db,
        &data_dir,
        std::path::Path::new(&save_path),
        overwrite.unwrap_or(false),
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

/// 用户对单款游戏的导入决策（提交参数）。
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActionChoiceDto {
    pub entry_id: String,
    pub action: String,
    pub merge_target: Option<String>,
}

/// 提交导入：按决策写入正式数据库与资源（资源先行、失败回滚）。
#[tauri::command]
pub fn commit_library_import(
    app: AppHandle,
    db: State<'_, Db>,
    task_id: String,
    actions: Option<Vec<ActionChoiceDto>>,
) -> AppResult<export_import::ImportResult> {
    let data_dir = app_data_dir(&app)?;
    let choices: Option<Vec<export_import::ActionChoice>> = actions.map(|list| {
        list.into_iter()
            .map(|choice| export_import::ActionChoice {
                entry_id: choice.entry_id,
                action: choice.action,
                merge_target: choice.merge_target,
            })
            .collect()
    });
    export_import::commit_library_import(&db, &data_dir, &task_id, choices.as_deref(), Some(&app))
}
