//! 游戏库跨机器迁移 —— 导出侧（阶段 C）。
//!
//! 设计契约见 `docs/library-export-import-design.md`（阶段 B 定稿）：
//! - 一致性：`VACUUM INTO` 临时快照 → 从快照读 games / sessions（同一逻辑快照）；
//! - `running` 会话排除；`total_play_seconds` 从已结算会话重算（不信任库内缓存）；
//! - 资源：只打包引用清单 ∩ 实际存在的文件，缺失记入 warnings；
//! - manifest：逐文件 SHA-256；打包后重开校验；失败清理临时目录。

use std::collections::BTreeSet;
use std::io::Write;
use std::path::Path;

use chrono::{SecondsFormat, Utc};
use rusqlite::params;
use serde::Serialize;
use sha2::{Digest, Sha256};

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
#[derive(Debug, Serialize, serde::Deserialize)]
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
#[derive(Debug, Serialize, serde::Deserialize)]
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

/// manifest.json（导出侧写入）。
#[derive(Debug, Serialize)]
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

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ExportContents {
    games: bool,
    sessions: bool,
    settings: bool,
    assets: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ExportCounts {
    games: usize,
    sessions: usize,
    assets: usize,
}

#[derive(Debug, Serialize)]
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
    app_version: &str,
    _schema_version: i64,
    app: Option<&tauri::AppHandle>,
) -> AppResult<ExportResult> {
    let _guard = acquire_export_lock()?;

    if save_path.exists() {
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
        let result = export_library(&db, &base, &save, "2.5.0", 3, None).expect("导出应成功");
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
        let err =
            export_library(&db, &base, &save, "2.5.0", 3, None).expect_err("目标已存在应拒绝");
        assert!(err.message().contains("已存在"));

        let _ = std::fs::remove_dir_all(&base);
    }

    fn sha_hex(bytes: &[u8]) -> String {
        let mut hasher = Sha256::new();
        hasher.update(bytes);
        format!("{:x}", hasher.finalize())
    }
}
