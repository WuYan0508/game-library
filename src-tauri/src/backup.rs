//! 自动备份与恢复 —— 备份侧实现（阶段 C）。
//!
//! 设计契约见 `docs/backup-restore-design.md`（阶段 B 定稿）：
//! - 快照：`VACUUM INTO`（bundled SQLite 3.53.2），在 DB Mutex 内执行，实测毫秒级；
//! - 资源：只复制 `games::all_asset_paths` 引用且位于 `covers/` / `icons/` 的文件；
//! - manifest：校验通过后原子提交；SHA-256 + 大小逐项记录；
//! - 轮换：只统计 `auto` / `manual` 的 `verified` 备份，`pre_restore` 永不自动清理；
//! - 调度：唯一判定「上次成功备份的本地日期 ≠ 今天（本地）」；
//!   启动后 60s 首查（无时刻下限），运行中每 5 分钟轮询但仅在本日 02:00 后触发；
//! - 同一时刻只允许一个备份任务（进程内互斥）。

use std::path::{Path, PathBuf};

use chrono::{
    DateTime, Duration as ChronoDuration, FixedOffset, NaiveDate, NaiveTime, SecondsFormat, Utc,
};
use rusqlite::params;
use serde::Serialize;
use sha2::{Digest, Sha256};

use tauri::{Emitter, Manager};

use crate::database::{Db, games};
use crate::error::{AppError, AppResult};

/// 备份根目录名（位于 app_data_dir 下）。
pub const BACKUPS_DIR_NAME: &str = "backups";
/// manifest 格式版本；解析时其它值一律拒绝。
pub const MANIFEST_FORMAT_VERSION: i64 = 1;
/// 调度器轮询间隔（秒）。
const SCHEDULER_POLL_SECS: u64 = 300;
/// 启动后首次检查的延迟（秒）。
const SCHEDULER_START_DELAY_SECS: u64 = 60;
/// 上次成功备份时间文件（相对 backups/）。
const LAST_SUCCESS_FILE: &str = "last-success.json";
/// 备份设置文件（相对 backups/）。
const SETTINGS_FILE: &str = "settings.json";

/// 备份类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackupKind {
    Auto,
    Manual,
    PreRestore,
}

impl BackupKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Manual => "manual",
            Self::PreRestore => "pre_restore",
        }
    }

    fn from_str(value: &str) -> Option<Self> {
        match value {
            "auto" => Some(Self::Auto),
            "manual" => Some(Self::Manual),
            "pre_restore" => Some(Self::PreRestore),
            _ => None,
        }
    }
}

/// 备份条目信息（列表用）。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupInfo {
    /// 相对 `backups/` 的目录 id（如 `2026-12-15T033000Z` 或 `pre-restore/2026-…Z`）。
    pub id: String,
    pub kind: String,
    pub created_at: String,
    pub app_version: String,
    pub schema_version: i64,
    /// verified / warning / failed（failed = manifest 缺失或损坏）。
    pub status: String,
    pub database_size_bytes: u64,
    pub resources_size_bytes: u64,
    pub integrity: String,
}

/// 备份资源清单条目。
#[derive(Debug, Clone, Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AssetEntry {
    pub relative_path: String,
    pub size: u64,
    pub sha256: String,
}

/// manifest.json（写与读共用；读取时 format_version 不符即拒绝）。
#[derive(Debug, Clone, Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Manifest {
    pub format_version: i64,
    pub app_version: String,
    pub kind: String,
    pub created_at: String,
    pub database_schema_version: i64,
    pub database_integrity: String,
    pub foreign_key_check: String,
    pub assets: Vec<AssetEntry>,
    pub verified: bool,
}

/// 备份详情（含资源清单）。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupDetails {
    pub info: BackupInfo,
    pub manifest: Manifest,
}

/// 备份设置（持久化到 `backups/settings.json`）。
#[derive(Debug, Clone, Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct BackupSettings {
    pub auto_enabled: bool,
    pub keep_count: i64,
}

impl Default for BackupSettings {
    fn default() -> Self {
        Self {
            auto_enabled: true,
            keep_count: 14,
        }
    }
}

// ---------------------------------------------------------------------------
// 目录与命名
// ---------------------------------------------------------------------------

fn backups_dir(data_dir: &Path) -> PathBuf {
    data_dir.join(BACKUPS_DIR_NAME)
}

/// 备份条目 id 合法性：单段 `YYYY-MM-DDTHHmmssZ`，或 `pre-restore/<同格式>`。
/// 拒绝一切包含 `..`、绝对路径或其它段数的写法（防目录穿越）。
pub fn validate_backup_id(id: &str) -> bool {
    let segments: Vec<&str> = id.split('/').collect();
    let candidate = match segments.as_slice() {
        [one] => one,
        ["pre-restore", one] => one,
        _ => return false,
    };
    // 格式：YYYY-MM-DDTHHmmssZ（18 字节）
    let bytes = candidate.as_bytes();
    bytes.len() == 18
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && bytes[10] == b'T'
        && bytes[17] == b'Z'
        && (0..=3)
            .chain(5..=6)
            .chain(8..=9)
            .chain(11..=16)
            .all(|i| bytes[i].is_ascii_digit())
}

/// id → 目录路径（已做穿越防护）。
fn backup_dir_of(data_dir: &Path, id: &str) -> AppResult<PathBuf> {
    if !validate_backup_id(id) {
        return Err(AppError::invalid_argument("无效的备份标识"));
    }
    Ok(backups_dir(data_dir).join(id))
}

/// 当前时刻的 UTC 目录名（YYYY-MM-DDTHHmmssZ）。
fn utc_dir_name(now: DateTime<Utc>) -> String {
    now.format("%Y-%m-%dT%H%M%SZ").to_string()
}

// ---------------------------------------------------------------------------
// 哈希与快照校验
// ---------------------------------------------------------------------------

fn sha256_of_file(path: &Path) -> AppResult<(u64, String)> {
    let bytes = std::fs::read(path).map_err(|err| {
        AppError::internal("读取文件失败").with_detail(format!("{}: {err}", path.display()))
    })?;
    let mut hasher = Sha256::new();
    hasher.update(&bytes);
    Ok((bytes.len() as u64, format!("{:x}", hasher.finalize())))
}

/// 独立打开一个 SQLite 文件（用于校验快照，启用外键检查）。
fn sqlite3_connect(path: &Path) -> AppResult<rusqlite::Connection> {
    let conn = rusqlite::Connection::open(path)
        .map_err(|err| AppError::database("打开快照失败").with_detail(err.to_string()))?;
    conn.execute_batch("PRAGMA foreign_keys = ON;")
        .map_err(|err| AppError::database("配置快照连接失败").with_detail(err.to_string()))?;
    Ok(conn)
}

/// 校验快照库：integrity_check = ok 且 foreign_key_check 无行。
fn verify_snapshot(snapshot_path: &Path) -> AppResult<(String, String)> {
    let conn = sqlite3_connect(snapshot_path)?;
    let integrity: String = conn
        .query_row("PRAGMA integrity_check", [], |row| row.get(0))
        .map_err(|err| AppError::database("完整性检查失败").with_detail(err.to_string()))?;
    if integrity != "ok" {
        return Err(AppError::database(format!(
            "快照完整性检查未通过：{integrity}"
        )));
    }
    let violations = conn
        .prepare("PRAGMA foreign_key_check")
        .map_err(|err| AppError::database("外键检查失败").with_detail(err.to_string()))?
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(|err| AppError::database("外键检查失败").with_detail(err.to_string()))?
        .count();
    let fk = if violations == 0 {
        "ok".to_string()
    } else {
        format!("{violations} 处外键违规")
    };
    Ok((integrity, fk))
}

// ---------------------------------------------------------------------------
// 备份任务锁（进程内互斥：同一时刻只允许一个备份 / 恢复任务）
// ---------------------------------------------------------------------------

static BACKUP_TASK_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn acquire_task_lock() -> AppResult<std::sync::MutexGuard<'static, ()>> {
    BACKUP_TASK_LOCK
        .lock()
        .map_err(|_| AppError::database("备份任务锁已被污染"))
}

// ---------------------------------------------------------------------------
// 资源复制
// ---------------------------------------------------------------------------

/// 校验 manifest / 引用清单中的资源相对路径：必须形如 `covers/…` 或 `icons/…`，
/// 拒绝绝对路径、`..` 与目录逃逸。
fn validate_asset_relative_path(relative: &str) -> bool {
    (relative.starts_with("covers/") || relative.starts_with("icons/"))
        && !relative.contains('\\')
        && !relative.contains("..")
        && !Path::new(relative).is_absolute()
        && relative
            .strip_prefix("covers/")
            .or_else(|| relative.strip_prefix("icons/"))
            .is_some_and(|rest| !rest.is_empty() && !rest.contains('/') && !rest.contains(".."))
}

/// 复制 DB 引用的资源到备份临时目录 `resources/`，返回清单（大小 + SHA-256）。
///
/// 引用清单来自 `games::all_asset_paths`；缺失或无法复制的资源记入 warnings，
/// 并把备份标为不完整（verified = false，不可恢复）。
fn copy_referenced_assets(
    referenced: &[String],
    data_dir: &Path,
    temp_dir: &Path,
) -> AppResult<(Vec<AssetEntry>, Vec<String>)> {
    let mut assets = Vec::new();
    let mut warnings = Vec::new();
    let resources_root = temp_dir.join("resources");

    for relative in referenced {
        if !validate_asset_relative_path(relative) {
            warnings.push(format!("引用路径不合法，已跳过：{relative}"));
            continue;
        }
        let source = data_dir.join(relative);
        if !source.is_file() {
            warnings.push(format!("引用的资源缺失：{relative}"));
            continue;
        }
        let target = resources_root.join(relative);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(|err| {
                AppError::database("创建资源目录失败").with_detail(err.to_string())
            })?;
        }
        std::fs::copy(&source, &target).map_err(|err| {
            AppError::database("复制资源失败").with_detail(format!("{}: {err}", relative))
        })?;
        let (size, sha) = sha256_of_file(&target)?;
        assets.push(AssetEntry {
            relative_path: relative.clone(),
            size,
            sha256: sha,
        });
    }
    Ok((assets, warnings))
}

/// 读回快照/清单后校验资源完整性：大小与哈希逐项比对（恢复前置也用此函数）。
pub fn verify_assets_against_manifest(
    backup_dir: &Path,
    manifest: &Manifest,
) -> AppResult<Result<(), String>> {
    for asset in &manifest.assets {
        if !validate_asset_relative_path(&asset.relative_path) {
            return Ok(Err(format!(
                "清单中的资源路径不合法：{}",
                asset.relative_path
            )));
        }
        let path = backup_dir.join("resources").join(&asset.relative_path);
        let Ok((size, sha)) = sha256_of_file(&path) else {
            return Ok(Err(format!("备份中的资源缺失：{}", asset.relative_path)));
        };
        if size != asset.size || sha != asset.sha256 {
            return Ok(Err(format!(
                "资源校验失败（大小或哈希不一致）：{}",
                asset.relative_path
            )));
        }
    }
    Ok(Ok(()))
}

// ---------------------------------------------------------------------------
// manifest 读写
// ---------------------------------------------------------------------------

fn read_manifest(backup_dir: &Path) -> AppResult<Manifest> {
    let path = backup_dir.join("manifest.json");
    let raw = std::fs::read_to_string(&path)
        .map_err(|_| AppError::not_found("找不到该备份的清单文件"))?;
    let manifest: Manifest = serde_json::from_str(&raw).map_err(|err| {
        AppError::invalid_argument("清单文件格式异常").with_detail(err.to_string())
    })?;
    if manifest.format_version != MANIFEST_FORMAT_VERSION {
        return Err(AppError::invalid_argument(format!(
            "清单格式版本不受支持（{}，当前支持 {}）",
            manifest.format_version, MANIFEST_FORMAT_VERSION
        )));
    }
    Ok(manifest)
}

// ---------------------------------------------------------------------------
// 创建备份
// ---------------------------------------------------------------------------

/// 创建一份备份（auto / manual / pre_restore 通用入口）。
///
/// 流程：临时目录 → 快照 → 校验 → 资源复制 → manifest → 原子提交 → 轮换。
/// 失败时清理临时目录，不留"看似成功"的备份。
#[allow(clippy::too_many_arguments)]
pub fn create_backup(
    db: &Db,
    data_dir: &Path,
    kind: BackupKind,
    app_version: &str,
    schema_version: i64,
    tz_offset_minutes: i32,
    app: Option<&tauri::AppHandle>,
) -> AppResult<BackupInfo> {
    let _task_guard = acquire_task_lock()?;

    let now = Utc::now();
    // 同一秒内可能连续创建（手动连点 / 恢复 + 补偿备份）：毫秒递增去重
    let mut dir_name = utc_dir_name(now);
    let mut seq = 0u32;
    let (temp_dir, final_dir, entry_id) = loop {
        let parent = match kind {
            BackupKind::PreRestore => backups_dir(data_dir).join("pre-restore"),
            _ => backups_dir(data_dir),
        };
        let temp_dir = parent.join(format!(".tmp-{dir_name}"));
        let final_dir = parent.join(&dir_name);
        if !final_dir.exists() && !temp_dir.exists() {
            let entry_id = match kind {
                BackupKind::PreRestore => format!("pre-restore/{dir_name}"),
                _ => dir_name.clone(),
            };
            break (temp_dir, final_dir, entry_id);
        }
        seq += 1;
        dir_name = utc_dir_name(now + ChronoDuration::milliseconds(i64::from(seq)));
    };

    std::fs::create_dir_all(&temp_dir)
        .map_err(|err| AppError::database("创建备份临时目录失败").with_detail(err.to_string()))?;

    let result = (|| -> AppResult<BackupInfo> {
        // 1) 数据库一致性快照（在 DB Mutex 内执行，与心跳 / 结算天然互斥）
        let snapshot_path = temp_dir.join(crate::DB_FILE_NAME);
        db.with_conn(|conn| {
            conn.execute("VACUUM INTO ?1", params![snapshot_path.to_string_lossy()])
                .map_err(|err| {
                    AppError::database("生成数据库快照失败").with_detail(err.to_string())
                })?;
            Ok(())
        })?;

        // 2) 快照校验：integrity_check 必须 ok；foreign_key_check 必须 0 行
        let (integrity, foreign_key_check) = verify_snapshot(&snapshot_path)?;

        // 3) 资源复制（引用清单取自快照前的 DB；两者之间有新游戏导入时，
        //    新资源不在清单里 —— 下一次备份会补上，属可接受的最终一致）
        let referenced = db.with_conn(|conn| games::all_asset_paths(conn))?;
        let (assets, warnings) = copy_referenced_assets(&referenced, data_dir, &temp_dir)?;

        // 4) manifest（资源缺失 → verified = false，不可恢复，但 DB 仍被备份）
        let created_at = now.to_rfc3339_opts(SecondsFormat::Millis, true);
        let verified = warnings.is_empty();
        let manifest = Manifest {
            format_version: MANIFEST_FORMAT_VERSION,
            app_version: app_version.to_string(),
            kind: kind.as_str().to_string(),
            created_at: created_at.clone(),
            database_schema_version: schema_version,
            database_integrity: integrity.clone(),
            foreign_key_check: foreign_key_check.clone(),
            assets,
            verified,
        };
        let manifest_path = temp_dir.join("manifest.json");
        std::fs::write(
            &manifest_path,
            serde_json::to_string_pretty(&manifest).map_err(|err| {
                AppError::database("序列化 manifest 失败").with_detail(err.to_string())
            })?,
        )
        .map_err(|err| AppError::database("写入 manifest 失败").with_detail(err.to_string()))?;

        // 5) 原子提交（同卷 rename）
        std::fs::rename(&temp_dir, &final_dir)
            .map_err(|err| AppError::database("提交备份目录失败").with_detail(err.to_string()))?;

        // 6) 更新「上次成功」+ 轮换（pre_restore 不参与轮换）
        update_last_success(data_dir, &created_at)?;
        if kind != BackupKind::PreRestore {
            if let Err(err) = apply_rotation(data_dir, kind) {
                log::warn!("备份轮换失败（不影响本次备份）：{}", err.message());
            }
        }

        let info = read_backup_info(&final_dir, &entry_id)?;
        emit_changed(app);
        if !warnings.is_empty() {
            for warning in &warnings {
                log::warn!("备份资源警告：{warning}");
            }
        }
        Ok(info)
    })();

    if result.is_err() {
        let _ = std::fs::remove_dir_all(&temp_dir);
    }
    result
}

// ---------------------------------------------------------------------------
// 列表 / 详情 / 删除
// ---------------------------------------------------------------------------

/// 目录大小（字节）。
fn dir_size(dir: &Path) -> u64 {
    walkdir_size(dir)
}

fn walkdir_size(dir: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut total = 0u64;
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            total += walkdir_size(&entry.path());
        } else if let Ok(meta) = entry.metadata() {
            total += meta.len();
        }
    }
    total
}

fn file_size(path: &Path) -> u64 {
    std::fs::metadata(path).map(|meta| meta.len()).unwrap_or(0)
}

/// 状态推导：manifest 缺失/损坏 → failed；verified → verified；否则 warning。
fn derive_status(manifest: Option<&Manifest>) -> &'static str {
    match manifest {
        None => "failed",
        Some(manifest) => {
            if manifest.verified {
                "verified"
            } else {
                "warning"
            }
        }
    }
}

fn read_backup_info(backup_dir: &Path, id: &str) -> AppResult<BackupInfo> {
    let manifest = read_manifest(backup_dir).ok();
    let status = derive_status(manifest.as_ref());
    Ok(BackupInfo {
        id: id.to_string(),
        kind: manifest
            .as_ref()
            .map_or("unknown", |m| m.kind.as_str())
            .to_string(),
        created_at: manifest
            .as_ref()
            .map_or(String::new(), |m| m.created_at.clone()),
        app_version: manifest
            .as_ref()
            .map_or(String::new(), |m| m.app_version.clone()),
        schema_version: manifest.as_ref().map_or(0, |m| m.database_schema_version),
        status: status.to_string(),
        database_size_bytes: file_size(&backup_dir.join(crate::DB_FILE_NAME)),
        resources_size_bytes: dir_size(&backup_dir.join("resources")),
        integrity: manifest
            .as_ref()
            .map_or(String::new(), |m| m.database_integrity.clone()),
    })
}

/// 列出全部备份（auto / manual / pre_restore），按创建时间倒序。
pub fn list_backups(data_dir: &Path) -> AppResult<Vec<BackupInfo>> {
    let root = backups_dir(data_dir);
    let mut infos = Vec::new();
    if !root.is_dir() {
        return Ok(infos);
    }
    for entry in std::fs::read_dir(&root)
        .map_err(|err| AppError::database("读取备份目录失败").with_detail(err.to_string()))?
        .flatten()
    {
        let path = entry.path();
        let name = match entry.file_name().into_string() {
            Ok(name) => name,
            Err(_) => continue,
        };
        if name.starts_with('.') {
            continue; // 临时目录 / 隐藏项
        }
        if path.is_file() {
            continue; // settings.json / last-success.json
        }
        if name == "pre-restore" {
            if let Ok(children) = std::fs::read_dir(&path) {
                for child in children.flatten() {
                    let child_name = match child.file_name().into_string() {
                        Ok(name) => name,
                        Err(_) => continue,
                    };
                    if child.path().is_dir() && validate_backup_id(&child_name) {
                        let id = format!("pre-restore/{child_name}");
                        if let Ok(info) = read_backup_info(&child.path(), &id) {
                            infos.push(info);
                        }
                    }
                }
            }
            continue;
        }
        if path.is_dir() && validate_backup_id(&name) {
            if let Ok(info) = read_backup_info(&path, &name) {
                infos.push(info);
            }
        }
    }
    infos.sort_by(|a, b| b.created_at.cmp(&a.created_at));
    Ok(infos)
}

/// 备份详情（manifest 全量 + 资源清单）。
pub fn get_backup_details(data_dir: &Path, id: &str) -> AppResult<BackupDetails> {
    let dir = backup_dir_of(data_dir, id)?;
    let manifest = read_manifest(&dir)?;
    let info = read_backup_info(&dir, id)?;
    Ok(BackupDetails { info, manifest })
}

/// 删除一份备份（含 pre-restore 条目；根目录自身不可删）。
pub fn delete_backup(data_dir: &Path, id: &str, app: Option<&tauri::AppHandle>) -> AppResult<()> {
    let dir = backup_dir_of(data_dir, id)?;
    if !dir.is_dir() {
        return Err(AppError::not_found("找不到该备份"));
    }
    std::fs::remove_dir_all(&dir)
        .map_err(|err| AppError::database("删除备份失败").with_detail(err.to_string()))?;
    emit_changed(app);
    Ok(())
}

// ---------------------------------------------------------------------------
// 上次成功时间 / 设置
// ---------------------------------------------------------------------------

/// 上次成功备份时间（UTC RFC3339；无文件 = 从未备份）。
fn read_last_success(data_dir: &Path) -> AppResult<Option<String>> {
    let path = backups_dir(data_dir).join(LAST_SUCCESS_FILE);
    if !path.is_file() {
        return Ok(None);
    }
    let raw = std::fs::read_to_string(&path)
        .map_err(|err| AppError::database("读取上次备份时间失败").with_detail(err.to_string()))?;
    let value: serde_json::Value = serde_json::from_str(&raw)
        .map_err(|err| AppError::database("上次备份时间格式异常").with_detail(err.to_string()))?;
    Ok(value
        .get("last_success_utc")
        .and_then(|v| v.as_str())
        .map(String::from))
}

fn update_last_success(data_dir: &Path, created_at_utc: &str) -> AppResult<()> {
    let dir = backups_dir(data_dir);
    std::fs::create_dir_all(&dir)
        .map_err(|err| AppError::database("创建备份目录失败").with_detail(err.to_string()))?;
    let payload = serde_json::json!({ "last_success_utc": created_at_utc });
    std::fs::write(
        dir.join(LAST_SUCCESS_FILE),
        serde_json::to_string_pretty(&payload)
            .map_err(|err| AppError::database("序列化失败").with_detail(err.to_string()))?,
    )
    .map_err(|err| AppError::database("写入上次备份时间失败").with_detail(err.to_string()))?;
    Ok(())
}

/// 读取备份设置；文件缺失返回默认值（自动开、保留 14）。
pub fn read_backup_settings(data_dir: &Path) -> BackupSettings {
    let path = backups_dir(data_dir).join(SETTINGS_FILE);
    std::fs::read_to_string(&path)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

/// 写备份设置。
pub fn write_backup_settings(data_dir: &Path, settings: &BackupSettings) -> AppResult<()> {
    let dir = backups_dir(data_dir);
    std::fs::create_dir_all(&dir)
        .map_err(|err| AppError::database("创建备份目录失败").with_detail(err.to_string()))?;
    std::fs::write(
        dir.join(SETTINGS_FILE),
        serde_json::to_string_pretty(settings)
            .map_err(|err| AppError::database("序列化设置失败").with_detail(err.to_string()))?,
    )
    .map_err(|err| AppError::database("写入备份设置失败").with_detail(err.to_string()))?;
    Ok(())
}

// ---------------------------------------------------------------------------
// 保留策略（轮换）
// ---------------------------------------------------------------------------

/// 轮换的纯函数内核：输入（id, kind, verified）列表，**顺序必须新 → 旧**
/// （`list_backups` 已保证）。只统计 auto / manual 的 verified 备份；
/// pre_restore 与未验证的备份不参与轮换、不被清理。返回应删除的 id 列表。
pub fn rotation_victims(entries: &[(String, String, bool)], keep_count: i64) -> Vec<String> {
    let keep = keep_count.max(0) as usize;
    entries
        .iter()
        .filter(|(_, kind, verified)| kind != "pre_restore" && *verified)
        .skip(keep)
        .map(|(id, _, _)| id.clone())
        .collect()
}

/// 对 `auto` / `manual` 备份应用保留策略（pre_restore 不参与）。
pub fn apply_rotation(data_dir: &Path, _kind: BackupKind) -> AppResult<()> {
    let settings = read_backup_settings(data_dir);
    let infos = list_backups(data_dir)?;
    let entries: Vec<(String, String, bool)> = infos
        .iter()
        .map(|info| {
            (
                info.id.clone(),
                info.kind.clone(),
                info.status == "verified",
            )
        })
        .collect();
    for id in rotation_victims(&entries, settings.keep_count) {
        log::info!("轮换清理旧备份：{id}");
        delete_backup(data_dir, &id, None)?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// 调度（唯一判定：上次成功备份的本地日期 ≠ 今天（本地））
// ---------------------------------------------------------------------------

/// 调度判定的纯函数。`last_success_utc` 缺失或无法解析时视为从未备份（返回 true）。
pub fn should_run_daily(
    last_success_utc: Option<&str>,
    today_local: NaiveDate,
    tz_offset_minutes: i32,
) -> bool {
    let Some(raw) = last_success_utc else {
        return true;
    };
    let tz = match FixedOffset::east_opt(tz_offset_minutes * 60) {
        Some(tz) => tz,
        None => return true,
    };
    match DateTime::parse_from_rfc3339(raw) {
        Ok(dt) => dt.with_timezone(&tz).date_naive() != today_local,
        Err(_) => true, // 脏数据视为从未备份
    }
}

/// 本日 02:00 之后才允许轮询触发（启动 60s 首查不受此限制）。
fn past_daily_check_time(now_local_time: NaiveTime) -> bool {
    let daily = NaiveTime::from_hms_opt(2, 0, 0).expect("02:00 合法");
    now_local_time >= daily
}

/// 调度器执行一次判定（供 lib.rs 的调度线程调用）。
/// `startup_phase = true` 表示是启动 60s 首查（不受 02:00 下限限制）。
pub fn run_scheduled_check(app: &tauri::AppHandle, startup_phase: bool) {
    let data_dir = match crate::commands::app_data_dir(app) {
        Ok(dir) => dir,
        Err(err) => {
            log::warn!("自动备份：无法定位数据目录（{}）", err.message());
            return;
        }
    };
    let settings = read_backup_settings(&data_dir);
    if !settings.auto_enabled {
        return;
    }
    let tz = chrono::Local::now().offset().local_minus_utc() / 60;
    let now_local = chrono::Local::now();
    let today = now_local.date_naive();
    if !startup_phase && !past_daily_check_time(now_local.time()) {
        return;
    }
    let last = read_last_success(&data_dir).ok().flatten();
    if !should_run_daily(last.as_deref(), today, tz) {
        return;
    }
    let app_version = app.package_info().version.to_string();
    match create_backup(
        &app.state::<Db>(),
        &data_dir,
        BackupKind::Auto,
        &app_version,
        i64::from(crate::database::CURRENT_SCHEMA_VERSION),
        tz,
        Some(app),
    ) {
        Ok(info) => log::info!("自动备份完成：{}（{}）", info.id, info.status),
        Err(err) => log::warn!("自动备份失败（不影响使用）：{}", err.message()),
    }
}

/// 启动调度线程：60s 首查 + 每 5 分钟轮询（02:00 后触发当日未完成的备份）。
pub fn start_scheduler(app: tauri::AppHandle) {
    std::thread::spawn(move || {
        std::thread::sleep(
            ChronoDuration::seconds(SCHEDULER_START_DELAY_SECS as i64)
                .to_std()
                .unwrap_or_default(),
        );
        run_scheduled_check(&app, true);
        loop {
            std::thread::sleep(
                ChronoDuration::seconds(SCHEDULER_POLL_SECS as i64)
                    .to_std()
                    .unwrap_or_default(),
            );
            run_scheduled_check(&app, false);
        }
    });
}

// ---------------------------------------------------------------------------
// 事件
// ---------------------------------------------------------------------------

fn emit_changed(app: Option<&tauri::AppHandle>) {
    if let Some(app) = app {
        if let Err(err) = app.emit("backup://changed", ()) {
            log::warn!("发送备份变更事件失败：{err}");
        }
    }
}

// ---------------------------------------------------------------------------
// 测试
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database::games::InsertGame;
    use crate::database::models::SourceType;
    use crate::database::sessions;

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

    fn date(y: i32, m: u32, d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, d).expect("测试日期合法")
    }

    /// 调度判定：同日不重复、跨日触发、缺失视为从未、脏数据视为从未。
    #[test]
    fn daily_schedule_judgement() {
        // 同日 → 不重复
        assert!(!should_run_daily(
            Some("2026-12-15T03:30:00Z"),
            date(2026, 12, 15),
            480
        ));
        // 跨日 → 触发（本地 12-14 23:00 ≠ 今天 12-15）
        assert!(should_run_daily(
            Some("2026-12-14T15:00:00Z"),
            date(2026, 12, 15),
            480
        ));
        // 从未备份 → 触发
        assert!(should_run_daily(None, date(2026, 12, 15), 480));
        // 脏数据 → 触发
        assert!(should_run_daily(Some("garbage"), date(2026, 12, 15), 480));
        // 时区偏移影响归属：+480 下 12-14 16:00Z 是 12-15 00:00（本地）→ 同日
        assert!(!should_run_daily(
            Some("2026-12-14T16:00:00Z"),
            date(2026, 12, 15),
            480
        ));
        // 同一批数据换 -300 → 本地日期 12-14 → 跨日
        assert!(should_run_daily(
            Some("2026-12-14T16:00:00Z"),
            date(2026, 12, 15),
            -300
        ));
    }

    /// 备份 id 校验：合法 UTC 名通过；穿越 / 绝对路径 / 多段 / 乱格式拒绝。
    #[test]
    fn backup_id_validation_blocks_traversal() {
        assert!(validate_backup_id("2026-12-15T033000Z"));
        assert!(validate_backup_id("pre-restore/2026-12-15T033000Z"));
        assert!(!validate_backup_id("../evil"));
        assert!(!validate_backup_id("C:\\evil"));
        assert!(!validate_backup_id("pre-restore/../../evil"));
        assert!(!validate_backup_id("not-a-name"));
        assert!(!validate_backup_id("a/b/c"));
    }

    /// 资源路径校验：合法相对路径通过；绝对路径 / .. / 反斜杠拒绝。
    #[test]
    fn asset_path_validation() {
        assert!(validate_asset_relative_path("covers/abc.png"));
        assert!(validate_asset_relative_path("icons/xyz.ico"));
        assert!(!validate_asset_relative_path("covers/../icons/xyz.ico"));
        assert!(!validate_asset_relative_path("C:\\covers\\abc.png"));
        assert!(!validate_asset_relative_path("covers\\abc.png"));
        assert!(!validate_asset_relative_path("covers/"));
        assert!(!validate_asset_relative_path("covers/a/b.png"));
        assert!(!validate_asset_relative_path("games/abc.png"));
    }

    /// 轮换纯函数：7/14/30 保留；pre_restore 不参与；unverified 不参与。
    #[test]
    fn rotation_respects_kind_and_verified() {
        // 输入顺序必须为新 → 旧（list_backups 已保证）
        let mut entries = Vec::new();
        for i in (0..30u32).rev() {
            entries.push((
                format!("b{i:02}"),
                "auto".to_string(),
                true, // 全部 verified
            ));
        }
        entries.push(("pre-restore/x".to_string(), "pre_restore".to_string(), true));
        entries.push(("broken".to_string(), "auto".to_string(), false)); // 未验证

        // 保留 7：保留最新 7 个（b29..b23），删最旧 23 个（b22..b00）；pre_restore 与 broken 不动
        let victims = rotation_victims(&entries, 7);
        assert_eq!(victims.len(), 23);
        assert!(victims.iter().all(|id| {
            let n: u32 = id[1..3].parse().expect("id 形如 bNN");
            n < 23
        }));
        assert!(!victims.iter().any(|id| id == "b29"));
        assert!(!victims.iter().any(|id| id.starts_with("pre-restore")));
        assert!(!victims.iter().any(|id| id == "broken"));

        // 保留 30：全部保留
        assert!(rotation_victims(&entries, 30).is_empty());
        // 保留 0：全部 verified 都删
        assert_eq!(rotation_victims(&entries, 0).len(), 30);
    }

    /// 端到端：创建备份 → manifest / 快照 / 资源正确 → 轮换触发 → pre_restore 不参与。
    #[test]
    fn create_backup_end_to_end_and_rotation() {
        let db = Db::open_in_memory().expect("内存库");
        let data_dir =
            std::env::temp_dir().join(format!("gamelibrary-audit-{}", sessions::new_id()));
        std::fs::create_dir_all(data_dir.join("covers")).expect("建 covers");
        std::fs::create_dir_all(data_dir.join("icons")).expect("建 icons");
        std::fs::write(data_dir.join("covers").join("c1.png"), b"fake-cover-bytes")
            .expect("写封面");
        std::fs::write(data_dir.join("icons").join("i1.png"), b"fake-icon-bytes").expect("写图标");

        let game = db
            .with_conn(|conn| games::insert(conn, &sample("备份目标", "C:\\g.exe")))
            .expect("插入游戏");
        // 给游戏绑定刚才的两个资源（引用清单会带上它们）
        db.with_conn(|conn| {
            conn.execute(
                "UPDATE games SET cover_path = 'covers/c1.png', icon_path = 'icons/i1.png' WHERE id = ?1",
                params![game.id],
            )
            .expect("绑定资源");
            Ok(())
        })
        .expect("更新失败");

        let info = create_backup(&db, &data_dir, BackupKind::Manual, "2.4.0", 3, 480, None)
            .expect("备份应成功");
        assert_eq!(info.status, "verified");
        assert_eq!(info.kind, "manual");
        assert_eq!(info.schema_version, 3);

        let dir = backup_dir_of(&data_dir, &info.id).expect("备份目录");
        let manifest = read_manifest(&dir).expect("manifest");
        assert_eq!(manifest.assets.len(), 2); // cover + icon
        assert_eq!(manifest.database_integrity, "ok");
        assert_eq!(manifest.foreign_key_check, "ok");
        // 快照内容与主库一致
        let snap = sqlite3_connect(&dir.join(crate::DB_FILE_NAME)).expect("打开快照");
        let snap_games: i64 = snap
            .query_row("SELECT COUNT(*) FROM games", [], |row| row.get(0))
            .expect("计数");
        drop(snap); // 显式关闭：Windows 下打开的文件会锁住目录，阻塞轮换删除
        assert_eq!(snap_games, 1);
        // 资源校验
        assert!(
            verify_assets_against_manifest(&dir, &manifest)
                .expect("校验执行")
                .is_ok()
        );

        // 多做几份触发轮换（keep_count = 3）
        write_backup_settings(
            &data_dir,
            &BackupSettings {
                auto_enabled: true,
                keep_count: 3,
            },
        );
        for _ in 0..4 {
            create_backup(&db, &data_dir, BackupKind::Manual, "2.4.0", 3, 480, None)
                .expect("再次备份");
        }
        let infos = list_backups(&data_dir).expect("列表");
        let manuals: Vec<_> = infos.iter().filter(|i| i.kind == "manual").collect();
        assert_eq!(manuals.len(), 3); // 轮换后只留 3 份

        // pre_restore 不参与轮换：建 5 份 pre_restore，全部保留
        for _ in 0..5 {
            create_backup(
                &db,
                &data_dir,
                BackupKind::PreRestore,
                "2.4.0",
                3,
                480,
                None,
            )
            .expect("恢复前备份");
        }
        let infos = list_backups(&data_dir).expect("列表");
        assert_eq!(infos.iter().filter(|i| i.kind == "pre_restore").count(), 5);

        // 删除一份
        let target = infos[0].id.clone();
        delete_backup(&data_dir, &target, None).expect("删除应成功");
        assert!(
            list_backups(&data_dir)
                .expect("列表")
                .iter()
                .all(|i| i.id != target)
        );

        // 清理测试目录
        let _ = std::fs::remove_dir_all(&data_dir);
    }

    /// 引用资源缺失 → 备份标为 warning（verified = false）。
    #[test]
    fn missing_asset_marks_backup_warning() {
        let db = Db::open_in_memory().expect("内存库");
        let data_dir =
            std::env::temp_dir().join(format!("gamelibrary-missing-{}", sessions::new_id()));
        std::fs::create_dir_all(&data_dir).expect("建数据目录");
        let game = db
            .with_conn(|conn| games::insert(conn, &sample("缺资源目标", "C:\\g.exe")))
            .expect("插入游戏");
        db.with_conn(|conn| {
            conn.execute(
                "UPDATE games SET cover_path = 'covers/ghost.png' WHERE id = ?1",
                params![game.id],
            )
            .expect("绑定不存在的资源");
            Ok(())
        })
        .expect("更新失败");

        let info = create_backup(&db, &data_dir, BackupKind::Manual, "2.4.0", 3, 480, None)
            .expect("备份仍应成功提交");
        assert_eq!(info.status, "warning"); // 资源缺失 → warning（不可恢复）

        let dir = backup_dir_of(&data_dir, &info.id).expect("目录");
        let manifest = read_manifest(&dir).expect("manifest");
        assert!(!manifest.verified);
        let _ = std::fs::remove_dir_all(&data_dir);
    }
}
