mod commands;
mod error;
mod models;
mod repositories;
mod services;

use repositories::storage::DatabasePool;
use services::process_runner::BuildProcessState;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{Emitter, Listener, Manager};

fn show_main_window(app: &tauri::AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.set_focus();
    }
}

fn setup_tray(app: &tauri::AppHandle) -> tauri::Result<()> {
    let show_item = MenuItem::with_id(app, "show", "显示主窗口", true, None::<&str>)?;
    let stop_item = MenuItem::with_id(app, "stop", "停止当前构建", true, None::<&str>)?;
    let logs_item = MenuItem::with_id(app, "logs", "打开日志目录", true, None::<&str>)?;
    let quit_item = MenuItem::with_id(app, "quit", "退出", true, None::<&str>)?;
    let menu = Menu::with_items(
        app,
        &[
            &show_item,
            &stop_item,
            &logs_item,
            &PredefinedMenuItem::separator(app)?,
            &quit_item,
        ],
    )?;

    let build_state = app.state::<BuildProcessState>().inner().clone();
    let mut builder = TrayIconBuilder::with_id("packflow-tray")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(move |app, event| match event.id().as_ref() {
            "show" => show_main_window(app),
            "stop" => {
                let _ = app.emit("tray-stop-build", ());
                show_main_window(app);
            }
            "logs" => {
                if let Ok(dir) = services::app_logger::logs_dir(app) {
                    let app_handle = app.clone();
                    tauri::async_runtime::spawn(async move {
                        let _ = commands::filesystem::open_path_in_explorer(
                            app_handle,
                            dir.to_string_lossy().to_string(),
                        )
                        .await;
                    });
                }
            }
            "quit" => {
                build_state.terminate_all();
                app.exit(0);
            }
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show_main_window(tray.app_handle());
            }
        });
    if let Some(icon) = app.default_window_icon().cloned() {
        builder = builder.icon(icon);
    }
    builder.build(app)?;
    Ok(())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_process::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .setup(|app| {
            services::app_logger::log_info(app.handle(), "app.start", "应用启动");

            // Create a native splash window with app branding
            let _splash = tauri::WebviewWindowBuilder::new(
                app,
                "splash",
                tauri::WebviewUrl::App("splash.html".into()),
            )
            .title("")
            .decorations(false)
            .inner_size(480.0, 300.0)
            .resizable(false)
            .center()
            .visible(true)
            .build()?;

            // When the frontend signals it's ready, close splash and show main window
            let handle = app.handle().clone();
            app.listen("app-ready", move |_| {
                if let Some(sw) = handle.get_webview_window("splash") {
                    if let Err(e) = sw.close() {
                        eprintln!("Warning: failed to close splash window: {}", e);
                    }
                }
                if let Some(mw) = handle.get_webview_window("main") {
                    if let Err(e) = mw.show() {
                        eprintln!("Warning: failed to show main window: {}", e);
                    }
                    if let Err(e) = mw.set_focus() {
                        eprintln!("Warning: failed to focus main window: {}", e);
                    }
                }
            });

            // 兜底：前端初始化异常或未发送 app-ready 时，超时后自动关闭启动窗并显示主窗口，
            // 避免应用永远停在 splash。splash 已正常关闭时不做任何事（避免抢焦点）。
            let fallback_handle = app.handle().clone();
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_secs(12));
                let Some(splash) = fallback_handle.get_webview_window("splash") else {
                    return;
                };
                let _ = splash.close();
                if let Some(main) = fallback_handle.get_webview_window("main") {
                    let _ = main.show();
                    let _ = main.set_focus();
                }
            });

            if cfg!(debug_assertions) {
                app.handle().plugin(
                    tauri_plugin_log::Builder::default()
                        .level(log::LevelFilter::Info)
                        .filter(|_| false)
                        .build(),
                )?;
            }

            if let Err(error) = setup_tray(app.handle()) {
                eprintln!("Warning: failed to create tray icon: {error}");
            }

            if let Some(state) = app.try_state::<BuildProcessState>() {
                let max = repositories::settings_repo::load(app.handle())
                    .ok()
                    .and_then(|s| s.max_concurrent_builds.map(|v| v as usize));
                state.set_max_concurrent(max);
            }

            let build_state = app.state::<BuildProcessState>().inner().clone();
            if let Some(main_window) = app.get_webview_window("main") {
                main_window.on_window_event(move |event| {
                    if let tauri::WindowEvent::CloseRequested { .. } = event {
                        // 后台杀进程，避免阻塞关闭路径
                        let state = build_state.clone();
                        std::thread::spawn(move || state.terminate_all());
                    }
                });
            }

            Ok(())
        })
        .manage(DatabasePool::new())
        .manage(BuildProcessState::default())
        .invoke_handler(tauri::generate_handler![
            commands::project::parse_maven_project,
            commands::project::analyze_project_dependencies,
            commands::environment::detect_environment,
            commands::environment::load_environment_settings,
            commands::environment::save_environment_settings,
            commands::environment::save_last_project_path,
            commands::environment::remove_saved_project_path,
            commands::environment::scan_system_jdks,
            commands::environment::add_jdk_to_registry,
            commands::environment::remove_jdk_from_registry,
            commands::environment::set_default_jdk,
            commands::build::build_command_preview,
            commands::build::preflight_build,
            commands::build::start_build,
            commands::build::cancel_build,
            commands::build::set_max_concurrent_builds,
            commands::build::get_max_concurrent_builds,
            commands::build::get_running_build_count,
            commands::dependency::detect_dependency_conflicts,
            commands::dependency::cancel_dependency_scan,
            commands::dependency::generate_exclusion_code,
            commands::dependency::generate_bulk_exclusion_code,
            commands::filesystem::open_path_in_explorer,
            commands::filesystem::scan_build_artifacts,
            commands::filesystem::delete_build_artifact,
            commands::filesystem::cleanup_old_artifacts,
            commands::jar::inspect_jar,
            commands::jar::read_jar_entry,
            commands::jar::update_jar_entries,
            commands::jar::diff_jar_archives,
            commands::jar::list_jar_backups,
            commands::jar::delete_jar_backups,
            commands::jar::restore_jar_backup,
            commands::clipboard::copy_file_to_clipboard,
            commands::git::check_git_status,
            commands::git::get_git_build_snapshot,
            commands::git::fetch_git_updates,
            commands::git::pull_git_updates,
            commands::git::switch_git_branch,
            commands::git::list_git_commits,
            commands::history::list_build_history,
            commands::history::save_build_history,
            commands::history::delete_build_history,
            commands::network::get_network_info,
            commands::data::backup_app_data,
            commands::data::restore_app_data,
            commands::data::export_diagnostics,
            commands::data::open_app_data_dir,
            commands::data::read_text_file,
            commands::data::cleanup_logs,
            commands::template::list_templates,
            commands::template::save_template,
            commands::template::delete_template,
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
