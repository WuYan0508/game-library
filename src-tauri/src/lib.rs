//! 应用入口与运行时装配。
//!
//! 分层约定见 docs/architecture.md §3：`commands → 业务模块 → 基础设施`。
//! 本文件只负责把各层装配起来，不放业务逻辑。

// 顶层模块对外可见，是为了让 `tests/` 下的集成测试能直接访问内部类型。
// 本项目是应用 crate、不对外发布，因此不构成封装负担；
// 反过来说，**把会话生命周期测试放进集成测试是必需的** —— 编进 lib 测试目标后
// 测试二进制会加载失败（见 tests/session_manager.rs 顶部说明）。
pub mod backup;
pub mod commands;
pub mod covers;
pub mod database;
pub mod discovery;
pub mod error;
pub mod export_import;
pub mod importer;
pub mod launcher;
pub mod memclean;
pub mod platform;
pub mod tracker;

#[cfg(test)]
mod test_support;

use tauri::Manager;

use database::Db;
use tracker::session::SessionManager;

/// 应用数据目录下由本应用管理的子目录。
///
/// 在 `setup` 阶段确保存在，避免后续写入封面/图标时才发现目录缺失。
/// 注意：日志目录**不在这里** —— Tauri 的 `app_log_dir()` 在 Windows 上位于
/// LocalAppData（Windows 惯例），且日志插件会自行创建，见下面插件配置。
const MANAGED_SUBDIRS: [&str; 2] = ["covers", "icons"];

/// 数据库文件名，位于应用数据目录下。
pub(crate) const DB_FILE_NAME: &str = "game_library.db";

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        // 单实例：重复启动时唤醒已运行的窗口，而不是再开一个进程。
        // 官方要求该插件必须第一个注册。
        .plugin(tauri_plugin_single_instance::init(|app, _argv, _cwd| {
            show_main_window(app);
        }))
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_process::init())
        .plugin(tauri_plugin_autostart::init(
            tauri_plugin_autostart::MacosLauncher::LaunchAgent,
            None,
        ))
        .plugin(tauri_plugin_dialog::init())
        .plugin(
            tauri_plugin_log::Builder::new()
                // `Builder::new()` 自带默认 targets（Stdout + 以包名为名的 LogDir），
                // 直接 `.target()` 是追加，会产出两个内容相同的日志文件，所以先清空。
                .clear_targets()
                .level(log::LevelFilter::Info)
                // 插件默认上限仅 40 KB，对诊断来说太小，会频繁轮转。
                .max_file_size(5 * 1024 * 1024)
                .rotation_strategy(tauri_plugin_log::RotationStrategy::KeepSome(3))
                .target(tauri_plugin_log::Target::new(
                    tauri_plugin_log::TargetKind::Stdout,
                ))
                .target(tauri_plugin_log::Target::new(
                    tauri_plugin_log::TargetKind::LogDir {
                        file_name: Some("app".to_owned()),
                    },
                ))
                .build(),
        )
        .setup(|app| {
            let data_dir = app.path().app_data_dir()?;

            for name in MANAGED_SUBDIRS {
                let dir = data_dir.join(name);
                if !dir.exists() {
                    std::fs::create_dir_all(&dir)?;
                }
            }

            // 打开数据库并执行迁移。失败即中止启动 —— 没有数据层，应用没有可用的功能。
            let db_path = data_dir.join(DB_FILE_NAME);
            let db = Db::open(&db_path)?;

            // 先建会话管理器，再把上一轮异常退出留下的 running 会话保守结算掉
            let sessions = SessionManager::new(db.clone(), Some(app.handle().clone()));
            sessions.recover_on_startup()?;
            app.manage(sessions);
            app.manage(db);

            log::info!("应用数据目录就绪: {}", data_dir.display());
            log::info!("数据库就绪: {}", db_path.display());

            // 「关闭按钮行为」设置（settings.json），供窗口关闭拦截读取
            app.manage(commands::tray_settings::CloseBehavior::load(app.handle()));

            // 系统托盘：左键单击显示主窗口，右键菜单「打开游戏库 / 退出」
            use tauri::menu::{MenuBuilder, MenuItem};
            use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};

            let open_item = MenuItem::with_id(app, "open", "打开游戏库", true, None::<&str>)?;
            let quit_item = MenuItem::with_id(app, "quit", "退出", true, None::<&str>)?;
            let menu = MenuBuilder::new(app)
                .item(&open_item)
                .separator()
                .item(&quit_item)
                .build()?;

            let mut tray = TrayIconBuilder::with_id("main-tray")
                .menu(&menu)
                .show_menu_on_left_click(false)
                .tooltip("游戏库")
                .on_menu_event(|app, event| {
                    let id = event.id().as_ref();
                    if let Some(game_id) = id.strip_prefix("launch:") {
                        launch_from_tray(app, game_id);
                    } else {
                        match id {
                            "open" => show_main_window(app),
                            "quit" => app.exit(0),
                            _ => {}
                        }
                    }
                })
                .on_tray_icon_event(|tray, event| {
                    // 左键单击 = 显示主窗口（与常见托盘应用一致）
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        show_main_window(tray.app_handle());
                    }
                });
            if let Some(icon) = app.default_window_icon() {
                tray = tray.icon(icon.clone());
            }
            tray.build(app)?;
            update_tray_menu(app.handle());
            log::info!("系统托盘已就绪");

            // 自动备份调度：60s 首查 + 每 5 分钟轮询判定（backup-restore-design §4.2）
            crate::backup::start_scheduler(app.handle().clone());

            Ok(())
        })
        // 拦截主窗口关闭：按设置决定「隐藏到托盘」还是「真退出」
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event
                && window.label() == "main"
            {
                let app = window.app_handle();
                let behavior = app.state::<commands::tray_settings::CloseBehavior>();
                let close_to_tray = *behavior
                    .close_to_tray
                    .read()
                    .expect("close_to_tray 锁未被污染");
                if close_to_tray {
                    api.prevent_close();
                    let _ = window.hide();
                    log::info!("窗口已隐藏到系统托盘");
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            commands::system::get_app_info,
            commands::system::get_app_data_path,
            commands::system::open_log_dir,
            commands::system::set_translucent,
            commands::system::mem_optimize,
            commands::games::list_games,
            commands::games::get_game,
            commands::games::search_games,
            commands::games::update_game,
            commands::games::remove_game,
            commands::import::probe_exe,
            commands::import::add_game_from_exe,
            commands::import::probe_shortcut,
            commands::import::add_game_from_shortcut,
            commands::covers::import_cover,
            commands::covers::extract_game_icon,
            commands::covers::import_game_icon,
            commands::games::reorder_games,
            commands::maintenance::reextract_missing_icons,
            commands::tray_settings::get_close_to_tray,
            commands::tray_settings::set_close_to_tray,
            commands::discovery::scan_games,
            commands::discovery::import_discovered_games,
            commands::sessions::launch_game,
            commands::sessions::get_active_sessions,
            commands::sessions::stop_tracking,
            commands::sessions::add_manual_session,
            commands::sessions::list_sessions,
            commands::sessions::delete_session,
            commands::stats::get_play_stats,
            commands::backup::create_backup,
            commands::backup::list_backups,
            commands::backup::get_backup_details,
            commands::backup::restore_backup,
            commands::backup::delete_backup,
            commands::backup::get_backup_settings,
            commands::backup::update_backup_settings,
            commands::backup::open_backup_dir,
            commands::export::export_library,
            commands::export::inspect_import_package,
            commands::export::cancel_library_import,
            commands::export::relocate_import_game,
            commands::export::commit_library_import,
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}

/// 提权子进程入口：执行内存清理并写结果文件。
pub fn mem_clean_child(result_path: Option<&str>) -> i32 {
    memclean::child_entry(result_path)
}

/// 显示并聚焦主窗口（托盘菜单 / 左键单击共用）。
///
/// 已知问题：窗口在托盘隐藏期间经历系统休眠/恢复后，WebView2 可能不重渲染 ——
/// 窗口在 Win32 层面是可见的（任务栏有图标），但因背景透明而视觉上完全消失。
/// 因此从「隐藏」状态恢复时，额外做一次强制重渲染：
/// ① webview 级可见性循环（hide → show，强制 WebView2 合成器恢复）；
/// ② 1px 尺寸抖动（WM_SIZE → 重新布局，双保险）。
/// 两者都只在窗口此前不可见时执行，避免正常的点击聚焦产生闪烁。
/// 重建托盘菜单：最近启动的游戏（带图标，最多 5 个）+ 打开游戏库 + 退出。
/// 在应用启动与每次成功启动游戏后调用。
pub fn update_tray_menu(app: &tauri::AppHandle) {
    use tauri::Manager;
    use tauri::menu::{IconMenuItem, MenuBuilder, MenuItem};

    let Some(tray) = app.tray_by_id("main-tray") else {
        return;
    };

    let recent_games: Vec<crate::database::models::Game> =
        match app.try_state::<crate::database::Db>() {
            Some(db) => db
                .with_conn(|conn| {
                    let ids = crate::database::sessions::recent_game_ids(conn, 5)?;
                    Ok(ids
                        .iter()
                        .filter_map(|id| crate::database::games::get(conn, id).ok())
                        .collect::<Vec<_>>())
                })
                .unwrap_or_default(),
            None => Vec::new(),
        };

    let mut builder = MenuBuilder::new(app);

    // 最近启动的游戏放在最上（Steam 式）
    let mut has_recent = false;
    for game in &recent_games {
        let item_id = format!("launch:{}", game.id);
        let built = IconMenuItem::with_id(
            app,
            &item_id,
            &game.name,
            true,
            load_menu_icon(app, &game.icon_path),
            None::<&str>,
        );
        match built {
            Ok(item) => {
                builder = builder.item(&item);
                has_recent = true;
            }
            Err(err) => log::warn!("构建最近游戏菜单项失败: {err}"),
        }
    }
    if has_recent {
        builder = builder.separator();
    }

    match MenuItem::with_id(app, "open", "打开游戏库", true, None::<&str>) {
        Ok(item) => builder = builder.item(&item),
        Err(err) => log::warn!("构建托盘菜单项失败: {err}"),
    }

    builder = builder.separator();

    match MenuItem::with_id(app, "quit", "退出", true, None::<&str>) {
        Ok(item) => builder = builder.item(&item),
        Err(err) => log::warn!("构建托盘菜单项失败: {err}"),
    }

    match builder.build() {
        Ok(menu) => {
            if let Err(err) = tray.set_menu(Some(menu)) {
                log::warn!("更新托盘菜单失败: {err}");
            }
        }
        Err(err) => log::warn!("构建托盘菜单失败: {err}"),
    }
}

/// 从托盘菜单启动游戏（复用会话管理器的启动逻辑，计时照常）。
fn launch_from_tray(app: &tauri::AppHandle, game_id: &str) {
    use tauri::Manager;
    let db = app.state::<crate::database::Db>();
    let sessions = app.state::<crate::SessionManager>();
    match crate::commands::sessions::launch_game(app.clone(), db, sessions, game_id.to_string()) {
        Ok(_) => {
            update_tray_menu(app);
        }
        Err(err) => log::warn!("托盘启动游戏失败: {}", err.message()),
    }
}

/// 加载游戏图标并缩放为托盘菜单尺寸（32×32 RGBA）。
fn load_menu_icon(
    app: &tauri::AppHandle,
    icon_path: &Option<String>,
) -> Option<tauri::image::Image<'static>> {
    let relative = icon_path.as_ref()?;
    let data_dir = crate::commands::app_data_dir(app).ok()?;
    let bytes = std::fs::read(data_dir.join(relative)).ok()?;
    let decoded = image::load_from_memory(&bytes).ok()?;
    let resized = image::imageops::resize(&decoded, 32, 32, image::imageops::FilterType::Triangle);
    Some(tauri::image::Image::new_owned(resized.into_raw(), 32, 32))
}

fn show_main_window(app: &tauri::AppHandle) {
    use tauri::Manager;
    if let Some(window) = app.get_webview_window("main") {
        let was_visible = window.is_visible().unwrap_or(false);
        let was_minimized = window.is_minimized().unwrap_or(false);
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
        if !was_visible {
            // WebviewWindow 可 AsRef<Webview>：webview 级可见性循环（区别于窗口级 hide/show）
            let webview: &tauri::Webview<_> = window.as_ref();
            let _ = webview.hide();
            let _ = webview.show();
            if let Ok(size) = window.outer_size() {
                let _ = window.set_size(tauri::PhysicalSize::new(size.width, size.height + 1));
                let _ = window.set_size(tauri::PhysicalSize::new(size.width, size.height));
            }
            log::info!("托盘恢复：窗口此前不可见，已触发重渲染（was_minimized={was_minimized}）");
        } else {
            log::info!("托盘点击：窗口已可见，仅聚焦");
        }
    }
}
