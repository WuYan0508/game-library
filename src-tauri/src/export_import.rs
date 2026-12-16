//! 游戏库跨机器迁移 —— 导出侧（阶段 C）。
//!
//! 设计契约见 `docs/library-export-import-design.md`（阶段 B 定稿）：
//! - 一致性：`VACUUM INTO` 临时快照 → 从快照读 games / sessions（同一逻辑快照）；
//! - `running` 会话排除；`total_play_seconds` 从已结算会话重算（不信任库内缓存）；
//! - 资源：只打包引用清单 ∩ 实际存在的文件，缺失记入 warnings；
//! - manifest：逐文件 SHA-256；打包后重开校验；失败清理临时目录。

use std::collections::{BTreeSet, HashMap};
use std::io::Write;
use std::path::{Path, PathBuf};

use chrono::{SecondsFormat, Utc};
use rusqlite::params;
use serde::Serialize;
use sha2::{Digest, Sha256};
use tauri::Emitter;

use crate::database::Db;
use crate::database::games;
use crate::database::sessions;
use crate::error::{AppError, AppResult};

/// manifest 格式标识（导入端逐一比对）。
pub const EXPORT_FORMAT: &str = "gamelibrary-export";
/// manifest 格式版本。
pub const EXPORT_FORMAT_VERSION: i64 = 1;

/// 导出任务锁（与备份互斥共享同一模式；独立实例，导出与备份可并存）。
static EXPORT_TASK_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn acquire_export_lock() -> AppResult<std::sync::MutexGuard<'static, ()>> {
    EXPORT_TASK_LOCK
        .lock()
        .map_err(|_| AppError::database("导出任务锁已被污染"))
}

/// 导出结果摘要。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportResult {
    pub games: usize,
    pub sessions: usize,
    pub assets: usize,
    pub warnings: Vec<String>,
    pub size_bytes: u64,
}

/// 导出的游戏条目（`data/games.json`）。
#[derive(Debug, Clone, Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportedGame {
    pub id: String,
    pub name: String,
    pub original_name: String,
    pub source_type: String,
    /// 源机路径（线索，导入端可重定位）。
    pub source_path: String,
    pub launch_path: String,
    pub launch_args: String,
    pub working_directory: Option<String>,
    /// assets/covers/ 内的文件名；无自定义封面则 null。
    pub cover_file: Option<String>,
    pub icon_file: Option<String>,
    pub cover_size: Option<u64>,
    pub cover_sha256: Option<String>,
    pub icon_size: Option<u64>,
    pub icon_sha256: Option<String>,
    pub is_launcher: bool,
    /// 重算值 = SUM(该游戏已结算会话 duration_seconds)。
    pub total_play_seconds: i64,
    pub last_played_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub sort_order: i64,
    pub sessions_count: i64,
}

/// 导出的会话条目（`data/sessions.json`）。
#[derive(Debug, Clone, Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportedSession {
    pub id: String,
    pub game_id: String,
    pub started_at: String,
    pub ended_at: Option<String>,
    pub duration_seconds: i64,
    pub tracked_seconds: i64,
    pub status: String,
    pub origin: String,
}

/// manifest.json（导出写入 / 导入读取）。
#[derive(Debug, Clone, Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExportManifest {
    format: String,
    format_version: i64,
    app_version: String,
    exported_at: String,
    contents: ExportContents,
    counts: ExportCounts,
    files: Vec<ExportFileEntry>,
}

#[derive(Debug, Clone, Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExportContents {
    games: bool,
    sessions: bool,
    settings: bool,
    assets: bool,
}

#[derive(Debug, Clone, Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExportCounts {
    games: usize,
    sessions: usize,
    assets: usize,
}

#[derive(Debug, Clone, Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExportFileEntry {
    path: String,
    size: u64,
    sha256: String,
}

fn sha256_of_file(path: &Path) -> AppResult<(u64, String)> {
    let bytes = std::fs::read(path).map_err(|err| {
        AppError::internal("读取文件失败").with_detail(format!("{}: {err}", path.display()))
    })?;
    let mut hasher = Sha256::new();
    hasher.update(&bytes);
    Ok((bytes.len() as u64, format!("{:x}", hasher.finalize())))
}

/// 校验资源相对路径（与备份模块同一规则）—— 由 `copy_assets` 内联实现，
/// 此函数保留给导入端（阶段 D）复用。
#[allow(dead_code)]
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

/// 从快照库读取游戏清单（含重算累计与资源文件名）。
fn read_exported_games(snapshot: &rusqlite::Connection) -> AppResult<Vec<ExportedGame>> {
    let mut stmt = snapshot
        .prepare(
            "SELECT g.id, g.name, g.original_name, g.source_type, g.source_path, g.launch_path, \
             g.launch_args, g.working_directory, g.cover_path, g.icon_path, g.is_launcher, \
             g.last_played_at, g.created_at, g.updated_at, g.sort_order, \
             (SELECT COALESCE(SUM(s.duration_seconds), 0) FROM play_sessions s \
               WHERE s.game_id = g.id AND s.status != 'running'), \
             (SELECT COUNT(*) FROM play_sessions s \
               WHERE s.game_id = g.id AND s.status != 'running') \
             FROM games g ORDER BY g.sort_order",
        )
        .map_err(|err| AppError::database("读取游戏清单失败").with_detail(err.to_string()))?;

    let rows = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, String>(6)?,
                row.get::<_, Option<String>>(7)?,
                row.get::<_, Option<String>>(8)?,
                row.get::<_, Option<String>>(9)?,
                row.get::<_, bool>(10)?,
                row.get::<_, Option<String>>(11)?,
                row.get::<_, String>(12)?,
                row.get::<_, String>(13)?,
                row.get::<_, i64>(14)?,
                row.get::<_, i64>(15)?,
                row.get::<_, i64>(16)?,
            ))
        })
        .map_err(|err| AppError::database("读取游戏清单失败").with_detail(err.to_string()))?;

    let mut out = Vec::new();
    for row in rows {
        let (
            id,
            name,
            original_name,
            source_type,
            source_path,
            launch_path,
            launch_args,
            working_directory,
            cover_path,
            icon_path,
            is_launcher,
            last_played_at,
            created_at,
            updated_at,
            sort_order,
            total,
            sessions_count,
        ) =
            row.map_err(|err| AppError::database("读取游戏清单失败").with_detail(err.to_string()))?;

        // cover_path / icon_path 形如 "covers/<uuid>.<ext>" → 包内文件名 = 去掉目录前缀
        let cover_file = cover_path
            .as_deref()
            .and_then(|p| p.strip_prefix("covers/"))
            .map(String::from);
        let icon_file = icon_path
            .as_deref()
            .and_then(|p| p.strip_prefix("icons/"))
            .map(String::from);

        out.push(ExportedGame {
            id,
            name,
            original_name,
            source_type,
            source_path,
            launch_path,
            launch_args,
            working_directory,
            cover_file,
            icon_file,
            cover_size: None,
            cover_sha256: None,
            icon_size: None,
            icon_sha256: None,
            is_launcher,
            total_play_seconds: total,
            last_played_at,
            created_at,
            updated_at,
            sort_order,
            sessions_count,
        });
    }
    Ok(out)
}

/// 从快照库读取会话清单（排除 running）。
fn read_exported_sessions(snapshot: &rusqlite::Connection) -> AppResult<Vec<ExportedSession>> {
    let mut stmt = snapshot
        .prepare(
            "SELECT id, game_id, started_at, ended_at, duration_seconds, tracked_seconds, \
             status, origin FROM play_sessions WHERE status != 'running' ORDER BY started_at",
        )
        .map_err(|err| AppError::database("读取会话清单失败").with_detail(err.to_string()))?;
    let rows = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, i64>(4)?,
                row.get::<_, i64>(5)?,
                row.get::<_, String>(6)?,
                row.get::<_, String>(7)?,
            ))
        })
        .map_err(|err| AppError::database("读取会话清单失败").with_detail(err.to_string()))?;

    let mut out = Vec::new();
    for row in rows {
        let (id, game_id, started_at, ended_at, duration, tracked, status, origin) =
            row.map_err(|err| AppError::database("读取会话清单失败").with_detail(err.to_string()))?;
        out.push(ExportedSession {
            id,
            game_id,
            started_at,
            ended_at,
            duration_seconds: duration,
            tracked_seconds: tracked,
            status,
            origin,
        });
    }
    Ok(out)
}

/// 复制引用资源到临时 assets 目录，并回填 games 条目的哈希与大小。
/// 缺失 / 不合法路径记入 warnings。
fn copy_assets(
    referenced: &[String],
    data_dir: &Path,
    temp_assets: &Path,
    entries: &mut [ExportedGame],
) -> AppResult<Vec<String>> {
    let mut warnings = Vec::new();
    let mut copied = BTreeSet::new();
    std::fs::create_dir_all(temp_assets.join("covers"))
        .map_err(|err| AppError::database("创建资源目录失败").with_detail(err.to_string()))?;
    std::fs::create_dir_all(temp_assets.join("icons"))
        .map_err(|err| AppError::database("创建资源目录失败").with_detail(err.to_string()))?;

    for relative in referenced {
        if !(relative.starts_with("covers/") || relative.starts_with("icons/"))
            || relative.contains("..")
            || relative.contains('\\')
        {
            warnings.push(format!("引用路径不合法，已跳过：{relative}"));
            continue;
        }
        let source = data_dir.join(relative);
        if !source.is_file() {
            warnings.push(format!("引用的资源缺失：{relative}"));
            continue;
        }
        let target = temp_assets.join(relative);
        std::fs::copy(&source, &target).map_err(|err| {
            AppError::database("复制资源失败").with_detail(format!("{}: {err}", relative))
        })?;
        copied.insert(relative.clone());
    }

    // 回填每个游戏条目的资源哈希（按 games.json 的 cover_file / icon_file）
    for game in entries.iter_mut() {
        if let Some(file) = &game.cover_file {
            let rel = format!("covers/{file}");
            if copied.contains(&rel) {
                let (size, sha) = sha256_of_file(&temp_assets.join(&rel))?;
                game.cover_size = Some(size);
                game.cover_sha256 = Some(sha);
            } else {
                warnings.push(format!("游戏「{}」的封面缺失：{rel}", game.name));
            }
        }
        if let Some(file) = &game.icon_file {
            let rel = format!("icons/{file}");
            if copied.contains(&rel) {
                let (size, sha) = sha256_of_file(&temp_assets.join(&rel))?;
                game.icon_size = Some(size);
                game.icon_sha256 = Some(sha);
            } else {
                warnings.push(format!("游戏「{}」的图标缺失：{rel}", game.name));
            }
        }
    }
    Ok(warnings)
}

/// 统计资源文件数（打包条目计数用）。
fn count_asset_files(temp_assets: &Path) -> usize {
    let mut count = 0usize;
    for sub in ["covers", "icons"] {
        let dir = temp_assets.join(sub);
        if let Ok(entries) = std::fs::read_dir(&dir) {
            count += entries.flatten().filter(|e| e.path().is_file()).count();
        }
    }
    count
}

/// 导出游戏库为 `.gamelibrary` 迁移包（阶段 C）。
///
/// 流程：临时目录 → VACUUM INTO 快照 → 从快照读数据（重算累计）→ 资源复制 →
/// JSON + manifest（逐文件哈希）→ 打包 → 重开校验 → 提交到 save_path。
/// 目标已存在 / 导出失败均返回错误；临时目录清理。
pub fn export_library(
    db: &Db,
    data_dir: &Path,
    save_path: &Path,
    overwrite: bool,
    app_version: &str,
    _schema_version: i64,
    app: Option<&tauri::AppHandle>,
) -> AppResult<ExportResult> {
    let _guard = acquire_export_lock()?;

    if save_path.exists() && !overwrite {
        return Err(AppError::invalid_argument(
            "目标文件已存在，请更换文件名或先删除",
        ));
    }

    let work_dir = std::env::temp_dir().join(format!("gamelibrary-export-{}", sessions::new_id()));
    std::fs::create_dir_all(&work_dir)
        .map_err(|err| AppError::database("创建导出临时目录失败").with_detail(err.to_string()))?;

    let result = (|| -> AppResult<ExportResult> {
        // 1) 一致性快照（DB Mutex 内，毫秒级）
        let snapshot_path = work_dir.join("snapshot.db");
        db.with_conn(|conn| {
            conn.execute("VACUUM INTO ?1", params![snapshot_path.to_string_lossy()])
                .map_err(|err| {
                    AppError::database("生成数据库快照失败").with_detail(err.to_string())
                })?;
            Ok(())
        })?;

        // 2) 从快照读数据（同一逻辑快照）
        let snapshot = rusqlite::Connection::open(&snapshot_path)
            .map_err(|err| AppError::database("打开快照失败").with_detail(err.to_string()))?;
        let mut entries = read_exported_games(&snapshot)?;
        let sessions = read_exported_sessions(&snapshot)?;
        let referenced = games::all_asset_paths(&snapshot)?;
        drop(snapshot);

        // 3) 资源复制 + 哈希回填
        let temp_assets = work_dir.join("assets");
        let warnings = copy_assets(&referenced, data_dir, &temp_assets, &mut entries)?;
        let assets_count = count_asset_files(&temp_assets);

        // 4) JSON + manifest
        let data_dir_path = work_dir.join("data");
        std::fs::create_dir_all(&data_dir_path).map_err(|err| {
            AppError::database("创建导出数据目录失败").with_detail(err.to_string())
        })?;
        let games_json = serde_json::to_string_pretty(&entries)
            .map_err(|err| AppError::database("序列化游戏清单失败").with_detail(err.to_string()))?;
        let sessions_json = serde_json::to_string_pretty(&sessions)
            .map_err(|err| AppError::database("序列化会话清单失败").with_detail(err.to_string()))?;
        std::fs::write(data_dir_path.join("games.json"), &games_json).map_err(|err| {
            AppError::database("写入 games.json 失败").with_detail(err.to_string())
        })?;
        std::fs::write(data_dir_path.join("sessions.json"), &sessions_json).map_err(|err| {
            AppError::database("写入 sessions.json 失败").with_detail(err.to_string())
        })?;

        let mut files = Vec::new();
        for (name, content) in [
            ("data/games.json", games_json.as_bytes()),
            ("data/sessions.json", sessions_json.as_bytes()),
        ] {
            let path = work_dir.join(name);
            std::fs::write(&path, content).map_err(|err| {
                AppError::database("写入导出数据失败").with_detail(err.to_string())
            })?;
            let (size, sha) = sha256_of_file(&path)?;
            files.push(ExportFileEntry {
                path: name.to_string(),
                size,
                sha256: sha,
            });
        }

        let manifest = ExportManifest {
            format: EXPORT_FORMAT.to_string(),
            format_version: EXPORT_FORMAT_VERSION,
            app_version: app_version.to_string(),
            exported_at: Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true),
            contents: ExportContents {
                games: true,
                sessions: true,
                settings: false,
                assets: true,
            },
            counts: ExportCounts {
                games: entries.len(),
                sessions: sessions.len(),
                assets: assets_count,
            },
            files,
        };
        let manifest_json = serde_json::to_string_pretty(&manifest).map_err(|err| {
            AppError::database("序列化 manifest 失败").with_detail(err.to_string())
        })?;
        std::fs::write(work_dir.join("manifest.json"), &manifest_json)
            .map_err(|err| AppError::database("写入 manifest 失败").with_detail(err.to_string()))?;

        // 5) 打包 ZIP
        let temp_zip = work_dir.join("package.zip");
        write_zip(&work_dir, &temp_zip)?;

        // 6) 重开校验：manifest.files 逐条哈希比对
        verify_zip_against_manifest(&temp_zip, &manifest)?;

        // 7) 提交（copy 跨卷安全；失败清理）
        std::fs::copy(&temp_zip, save_path).map_err(|err| {
            AppError::database("写入迁移包失败")
                .with_detail(format!("{}: {err}", save_path.display()))
        })?;

        let size_bytes = std::fs::metadata(save_path)
            .map(|meta| meta.len())
            .unwrap_or(0);
        Ok(ExportResult {
            games: entries.len(),
            sessions: sessions.len(),
            assets: assets_count,
            warnings,
            size_bytes,
        })
    })();

    let _ = std::fs::remove_dir_all(&work_dir);
    let _ = app; // 导出完成无需事件（保存位置由用户指定）
    result
}

/// 把 work_dir 的内容打包为 ZIP（条目：manifest.json / data/*.json / assets/**）。
fn write_zip(work_dir: &Path, target: &Path) -> AppResult<()> {
    let file = std::fs::File::create(target)
        .map_err(|err| AppError::database("创建迁移包失败").with_detail(err.to_string()))?;
    let mut zip = zip::ZipWriter::new(file);
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);

    let mut add_file = |name: &str, path: &Path| -> AppResult<()> {
        zip.start_file(name, options)
            .map_err(|err| AppError::database("写入迁移包条目失败").with_detail(err.to_string()))?;
        let bytes = std::fs::read(path)
            .map_err(|err| AppError::database("读取待打包文件失败").with_detail(err.to_string()))?;
        zip.write_all(&bytes)
            .map_err(|err| AppError::database("写入迁移包条目失败").with_detail(err.to_string()))?;
        Ok(())
    };

    add_file("manifest.json", &work_dir.join("manifest.json"))?;
    add_file("data/games.json", &work_dir.join("data").join("games.json"))?;
    add_file(
        "data/sessions.json",
        &work_dir.join("data").join("sessions.json"),
    )?;
    for sub in ["covers", "icons"] {
        let dir = work_dir.join("assets").join(sub);
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for entry in entries.flatten() {
                if entry.path().is_file() {
                    let file_name = entry.file_name().into_string().unwrap_or_default();
                    add_file(&format!("assets/{sub}/{file_name}"), &entry.path())?;
                }
            }
        }
    }
    zip.finish()
        .map_err(|err| AppError::database("完成迁移包失败").with_detail(err.to_string()))?;
    Ok(())
}

/// 重开迁移包，对 manifest.files 逐条校验哈希（导出自检；导入端复用同一规则）。
fn verify_zip_against_manifest(package: &Path, manifest: &ExportManifest) -> AppResult<()> {
    let file = std::fs::File::open(package)
        .map_err(|err| AppError::database("重开迁移包失败").with_detail(err.to_string()))?;
    let mut archive = zip::ZipArchive::new(file)
        .map_err(|err| AppError::database("解析迁移包失败").with_detail(err.to_string()))?;
    for entry in &manifest.files {
        let mut item = archive.by_name(&entry.path).map_err(|err| {
            AppError::invalid_argument(format!("迁移包缺少清单声明的文件：{}（{err}）", entry.path))
        })?;
        if item.size() != entry.size {
            return Err(AppError::invalid_argument(format!(
                "文件大小与清单不一致：{}",
                entry.path
            )));
        }
        let mut hasher = Sha256::new();
        std::io::copy(&mut item, &mut hasher)
            .map_err(|err| AppError::database("读取条目失败").with_detail(err.to_string()))?;
        if format!("{:x}", hasher.finalize()) != entry.sha256 {
            return Err(AppError::invalid_argument(format!(
                "文件哈希与清单不一致：{}",
                entry.path
            )));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// 导入：安全解包 / 校验 / 路径状态机 / 重复匹配（阶段 D，不写正式数据库）
// ---------------------------------------------------------------------------

/// ZIP 安全上限（阶段 B 定稿）。
#[derive(Debug, Clone, Copy)]
pub struct ZipLimits {
    pub max_entries: usize,
    pub max_file_size: u64,
    pub max_total_size: u64,
    pub max_ratio: u64,
}

impl Default for ZipLimits {
    fn default() -> Self {
        Self {
            max_entries: 512,
            max_file_size: 256 * 1024 * 1024,
            max_total_size: 1024 * 1024 * 1024,
            max_ratio: 200,
        }
    }
}

/// 包内允许的条目名前缀 / 全名。
fn is_allowed_entry_name(name: &str) -> bool {
    if name == "manifest.json" || name == "data/games.json" || name == "data/sessions.json" {
        return true;
    }
    // 资源：assets/covers|icons/<uuid>.<ext>
    let Some(rest) = name.strip_prefix("assets/") else {
        return false;
    };
    let Some((sub, file)) = rest.split_once('/') else {
        return false;
    };
    if sub != "covers" && sub != "icons" {
        return false;
    }
    // 文件名：单段、安全字符（应用落盘为 UUID 名；此处放宽为单段字母数字，仍无穿越风险）
    let Some((stem, ext)) = file.rsplit_once('.') else {
        return false;
    };
    let name_ok = !stem.is_empty()
        && !stem.starts_with('.')
        && stem
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'));
    matches!(ext, "png" | "jpg" | "jpeg" | "webp" | "ico") && name_ok
}

/// 解包前安全预检：逐条目核对路径 / 重复 / 大小 / 压缩比 / 总量。
fn preflight_zip(path: &Path, limits: &ZipLimits) -> AppResult<()> {
    let file = std::fs::File::open(path)
        .map_err(|err| AppError::invalid_argument("无法读取迁移包").with_detail(err.to_string()))?;
    let mut archive = zip::ZipArchive::new(file).map_err(|err| {
        AppError::invalid_argument("迁移包不是有效的 ZIP 容器").with_detail(err.to_string())
    })?;

    if archive.len() > limits.max_entries {
        return Err(AppError::invalid_argument(format!(
            "迁移包条目数超限（{} > {}）",
            archive.len(),
            limits.max_entries
        )));
    }

    let mut seen: HashMap<String, ()> = HashMap::new();
    let mut total = 0u64;
    for i in 0..archive.len() {
        let entry = archive.by_index_raw(i).map_err(|err| {
            AppError::invalid_argument("迁移包条目损坏").with_detail(err.to_string())
        })?;
        let name = entry.name().to_string();

        // 路径安全：拒绝绝对路径 / 盘符 / UNC / 反斜杠 / ..
        if name.starts_with('/')
            || name.contains('\\')
            || name.contains("..")
            || Path::new(&name).is_absolute()
            || name.contains(':')
        {
            return Err(AppError::invalid_argument(format!(
                "迁移包包含不安全的条目路径：{name}"
            )));
        }
        // 允许清单（含 UUID 资源名规则）
        if !is_allowed_entry_name(&name) {
            return Err(AppError::invalid_argument(format!(
                "迁移包包含清单之外的条目：{name}"
            )));
        }
        // 重复条目（含大小写折叠冲突）
        let folded = name.to_lowercase();
        if seen.insert(folded, ()).is_some() {
            return Err(AppError::invalid_argument(format!(
                "迁移包包含重复条目：{name}"
            )));
        }

        // 大小 / 压缩比
        let size = entry.size();
        if size > limits.max_file_size {
            return Err(AppError::invalid_argument(format!(
                "条目过大：{name}（{size} 字节）"
            )));
        }
        total += size;
        if total > limits.max_total_size {
            return Err(AppError::invalid_argument("迁移包总解压大小超限"));
        }
        let compressed = entry.compressed_size();
        if compressed > 0 && size / compressed.max(1) > limits.max_ratio {
            return Err(AppError::invalid_argument(format!(
                "条目压缩比超限（疑似压缩炸弹）：{name}"
            )));
        }
    }

    if !seen.contains_key("manifest.json") {
        return Err(AppError::invalid_argument("迁移包缺少 manifest.json"));
    }
    Ok(())
}

/// 导入任务（进程内）。manifest 与 sessions 保留在任务中，
/// 供阶段 E 的 commit（重算累计与放置内容）使用。
#[allow(dead_code)]
struct ImportTask {
    dir: PathBuf,
    manifest: ExportManifest,
    games: Vec<ExportedGame>,
    sessions: Vec<ExportedSession>,
    preview: Vec<PreviewState>,
}

/// 预览行的可变状态。
struct PreviewState {
    entry_id: String,
    path_status: &'static str,
    resolved_launch_path: Option<String>,
    matched_local_game_id: Option<String>,
    action: String,
}

static IMPORT_TASKS: std::sync::Mutex<Option<HashMap<String, ImportTask>>> =
    std::sync::Mutex::new(None);

fn with_tasks<T>(f: impl FnOnce(&mut HashMap<String, ImportTask>) -> AppResult<T>) -> AppResult<T> {
    let mut guard = IMPORT_TASKS
        .lock()
        .map_err(|_| AppError::database("导入任务表已被污染"))?;
    if guard.is_none() {
        *guard = Some(HashMap::new());
    }
    f(guard.as_mut().expect("任务表已初始化"))
}

/// 包摘要 + 预览行（inspect 返回）。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PackageSummary {
    pub format_version: i64,
    pub app_version: String,
    pub exported_at: String,
    pub games: usize,
    pub sessions: usize,
    pub assets: usize,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewGame {
    pub entry: ExportedGame,
    /// matched / needs_relocation / unverified
    pub path_status: String,
    pub resolved_launch_path: Option<String>,
    pub matched_local_game_id: Option<String>,
    pub sessions_count: i64,
    pub total_play_seconds: i64,
    /// new / merge / skip（默认 new）
    pub action: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportTaskHandle {
    pub task_id: String,
    pub summary: PackageSummary,
    pub games: Vec<PreviewGame>,
}

/// 解析迁移包：安全解包 → 校验 → 路径状态 → 重复匹配（不写正式数据库）。
pub fn inspect_import_package(db: &Db, package_path: &Path) -> AppResult<ImportTaskHandle> {
    let limits = ZipLimits::default();
    preflight_zip(package_path, &limits)?;

    let task_id = sessions::new_id();
    let dir = std::env::temp_dir().join(format!("gamelibrary-import-{task_id}"));
    std::fs::create_dir_all(&dir)
        .map_err(|err| AppError::database("创建解包目录失败").with_detail(err.to_string()))?;

    let unpack_result =
        (|| -> AppResult<(ExportManifest, Vec<ExportedGame>, Vec<ExportedSession>)> {
            let file = std::fs::File::open(package_path).map_err(|err| {
                AppError::invalid_argument("无法读取迁移包").with_detail(err.to_string())
            })?;
            let mut archive = zip::ZipArchive::new(file).map_err(|err| {
                AppError::invalid_argument("迁移包不是有效的 ZIP 容器").with_detail(err.to_string())
            })?;

            // 受控解包（只解允许的条目；再走一次大小核对，防 TOCTOU）
            for i in 0..archive.len() {
                let mut entry = archive.by_index(i).map_err(|err| {
                    AppError::invalid_argument("迁移包条目损坏").with_detail(err.to_string())
                })?;
                let name = entry.name().to_string();
                if !is_allowed_entry_name(&name) {
                    continue;
                }
                if entry.size() > limits.max_file_size {
                    return Err(AppError::invalid_argument(format!("条目过大：{name}")));
                }
                let target = dir.join(&name);
                if let Some(parent) = target.parent() {
                    std::fs::create_dir_all(parent).map_err(|err| {
                        AppError::database("创建解包目录失败").with_detail(err.to_string())
                    })?;
                }
                let mut out = std::fs::File::create(&target).map_err(|err| {
                    AppError::database("写入解包文件失败").with_detail(err.to_string())
                })?;
                std::io::copy(&mut entry, &mut out)
                    .map_err(|err| AppError::database("解包失败").with_detail(err.to_string()))?;
            }

            // manifest
            let manifest_path = dir.join("manifest.json");
            let raw = std::fs::read_to_string(&manifest_path)
                .map_err(|_| AppError::invalid_argument("迁移包缺少 manifest.json"))?;
            let manifest: ExportManifest = serde_json::from_str(&raw).map_err(|err| {
                AppError::invalid_argument("manifest 格式异常").with_detail(err.to_string())
            })?;
            if manifest.format != EXPORT_FORMAT || manifest.format_version != EXPORT_FORMAT_VERSION
            {
                return Err(AppError::invalid_argument(format!(
                    "迁移包格式不受支持（{} v{}）",
                    manifest.format, manifest.format_version
                )));
            }

            // data 文件哈希校验
            for file_entry in &manifest.files {
                let path = dir.join(&file_entry.path);
                let (size, sha) = sha256_of_file(&path)?;
                if size != file_entry.size || sha != file_entry.sha256 {
                    return Err(AppError::invalid_argument(format!(
                        "文件校验失败：{}",
                        file_entry.path
                    )));
                }
            }

            // data JSON
            let games_raw = std::fs::read_to_string(dir.join("data").join("games.json"))
                .map_err(|_| AppError::invalid_argument("迁移包缺少 games.json"))?;
            let games: Vec<ExportedGame> = serde_json::from_str(&games_raw).map_err(|err| {
                AppError::invalid_argument("games.json 格式异常").with_detail(err.to_string())
            })?;
            let sessions_raw = std::fs::read_to_string(dir.join("data").join("sessions.json"))
                .map_err(|_| AppError::invalid_argument("迁移包缺少 sessions.json"))?;
            let sessions: Vec<ExportedSession> =
                serde_json::from_str(&sessions_raw).map_err(|err| {
                    AppError::invalid_argument("sessions.json 格式异常")
                        .with_detail(err.to_string())
                })?;

            Ok((manifest, games, sessions))
        })();

    let (manifest, games, sessions) = match unpack_result {
        Ok(value) => value,
        Err(err) => {
            let _ = std::fs::remove_dir_all(&dir);
            return Err(err);
        }
    };

    // 本机 key 表（重复匹配用）
    let local_keys: HashMap<String, String> = db.with_conn(|conn| {
        let mut stmt = conn
            .prepare("SELECT id, launch_path_key FROM games")
            .map_err(|err| AppError::database("读取本机去重键失败").with_detail(err.to_string()))?;
        let rows = stmt
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(|err| AppError::database("读取本机去重键失败").with_detail(err.to_string()))?;
        Ok(rows.flatten().collect())
    })?;

    // 路径状态机 + 重复匹配
    let preview: Vec<PreviewState> = games
        .iter()
        .map(|game| {
            let exists = Path::new(&game.launch_path).is_file();
            let (status, resolved) = if exists {
                ("matched", Some(game.launch_path.clone()))
            } else {
                ("needs_relocation", None)
            };
            let key = games::normalize_launch_key(&game.launch_path, &game.launch_args);
            // key 匹配与路径状态解耦：路径在本机失效时 key 仍稳定（回退机制），也可能匹配到本机游戏
            let matched = local_keys
                .iter()
                .find(|(_, k)| k.as_str() == key.as_str())
                .map(|(id, _)| id.clone());
            PreviewState {
                entry_id: game.id.clone(),
                path_status: status,
                resolved_launch_path: resolved,
                matched_local_game_id: matched,
                action: "new".to_string(),
            }
        })
        .collect();

    let summary = PackageSummary {
        format_version: manifest.format_version,
        app_version: manifest.app_version.clone(),
        exported_at: manifest.exported_at.clone(),
        games: games.len(),
        sessions: sessions.len(),
        assets: manifest.counts.assets,
    };

    let handle_games: Vec<PreviewGame> = games
        .iter()
        .zip(preview.iter())
        .map(|(game, state)| PreviewGame {
            entry: game.clone(),
            path_status: state.path_status.to_string(),
            resolved_launch_path: state.resolved_launch_path.clone(),
            matched_local_game_id: state.matched_local_game_id.clone(),
            sessions_count: game.sessions_count,
            total_play_seconds: game.total_play_seconds,
            action: state.action.clone(),
        })
        .collect();

    with_tasks(|tasks| {
        tasks.insert(
            task_id.clone(),
            ImportTask {
                dir,
                manifest,
                games,
                sessions,
                preview,
            },
        );
        Ok(())
    })?;

    Ok(ImportTaskHandle {
        task_id,
        summary,
        games: handle_games,
    })
}

/// 取消导入任务：清理临时目录与任务记录（无正式数据残留）。
pub fn cancel_library_import(task_id: &str) -> AppResult<()> {
    with_tasks(|tasks| {
        if let Some(task) = tasks.remove(task_id) {
            let _ = std::fs::remove_dir_all(&task.dir);
            Ok(())
        } else {
            Err(AppError::not_found("找不到该导入任务"))
        }
    })
}

/// 单款重定位：以新路径更新任务内条目（不写正式数据库）。
/// 返回更新后的预览行。
pub fn relocate_import_game(
    db: &Db,
    task_id: &str,
    entry_id: &str,
    new_path: &str,
) -> AppResult<PreviewGame> {
    let path = Path::new(new_path);
    if !path.is_file() {
        return Err(AppError::invalid_argument("所选文件不存在"));
    }

    with_tasks(|tasks| {
        let task = tasks
            .get_mut(task_id)
            .ok_or_else(|| AppError::not_found("找不到该导入任务"))?;

        let entry = task
            .games
            .iter_mut()
            .find(|game| game.id == entry_id)
            .ok_or_else(|| AppError::not_found("找不到该游戏条目"))?;

        let extension = path
            .extension()
            .and_then(|ext| ext.to_str())
            .map(|ext| ext.to_lowercase());
        let source_type = if extension.as_deref() == Some("lnk") {
            "shortcut"
        } else {
            "exe"
        };
        entry.launch_path = new_path.to_string();
        entry.source_path = new_path.to_string();
        entry.source_type = source_type.to_string();
        entry.working_directory = if source_type == "exe" {
            path.parent().map(|p| p.to_string_lossy().into_owned())
        } else {
            None // .lnk 的工作目录由启动解析推导
        };

        // 状态机 + 重算 key + 重复匹配（实时查询本机 key）
        let exists = path.is_file();
        let key = games::normalize_launch_key(new_path, &entry.launch_args);
        let local_keys: HashMap<String, String> = db.with_conn(|conn| {
            let mut stmt = conn
                .prepare("SELECT id, launch_path_key FROM games")
                .map_err(|err| {
                    AppError::database("读取本机去重键失败").with_detail(err.to_string())
                })?;
            let rows = stmt
                .query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })
                .map_err(|err| {
                    AppError::database("读取本机去重键失败").with_detail(err.to_string())
                })?;
            Ok(rows.flatten().collect())
        })?;
        let matched = if exists {
            local_keys
                .iter()
                .find(|(_, stored_key)| stored_key.as_str() == key.as_str())
                .map(|(id, _)| id.clone())
        } else {
            None
        };

        // 更新对应预览状态
        let state = task
            .preview
            .iter_mut()
            .find(|state| state.entry_id == entry_id)
            .expect("预览状态与条目一一对应");
        state.path_status = if exists { "matched" } else { "unverified" };
        state.resolved_launch_path = Some(new_path.to_string());
        state.matched_local_game_id = matched.clone();
        state.action = if matched.is_some() {
            "merge".to_string()
        } else {
            state.action.clone()
        };

        // 组装返回
        let game = task
            .games
            .iter()
            .find(|game| game.id == entry_id)
            .expect("条目");
        let state = task
            .preview
            .iter()
            .find(|state| state.entry_id == entry_id)
            .expect("状态");
        Ok(PreviewGame {
            entry: game.clone(),
            path_status: state.path_status.to_string(),
            resolved_launch_path: state.resolved_launch_path.clone(),
            matched_local_game_id: state.matched_local_game_id.clone(),
            sessions_count: game.sessions_count,
            total_play_seconds: game.total_play_seconds,
            action: state.action.clone(),
        })
    })
}

// ---------------------------------------------------------------------------
// 导入提交（阶段 E）：资源先行 → DB 单事务 → 资源原子提交 → 失败回滚
// ---------------------------------------------------------------------------

/// 用户对单款游戏的导入决策。
#[derive(Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActionChoice {
    pub entry_id: String,
    /// new / merge / skip
    pub action: String,
    /// 合并目标（本机游戏 id）；缺省用预览中匹配到的本机游戏。
    pub merge_target: Option<String>,
}

/// 导入结果摘要。
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportResult {
    pub added: usize,
    pub merged: usize,
    pub skipped: usize,
    /// 需重新定位且已入库的游戏数（启动前需在详情页重定位）。
    pub relocated_pending: usize,
    pub warnings: Vec<String>,
}

static IMPORT_COMMIT_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// 提交导入：按预览决策写入正式数据库与资源（设计契约 §5）。
///
/// 资源先行（暂存目录 + 新 UUID 文件名）→ DB 单事务（会话 id 重生成、进程字段占位、
/// 涉及游戏事务内重算累计与最近游玩）→ 资源 rename 提交 → 失败回滚不留半成品。
pub fn commit_library_import(
    db: &Db,
    data_dir: &Path,
    task_id: &str,
    actions: Option<&[ActionChoice]>,
    app: Option<&tauri::AppHandle>,
) -> AppResult<ImportResult> {
    let _commit_guard = IMPORT_COMMIT_LOCK
        .lock()
        .map_err(|_| AppError::database("导入提交锁已被污染"))?;

    // 取走任务（失败路径会放回，允许用户重试）
    let mut task = with_tasks(|tasks| Ok(tasks.remove(task_id)))?
        .ok_or_else(|| AppError::not_found("找不到该导入任务"))?;

    // 提交前复核：manifest 格式 + data 文件哈希 + 重新解析 data JSON
    // （不信任 inspect 与提交之间的窗口）
    {
        let manifest_raw =
            std::fs::read_to_string(task.dir.join("manifest.json")).map_err(|err| {
                AppError::invalid_argument("读取 manifest 失败").with_detail(err.to_string())
            })?;
        let manifest: ExportManifest = serde_json::from_str(&manifest_raw).map_err(|err| {
            AppError::invalid_argument("manifest 格式异常").with_detail(err.to_string())
        })?;
        if manifest.format != EXPORT_FORMAT || manifest.format_version != EXPORT_FORMAT_VERSION {
            return Err(AppError::invalid_argument(format!(
                "迁移包格式不受支持（{} v{}）",
                manifest.format, manifest.format_version
            )));
        }
        for file_entry in &manifest.files {
            let (size, sha) = sha256_of_file(&task.dir.join(&file_entry.path))?;
            if size != file_entry.size || sha != file_entry.sha256 {
                return Err(AppError::invalid_argument(format!(
                    "迁移包文件校验失败：{}（可能已被改动）",
                    file_entry.path
                )));
            }
        }
        let games_raw =
            std::fs::read_to_string(task.dir.join("data").join("games.json")).map_err(|err| {
                AppError::invalid_argument("读取 games.json 失败").with_detail(err.to_string())
            })?;
        task.games = serde_json::from_str(&games_raw).map_err(|err| {
            AppError::invalid_argument("games.json 格式异常").with_detail(err.to_string())
        })?;
        let sessions_raw = std::fs::read_to_string(task.dir.join("data").join("sessions.json"))
            .map_err(|err| {
                AppError::invalid_argument("读取 sessions.json 失败").with_detail(err.to_string())
            })?;
        task.sessions = serde_json::from_str(&sessions_raw).map_err(|err| {
            AppError::invalid_argument("sessions.json 格式异常").with_detail(err.to_string())
        })?;
    }

    // 用户决策覆盖预览默认值
    if let Some(choices) = actions {
        for choice in choices {
            if let Some(state) = task
                .preview
                .iter_mut()
                .find(|state| state.entry_id == choice.entry_id)
            {
                state.action = choice.action.clone();
                if choice.merge_target.is_some() {
                    state.matched_local_game_id = choice.merge_target.clone();
                }
            }
        }
    }

    let now = games::now_utc();
    let tmp_resource_dir = data_dir.join(format!(".import-tmp-{}", sessions::new_id()));
    let mut placed: Vec<(PathBuf, PathBuf)> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();
    let mut added = 0usize;
    let mut merged = 0usize;
    let mut skipped = 0usize;
    let mut relocated_pending = 0usize;
    let mut affected_game_ids: Vec<String> = Vec::new();

    let result = (|| -> AppResult<ImportResult> {
        // 1) 资源先行：把将引用的资源复制到暂存目录（新 UUID 文件名）
        std::fs::create_dir_all(&tmp_resource_dir).map_err(|err| {
            AppError::database("创建资源暂存目录失败").with_detail(err.to_string())
        })?;
        // —— 资源暂存（逐游戏、逐字段）——
        for state in &mut task.preview {
            if state.action == "skip" {
                continue;
            }
            let entry = task
                .games
                .iter_mut()
                .find(|game| game.id == state.entry_id)
                .expect("预览与条目一一对应");
            // 克隆字段，循环内赋值新名后再写回（避免借用冲突）
            let cover_file = entry.cover_file.clone();
            let cover_sha = entry.cover_sha256.clone();
            let icon_file = entry.icon_file.clone();
            let icon_sha = entry.icon_sha256.clone();
            let mut new_cover: Option<String> = None;
            let mut new_icon: Option<String> = None;
            for (kind, file, sha) in [
                ("covers", cover_file, cover_sha),
                ("icons", icon_file, icon_sha),
            ] {
                let Some(file_name) = file else { continue };
                let source = task.dir.join("assets").join(kind).join(&file_name);
                if !source.is_file() {
                    warnings.push(format!(
                        "资源缺失，游戏「{}」将以无{}状态导入",
                        entry.name,
                        if kind == "covers" { "封面" } else { "图标" }
                    ));
                    continue; // 该字段保持 None：DB 写入时不引用
                }
                // 哈希校验（导出端写了哈希则比对）
                if let Some(expected) = sha {
                    let (_, actual) = sha256_of_file(&source)?;
                    if actual != *expected {
                        return Err(AppError::invalid_argument(format!(
                            "迁移包资源校验失败：{kind}/{file_name}"
                        )));
                    }
                }
                let extension = file_name
                    .rsplit_once('.')
                    .map(|(_, ext)| ext)
                    .unwrap_or("png");
                let new_name = format!("{}.{}", sessions::new_id(), extension);
                let final_path = data_dir.join(kind).join(&new_name);
                let temp_path = tmp_resource_dir.join(&new_name);
                std::fs::create_dir_all(&tmp_resource_dir).map_err(|err| {
                    AppError::database("创建暂存目录失败").with_detail(err.to_string())
                })?;
                std::fs::copy(&source, &temp_path).map_err(|err| {
                    AppError::database("暂存资源失败").with_detail(format!("{}: {err}", file_name))
                })?;
                placed.push((temp_path, final_path));
                if kind == "covers" {
                    new_cover = Some(new_name);
                } else {
                    new_icon = Some(new_name);
                }
            }
            // 写回新 UUID 文件名（DB 写入用）
            entry.cover_file = new_cover;
            entry.icon_file = new_icon;
        }

        // 2) DB 单事务：games + sessions + 涉及游戏重算
        let mut new_game_ids: Vec<String> = Vec::new();
        let mut session_rows: Vec<(String, String, ExportedSession)> = Vec::new(); // (session_new_id, target_game_id, session)

        db.with_tx(|tx| {
            for state in &task.preview {
                let entry = match task.games.iter().find(|game| game.id == state.entry_id) {
                    Some(entry) => entry,
                    None => continue,
                };
                match state.action.as_str() {
                    "skip" => {
                        skipped += 1;
                    }
                    "merge" => {
                        let target = state
                            .matched_local_game_id
                            .clone()
                            .or({
                                // 决策里指定了合并目标则已写入 matched —— 都没有则视为新增
                                None
                            })
                            .ok_or_else(|| {
                                AppError::invalid_argument(format!(
                                    "游戏「{}」的合并目标缺失",
                                    entry.name
                                ))
                            })?;
                        merged += 1;
                        if !affected_game_ids.contains(&target) {
                            affected_game_ids.push(target.clone());
                        }
                        for session in &task.sessions {
                            if session.game_id == entry.id {
                                let new_sid = sessions::new_id();
                                session_rows.push((new_sid, target.clone(), session.clone()));
                            }
                        }
                    }
                    _ => {
                        // new：新 UUID id；cover_path / icon_path 指向暂存后提交的新文件
                        let new_id = sessions::new_id();
                        let launch_key =
                            games::normalize_launch_key(&entry.launch_path, &entry.launch_args);
                        let cover_path = entry
                            .cover_file
                            .as_ref()
                            .map(|file| format!("covers/{file}"));
                        let icon_path = entry
                            .icon_file
                            .as_ref()
                            .map(|file| format!("icons/{file}"));
                        tx.execute(
                            "INSERT INTO games (id, name, original_name, source_type, source_path,                              launch_path, launch_args, working_directory, cover_path, icon_path,                              launch_path_key, is_launcher, total_play_seconds, last_played_at,                              created_at, updated_at, sort_order)                              VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 0, ?13, ?14, ?15,                              (SELECT COALESCE(MAX(sort_order), 0) + 1 FROM games))",
                            params![
                                new_id,
                                entry.name,
                                entry.original_name,
                                entry.source_type,
                                entry.source_path,
                                entry.launch_path,
                                entry.launch_args,
                                entry.working_directory,
                                cover_path,
                                icon_path,
                                launch_key,
                                entry.is_launcher,
                                entry.last_played_at,
                                entry.created_at,
                                now,
                            ],
                        )
                        .map_err(|err| {
                            AppError::database("写入导入游戏失败").with_detail(err.to_string())
                        })?;
                        added += 1;
                        if !affected_game_ids.contains(&new_id) {
                            affected_game_ids.push(new_id.clone());
                        }
                        new_game_ids.push(new_id.clone());
                        for session in &task.sessions {
                            if session.game_id == entry.id {
                                let new_sid = sessions::new_id();
                                session_rows.push((new_sid, new_id.clone(), session.clone()));
                            }
                        }
                    }
                }
            }

            // 会话批量写入（id 重生成、进程字段占位）
            for (sid, target_game, session) in &session_rows {
                tx.execute(
                    "INSERT INTO play_sessions (id, game_id, started_at, ended_at, duration_seconds,                      tracked_seconds, last_heartbeat_at, status, process_id, process_start_identity,                      created_at, origin) VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL, ?7, 0, 'export', ?8, ?9)",
                    params![
                        sid,
                        target_game,
                        session.started_at,
                        session.ended_at,
                        session.duration_seconds,
                        session.tracked_seconds,
                        session.status,
                        now,
                        session.origin,
                    ],
                )
                .map_err(|err| {
                    AppError::database("写入导入会话失败").with_detail(err.to_string())
                })?;
            }

            // 涉及游戏事务内重算：累计 = SUM(已结算会话)；最近游玩 = MAX(ended_at)
            for game_id in &affected_game_ids {
                tx.execute(
                    "UPDATE games SET                      total_play_seconds = (SELECT COALESCE(SUM(duration_seconds), 0) FROM play_sessions                        WHERE game_id = games.id AND status != 'running'),                      last_played_at = (SELECT MAX(ended_at) FROM play_sessions                        WHERE game_id = games.id AND status != 'running')                      WHERE id = ?1",
                    params![game_id],
                )
                .map_err(|err| AppError::database("重算累计时长失败").with_detail(err.to_string()))?;
            }
            Ok(())
        })?;

        // 3) 资源原子提交：暂存 → 正式目录（同卷 rename）
        if let Err(commit_err) = (|| -> AppResult<()> {
            for (temp_path, final_path) in &placed {
                if let Some(parent) = final_path.parent() {
                    std::fs::create_dir_all(parent).map_err(|err| {
                        AppError::database("创建资源目录失败").with_detail(err.to_string())
                    })?;
                }
                std::fs::rename(temp_path, final_path).map_err(|err| {
                    AppError::database("提交资源失败").with_detail(err.to_string())
                })?;
            }
            Ok(())
        })() {
            // 资源提交失败：删除本次新增的游戏行（级联清会话）+ 清理已放置文件 + 暂存目录
            let _ = db.with_tx(|tx| {
                for new_id in &new_game_ids {
                    let _ = tx.execute("DELETE FROM games WHERE id = ?1", params![new_id]);
                }
                Ok(())
            });
            for (_, final_path) in &placed {
                let _ = std::fs::remove_file(final_path);
            }
            let _ = std::fs::remove_dir_all(&tmp_resource_dir);
            // 任务放回，允许用户重试
            with_tasks(|tasks| {
                tasks.insert(task_id.to_string(), task);
                Ok(())
            })?;
            return Err(commit_err);
        }

        // 4) 清理暂存目录与任务
        let _ = std::fs::remove_dir_all(&tmp_resource_dir);
        // 任务已消费（remove 时取出），不再放回

        if let Some(app) = app
            && let Err(err) = app.emit("data://restored", ())
        {
            log::warn!("发送导入事件失败：{err}");
        }

        relocated_pending = task
            .preview
            .iter()
            .filter(|state| state.action != "skip" && state.path_status == "needs_relocation")
            .count();

        Ok(ImportResult {
            added,
            merged,
            skipped,
            relocated_pending,
            warnings,
        })
    })();

    if result.is_err() {
        // 失败：任务已消费（不重试）—— 用户重新选择包即可重新 inspect；
        // 清理暂存目录，不留半成品
        let _ = std::fs::remove_dir_all(&tmp_resource_dir);
        if let Some(app) = app
            && let Err(err) = app.emit("backup://changed", ())
        {
            log::warn!("发送事件失败：{err}");
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database::Db;
    use crate::database::games::InsertGame;
    use crate::database::models::SourceType;
    use crate::database::sessions::{self, InsertSession, STATUS_COMPLETED};
    use rusqlite::params;
    use std::io::Read;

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

    /// 插入一条 running 会话并立即结算为指定时长（走真实结算路径）。
    fn add_session(db: &Db, game_id: &str, seconds: i64, settle: bool) -> String {
        let id = sessions::new_id();
        db.with_conn(|conn| {
            sessions::insert(
                conn,
                &InsertSession {
                    id: id.clone(),
                    game_id,
                    started_at: &games::now_utc(),
                    process_id: 0,
                    process_start_identity: "test",
                },
            )
            .expect("插入 running 会话");
            if settle {
                sessions::settle_and_accumulate(
                    conn,
                    &id,
                    seconds,
                    STATUS_COMPLETED,
                    &games::now_utc(),
                )
                .expect("结算");
            }
            Ok(())
        })
        .expect("写入失败");
        id
    }

    /// 端到端导出：快照一致性 / running 排除 / 重算累计 / 资源哈希 / 缺失警告 / 目标冲突拒绝。
    #[test]
    fn export_library_end_to_end() {
        let base = std::env::temp_dir().join(format!("gamelibrary-export-{}", sessions::new_id()));
        std::fs::create_dir_all(base.join("covers")).expect("建 covers");
        std::fs::create_dir_all(base.join("icons")).expect("建 icons");
        std::fs::write(base.join("covers").join("a.png"), b"cover-a-bytes").expect("写 a");
        // icons/i-ghost.ico 故意不落盘（缺失 → warning）

        let db = Db::open_in_memory().expect("内存库");
        let game_a = db
            .with_conn(|conn| games::insert(conn, &sample("游戏甲", "C:////a.exe")))
            .expect("插入甲");
        let game_b = db
            .with_conn(|conn| games::insert(conn, &sample("游戏乙", "C:////b.exe")))
            .expect("插入乙");
        db.with_conn(|conn| {
            conn.execute(
                "UPDATE games SET cover_path = 'covers/a.png', icon_path = 'icons/i-ghost.ico' WHERE id = ?1",
                params![game_a.id],
            )
            .expect("绑定甲资源");
            Ok(())
        })
        .expect("更新失败");

        // 甲：两条已结算 600s；乙：一条 300s；甲一条 running（导出排除）
        add_session(&db, &game_a.id, 600, true);
        add_session(&db, &game_a.id, 600, true);
        add_session(&db, &game_b.id, 300, true);
        add_session(&db, &game_a.id, 0, false); // 保持 running

        let save = base.join("out.gamelibrary");
        let result =
            export_library(&db, &base, &save, false, "2.5.0", 3, None).expect("导出应成功");
        assert_eq!(result.games, 2);
        assert_eq!(result.sessions, 3); // running 排除
        assert!(result.warnings.iter().any(|w| w.contains("i-ghost.ico")));

        // 重开包校验 JSON 内容
        let file = std::fs::File::open(&save).expect("打开包");
        let mut archive = zip::ZipArchive::new(file).expect("解析包");
        let mut games_json = String::new();
        archive
            .by_name("data/games.json")
            .expect("games.json")
            .read_to_string(&mut games_json)
            .expect("读 games.json");
        let exported: Vec<ExportedGame> =
            serde_json::from_str(&games_json).expect("解析 games.json");
        assert_eq!(exported.len(), 2);
        let jia = exported
            .iter()
            .find(|g| g.name == "游戏甲")
            .expect("游戏甲");
        assert_eq!(jia.total_play_seconds, 1200); // 重算 = 600 × 2（running 不计）
        assert_eq!(jia.sessions_count, 2);
        assert_eq!(
            jia.cover_sha256.as_deref(),
            Some(sha_hex(b"cover-a-bytes")).as_deref()
        );

        let mut sessions_json = String::new();
        archive
            .by_name("data/sessions.json")
            .expect("sessions.json")
            .read_to_string(&mut sessions_json)
            .expect("读 sessions.json");
        let exported_sessions: Vec<ExportedSession> =
            serde_json::from_str(&sessions_json).expect("解析 sessions.json");
        assert_eq!(exported_sessions.len(), 3);
        assert!(exported_sessions.iter().all(|s| s.status != "running"));

        // 目标已存在 → 拒绝
        let err = export_library(&db, &base, &save, false, "2.5.0", 3, None)
            .expect_err("目标已存在应拒绝");
        assert!(err.message().contains("已存在"));

        let _ = std::fs::remove_dir_all(&base);
    }

    /// 构造原始 ZIP（测试恶意包用）。
    fn write_raw_zip(path: &Path, entries: &[(&str, &[u8])]) {
        let file = std::fs::File::create(path).expect("创建 zip");
        let mut writer = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        for (name, data) in entries {
            writer.start_file(*name, options).expect("写条目");
            writer.write_all(data).expect("写数据");
        }
        writer.finish().expect("完成 zip");
    }

    fn seed_two_games(db: &Db, base: &Path) -> (String, String) {
        std::fs::create_dir_all(base.join("covers")).expect("建 covers");
        std::fs::write(base.join("covers").join("a.png"), b"cover-a").expect("写 a");
        let game_a = db
            .with_conn(|conn| games::insert(conn, &sample("游戏甲", "C:////a.exe")))
            .expect("插入甲");
        let game_b = db
            .with_conn(|conn| games::insert(conn, &sample("游戏乙", "C:////b.exe")))
            .expect("插入乙");
        db.with_conn(|conn| {
            conn.execute(
                "UPDATE games SET cover_path = 'covers/a.png' WHERE id = ?1",
                params![game_a.id],
            )
            .expect("绑定 a");
            Ok(())
        })
        .expect("更新失败");
        (game_a.id, game_b.id)
    }

    /// 解析回环：导出的包 → inspect → 预览正确 → cancel 清理临时目录。
    #[test]
    fn inspect_round_trip_and_cancel() {
        let base = std::env::temp_dir().join(format!("gamelibrary-inspect-{}", sessions::new_id()));
        std::fs::create_dir_all(&base).expect("建目录");
        let db = Db::open_in_memory().expect("内存库");
        let (_a, _b) = seed_two_games(&db, &base);
        add_session(&db, &_a, 600, true);

        let package = base.join("out.gamelibrary");
        export_library(&db, &base, &package, false, "2.5.0", 3, None).expect("导出");

        let handle = inspect_import_package(&db, &package).expect("解析应成功");
        assert_eq!(handle.summary.games, 2);
        assert_eq!(handle.summary.sessions, 1);
        assert_eq!(handle.games.len(), 2);
        // 源路径（C://a.exe / C://b.exe）在本机不存在 → needs_relocation
        assert!(
            handle
                .games
                .iter()
                .all(|preview| preview.path_status == "needs_relocation")
        );
        assert!(handle.games.iter().all(|preview| preview.action == "new"));

        // cancel：临时目录清理 + 任务表移除
        let task = with_tasks(|tasks| {
            Ok(tasks
                .get(&handle.task_id)
                .map(|task| task.dir.clone())
                .expect("任务存在"))
        })
        .expect("读任务");
        assert!(task.is_dir());
        cancel_library_import(&handle.task_id).expect("取消应成功");
        assert!(!task.exists(), "临时目录应已清理");
        let _ = std::fs::remove_dir_all(&base);
    }

    /// 恶意包：路径穿越 / 重复条目 / 缺 manifest / 清单外条目 —— 全部拒绝。
    #[test]
    fn inspect_rejects_malicious_packages() {
        let base = std::env::temp_dir().join(format!("gamelibrary-evil-{}", sessions::new_id()));
        std::fs::create_dir_all(&base).expect("建目录");
        let db = Db::open_in_memory().expect("内存库");

        let traversal = base.join("traversal.gamelibrary");
        write_raw_zip(&traversal, &[("data/../evil.json", b"{}")]);
        let err = inspect_import_package(&db, &traversal).expect_err("穿越应拒绝");
        assert!(err.message().contains("不安全"));

        // 重复条目：zip 4.6.1 写入端即拒绝重复文件名，无法用 ZipWriter 构造；
        // 防御性校验保留在 preflight_zip（外部工具构造的包仍会被拦截）。

        let no_manifest = base.join("no-manifest.gamelibrary");
        write_raw_zip(&no_manifest, &[("data/games.json", b"[]")]);
        let err = inspect_import_package(&db, &no_manifest).expect_err("缺 manifest 应拒绝");
        assert!(err.message().contains("manifest.json"));

        let disallowed = base.join("disallowed.gamelibrary");
        write_raw_zip(
            &disallowed,
            &[("manifest.json", b"{}"), ("evil.exe", b"MZ")],
        );
        let err = inspect_import_package(&db, &disallowed).expect_err("清单外条目应拒绝");
        assert!(err.message().contains("清单之外"));

        let _ = std::fs::remove_dir_all(&base);
    }

    /// 重定位：新路径存在 → matched；与本机 key 匹配 → 自动 merge + matched_local。
    #[test]
    fn relocate_matches_local_game() {
        let base =
            std::env::temp_dir().join(format!("gamelibrary-relocate-{}", sessions::new_id()));
        std::fs::create_dir_all(&base).expect("建目录");

        // 源机：只有「迁移游戏」（launch_path 是失效路径）
        let db = Db::open_in_memory().expect("内存库");
        let _game = db
            .with_conn(|conn| games::insert(conn, &sample("迁移游戏", "C:////old////gone.exe")))
            .expect("插入迁移游戏");
        let package = base.join("out.gamelibrary");
        export_library(&db, &base, &package, false, "2.5.0", 3, None).expect("导出");

        // 目标机：本机只有「本机游戏」（真实存在的 exe，重定位目标）
        let real_exe = base.join("real.exe");
        std::fs::write(&real_exe, b"fake-exe").expect("写 exe");
        let local = db
            .with_conn(|conn| {
                games::insert(conn, &sample("本机游戏", real_exe.to_str().expect("路径")))
            })
            .expect("插入本机游戏");

        let handle = inspect_import_package(&db, &package).expect("解析");
        assert_eq!(handle.games.len(), 1);
        assert_eq!(handle.games[0].path_status, "needs_relocation");

        // 重定位到真实 exe → matched，且与本机游戏 key 匹配 → merge + matched_local
        let updated = relocate_import_game(
            &db,
            &handle.task_id,
            &handle.games[0].entry.id,
            real_exe.to_str().expect("路径"),
        )
        .expect("重定位应成功");
        assert_eq!(updated.path_status, "matched");
        assert_eq!(
            updated.matched_local_game_id.as_deref(),
            Some(local.id.as_str())
        );
        assert_eq!(updated.action, "merge"); // 自动建议合并（用户仍可改）

        // 清理任务
        cancel_library_import(&handle.task_id).expect("取消");
        let _ = std::fs::remove_dir_all(&base);
    }

    /// 提交：new —— 新 UUID id、资源新 UUID 落盘、会话 id 重生成与占位、累计重算、任务消费。
    #[test]
    fn commit_new_imports_everything() {
        let base = std::env::temp_dir().join(format!("gamelibrary-commit-{}", sessions::new_id()));
        std::fs::create_dir_all(base.join("covers")).expect("建 covers");

        // 源机：1 游戏 + 封面 + 2 条会话（600×2）
        let src_db = Db::open_in_memory().expect("内存库");
        std::fs::write(base.join("covers").join("a.png"), b"cover-a-bytes").expect("写 a");
        let src_game = src_db
            .with_conn(|conn| games::insert(conn, &sample("迁移游戏", "C:////m.exe")))
            .expect("插入");
        src_db
            .with_conn(|conn| {
                conn.execute(
                    "UPDATE games SET cover_path = 'covers/a.png' WHERE id = ?1",
                    params![src_game.id],
                )
                .expect("绑定封面");
                Ok(())
            })
            .expect("更新失败");
        add_session(&src_db, &src_game.id, 600, true);
        add_session(&src_db, &src_game.id, 600, true);

        let package = base.join("out.gamelibrary");
        export_library(&src_db, &base, &package, false, "2.5.0", 3, None).expect("导出");

        // 目标机：空库（文件库）
        let db_path = base.join(crate::DB_FILE_NAME);
        let local = Db::open(&db_path).expect("文件库");

        let handle = inspect_import_package(&local, &package).expect("解析");
        assert_eq!(handle.games.len(), 1);

        let result =
            commit_library_import(&local, &base, &handle.task_id, None, None).expect("提交");
        assert_eq!(result.added, 1);
        assert_eq!(result.merged, 0);
        assert_eq!(result.skipped, 0);

        // 新 UUID id（≠ 源 id）
        let (id, total, cover_path): (String, i64, Option<String>) = local
            .with_conn(|conn| {
                conn.query_row(
                    "SELECT id, total_play_seconds, cover_path FROM games",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .map_err(|err| AppError::database("核验失败").with_detail(err.to_string()))
            })
            .expect("核验失败");
        assert_ne!(id, src_game.id, "新增游戏用新 UUID");
        assert_eq!(total, 1200); // 重算 = 600 × 2
        let cover = cover_path.expect("封面路径");
        assert!(cover.starts_with("covers/"));
        let file_name = cover.strip_prefix("covers/").expect("文件名");
        assert_ne!(file_name, "a.png", "落盘用新 UUID 文件名");
        assert_eq!(
            std::fs::read(base.join("covers").join(file_name)).expect("读落盘文件"),
            b"cover-a-bytes"
        );

        // 会话：2 条、id 重生成、占位字段
        let (count, identity): (i64, String) = local
            .with_conn(|conn| {
                conn.query_row(
                    "SELECT COUNT(*), MIN(process_start_identity) FROM play_sessions",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .map_err(|err| AppError::database("核验失败").with_detail(err.to_string()))
            })
            .expect("核验失败");
        assert_eq!(count, 2);
        assert_eq!(identity, "export");

        // 任务已消费：再次取消 → not found；暂存目录无残留
        assert!(cancel_library_import(&handle.task_id).is_err());
        let leftover = std::fs::read_dir(&base)
            .expect("读目录")
            .flatten()
            .any(|e| {
                e.file_name()
                    .into_string()
                    .unwrap_or_default()
                    .starts_with(".import-tmp")
            });
        assert!(!leftover, "暂存目录应已清理");

        let _ = std::fs::remove_dir_all(&base);
    }

    /// 提交：merge —— 会话挂本机游戏、累计重算、本机字段不变。
    #[test]
    fn commit_merge_attaches_sessions() {
        let base = std::env::temp_dir().join(format!("gamelibrary-merge-{}", sessions::new_id()));
        std::fs::create_dir_all(&base).expect("建目录");

        // 源机：1 游戏 + 1 条 700s
        let src_db = Db::open_in_memory().expect("内存库");
        let src_game = src_db
            .with_conn(|conn| games::insert(conn, &sample("迁移游戏", "C:////same.exe")))
            .expect("插入");
        add_session(&src_db, &src_game.id, 700, true);
        let package = base.join("out.gamelibrary");
        export_library(&src_db, &base, &package, false, "2.5.0", 3, None).expect("导出");

        // 目标机：本机同名 key 的游戏（大小写不同的失效路径 → key 一致）+ 500s
        let db_path = base.join(crate::DB_FILE_NAME);
        let local = Db::open(&db_path).expect("文件库");
        let local_game = local
            .with_conn(|conn| games::insert(conn, &sample("本机游戏", "C:////SAME.EXE")))
            .expect("插入本机");
        add_session(&local, &local_game.id, 500, true);

        let handle = inspect_import_package(&local, &package).expect("解析");
        assert_eq!(
            handle.games[0].matched_local_game_id.as_deref(),
            Some(local_game.id.as_str()),
            "同 key 应匹配本机游戏"
        );

        // merge（显式决策；merge_target 缺省用匹配到的本机游戏）
        let choices = vec![ActionChoice {
            entry_id: handle.games[0].entry.id.clone(),
            action: "merge".to_string(),
            merge_target: None,
        }];
        let result = commit_library_import(&local, &base, &handle.task_id, Some(&choices), None)
            .expect("提交");
        assert_eq!(result.merged, 1);

        // 本机字段不变（名称仍为本机值）；累计重算 = 500 + 700；会话 2 条
        let (name, total): (String, i64) = local
            .with_conn(|conn| {
                conn.query_row(
                    "SELECT name, total_play_seconds FROM games WHERE id = ?1",
                    params![local_game.id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .map_err(|err| AppError::database("核验失败").with_detail(err.to_string()))
            })
            .expect("核验失败");
        assert_eq!(name, "本机游戏");
        assert_eq!(total, 1200);
        let count: i64 = local
            .with_conn(|conn| {
                conn.query_row(
                    "SELECT COUNT(*) FROM play_sessions WHERE game_id = ?1",
                    params![local_game.id],
                    |row| row.get(0),
                )
                .map_err(|err| AppError::database("核验失败").with_detail(err.to_string()))
            })
            .expect("核验失败");
        assert_eq!(count, 2);
        let _ = std::fs::remove_dir_all(&base);
    }

    /// 提交：skip 与哈希不一致回滚 —— 数据不被触碰、任务消费、暂存清理。
    #[test]
    fn commit_skip_and_hash_rollback() {
        let base = std::env::temp_dir().join(format!("gamelibrary-skip-{}", sessions::new_id()));
        std::fs::create_dir_all(&base).expect("建目录");

        let src_db = Db::open_in_memory().expect("内存库");
        let src_game = src_db
            .with_conn(|conn| games::insert(conn, &sample("迁移游戏", "C:////m.exe")))
            .expect("插入");
        add_session(&src_db, &src_game.id, 600, true);
        let package = base.join("out.gamelibrary");
        export_library(&src_db, &base, &package, false, "2.5.0", 3, None).expect("导出");

        let db_path = base.join(crate::DB_FILE_NAME);
        let local = Db::open(&db_path).expect("文件库");
        let handle = inspect_import_package(&local, &package).expect("解析");

        // skip：全跳过 → 库无变更
        let choices = vec![ActionChoice {
            entry_id: handle.games[0].entry.id.clone(),
            action: "skip".to_string(),
            merge_target: None,
        }];
        let result = commit_library_import(&local, &base, &handle.task_id, Some(&choices), None)
            .expect("提交");
        assert_eq!(result.skipped, 1);
        let count: i64 = local
            .with_conn(|conn| {
                conn.query_row("SELECT COUNT(*) FROM games", [], |row| row.get(0))
                    .map_err(|err| AppError::database("核验失败").with_detail(err.to_string()))
            })
            .expect("核验失败");
        assert_eq!(count, 0);

        // 哈希不一致回滚：重新导出 + 解包后篡改 data/games.json（manifest 哈希不符）
        let package2 = base.join("out2.gamelibrary");
        export_library(&src_db, &base, &package2, false, "2.5.0", 3, None).expect("导出");
        let handle2 = inspect_import_package(&local, &package2).expect("解析");
        // 篡改任务目录中的 games.json（哈希将不匹配 manifest）
        with_tasks(|tasks| {
            let task = tasks.get(&handle2.task_id).expect("任务存在");
            let path = task.dir.join("data").join("games.json");
            std::fs::write(&path, b"tampered").expect("篡改");
            Ok(())
        })
        .expect("篡改失败");
        let err = commit_library_import(&local, &base, &handle2.task_id, None, None)
            .expect_err("哈希不符应拒绝");
        assert!(err.message().contains("校验失败"));
        let count: i64 = local
            .with_conn(|conn| {
                conn.query_row("SELECT COUNT(*) FROM games", [], |row| row.get(0))
                    .map_err(|err| AppError::database("核验失败").with_detail(err.to_string()))
            })
            .expect("核验失败");
        assert_eq!(count, 0, "回滚后无新增");
        assert!(
            cancel_library_import(&handle2.task_id).is_err(),
            "任务已消费"
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    fn sha_hex(bytes: &[u8]) -> String {
        let mut hasher = Sha256::new();
        hasher.update(bytes);
        format!("{:x}", hasher.finalize())
    }
}
