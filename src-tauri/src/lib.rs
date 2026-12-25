use pikrush_core::{
    extract_clipboard_download_links, AddTaskRequest, AddTorrentBytesRequest, DownloadManager,
    DownloadTask, EngineSettings, EngineSnapshot, TorrentPreviewRequest, TorrentPreviewResponse,
    UpdateTorrentFilesRequest,
};
use serde::Serialize;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, State, WindowEvent};
use tauri_plugin_clipboard_manager::ClipboardExt;
use tracing::{info, warn};

struct AppState {
    manager: Arc<DownloadManager>,
}

#[derive(Debug, Clone, Serialize)]
struct ClipboardDetectedPayload {
    links: Vec<String>,
    raw: String,
}

#[tauri::command]
async fn get_snapshot(state: State<'_, AppState>) -> Result<EngineSnapshot, String> {
    Ok(state.manager.snapshot().await)
}

#[tauri::command]
async fn add_tasks(
    state: State<'_, AppState>,
    request: AddTaskRequest,
) -> Result<Vec<DownloadTask>, String> {
    state
        .manager
        .add_tasks(request)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn preview_torrent_bytes(
    state: State<'_, AppState>,
    request: TorrentPreviewRequest,
) -> Result<TorrentPreviewResponse, String> {
    state
        .manager
        .preview_torrent_bytes(request)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn add_torrent_bytes(
    state: State<'_, AppState>,
    request: AddTorrentBytesRequest,
) -> Result<DownloadTask, String> {
    state
        .manager
        .add_torrent_bytes(request)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn update_torrent_files(
    state: State<'_, AppState>,
    request: UpdateTorrentFilesRequest,
) -> Result<DownloadTask, String> {
    state
        .manager
        .update_torrent_files(&request.task_id, request.only_files)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn pause_task(state: State<'_, AppState>, id: String) -> Result<(), String> {
    state.manager.pause_task(&id).await.map_err(|e| e.to_string())
}

#[tauri::command]
async fn resume_task(state: State<'_, AppState>, id: String) -> Result<(), String> {
    state
        .manager
        .resume_task(&id)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn retry_task(state: State<'_, AppState>, id: String) -> Result<(), String> {
    state.manager.retry_task(&id).await.map_err(|e| e.to_string())
}

#[tauri::command]
async fn delete_task(
    state: State<'_, AppState>,
    id: String,
    delete_files: bool,
) -> Result<(), String> {
    state
        .manager
        .delete_task(&id, delete_files)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn pause_all(state: State<'_, AppState>) -> Result<(), String> {
    state.manager.pause_all().await.map_err(|e| e.to_string())
}

#[tauri::command]
async fn resume_all(state: State<'_, AppState>) -> Result<(), String> {
    state.manager.resume_all().await.map_err(|e| e.to_string())
}

#[tauri::command]
async fn clear_completed(state: State<'_, AppState>) -> Result<(), String> {
    state
        .manager
        .clear_completed()
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn get_settings(state: State<'_, AppState>) -> Result<EngineSettings, String> {
    Ok(state.manager.get_settings().await)
}

#[tauri::command]
async fn update_settings(
    state: State<'_, AppState>,
    settings: EngineSettings,
) -> Result<EngineSettings, String> {
    state
        .manager
        .update_settings(settings)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn open_path(app: AppHandle, path: String) -> Result<(), String> {
    use tauri_plugin_opener::OpenerExt;
    app.opener()
        .open_path(path, None::<&str>)
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn reveal_in_folder(app: AppHandle, path: String) -> Result<(), String> {
    use tauri_plugin_opener::OpenerExt;
    app.opener()
        .reveal_item_in_dir(path)
        .map_err(|e| e.to_string())
}

fn show_and_focus_main(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    }
}

fn toggle_main_window(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let visible = window.is_visible().unwrap_or(true);
        let minimized = window.is_minimized().unwrap_or(false);
        if visible && !minimized {
            let _ = window.hide();
        } else {
            let _ = window.unminimize();
            let _ = window.show();
            let _ = window.set_focus();
        }
    }
}

fn format_speed_short(bps: u64) -> String {
    if bps == 0 {
        return "0 B/s".to_string();
    }
    let kb = bps as f64 / 1024.0;
    if kb < 1024.0 {
        format!("{kb:.0} KB/s")
    } else {
        let mb = kb / 1024.0;
        format!("{mb:.1} MB/s")
    }
}

fn setup_system_tray(app: &tauri::App, manager: Arc<DownloadManager>) -> tauri::Result<()> {
    let show_item = MenuItem::with_id(app, "tray_show", "显示 PikRush 主窗口", true, None::<&str>)?;
    let hide_item = MenuItem::with_id(app, "tray_hide", "隐藏到托盘", true, None::<&str>)?;
    let sep1 = PredefinedMenuItem::separator(app)?;
    let resume_item = MenuItem::with_id(app, "tray_resume_all", "全部开始下载", true, None::<&str>)?;
    let pause_item = MenuItem::with_id(app, "tray_pause_all", "全部暂停下载", true, None::<&str>)?;
    let sep2 = PredefinedMenuItem::separator(app)?;
    let quit_item = MenuItem::with_id(app, "tray_quit", "退出 PikRush", true, None::<&str>)?;

    let menu = Menu::with_items(
        app,
        &[
            &show_item,
            &hide_item,
            &sep1,
            &resume_item,
            &pause_item,
            &sep2,
            &quit_item,
        ],
    )?;

    let mut builder = TrayIconBuilder::with_id("pikrush-tray")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .tooltip("PikRush — Rust 高速全能下载器");

    if let Some(icon) = app.default_window_icon() {
        builder = builder.icon(icon.clone());
    }

    let mgr_for_menu = manager.clone();
    builder
        .on_menu_event(move |app, event| match event.id.as_ref() {
            "tray_show" => show_and_focus_main(app),
            "tray_hide" => {
                if let Some(w) = app.get_webview_window("main") {
                    let _ = w.hide();
                }
            }
            "tray_resume_all" => {
                let m = mgr_for_menu.clone();
                tauri::async_runtime::spawn(async move {
                    let _ = m.resume_all().await;
                });
            }
            "tray_pause_all" => {
                let m = mgr_for_menu.clone();
                tauri::async_runtime::spawn(async move {
                    let _ = m.pause_all().await;
                });
            }
            "tray_quit" => {
                let m = mgr_for_menu.clone();
                let app_handle = app.clone();
                tauri::async_runtime::spawn(async move {
                    m.shutdown().await;
                    app_handle.exit(0);
                });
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
                toggle_main_window(tray.app_handle());
            }
        })
        .build(app)?;

    Ok(())
}

fn spawn_clipboard_watcher(app_handle: AppHandle, manager: Arc<DownloadManager>) {
    tauri::async_runtime::spawn(async move {
        // Seed initial clipboard text so existing contents do not trigger a popup on launch
        let mut last_seen = app_handle.clipboard().read_text().unwrap_or_default();
        let mut interval = tokio::time::interval(Duration::from_millis(850));

        loop {
            interval.tick().await;
            let settings = manager.get_settings().await;
            if !settings.clipboard_monitor {
                continue;
            }

            let Ok(text) = app_handle.clipboard().read_text() else {
                continue;
            };
            let trimmed = text.trim();
            if trimmed.is_empty() || trimmed == last_seen {
                continue;
            }
            last_seen = trimmed.to_string();

            let links = extract_clipboard_download_links(trimmed);
            if links.is_empty() {
                continue;
            }

            info!(count = links.len(), "detected downloadable link(s) in system clipboard");
            let payload = ClipboardDetectedPayload {
                links,
                raw: trimmed.to_string(),
            };

            if settings.clipboard_auto_popup {
                show_and_focus_main(&app_handle);
            }
            if let Err(e) = app_handle.emit("clipboard-link-detected", &payload) {
                warn!("failed to emit clipboard-link-detected event: {e}");
            }
        }
    });
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "pikrush_core=info,pikrush_desktop=info,warn".into()),
        )
        .init();

    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_clipboard_manager::init())
        .setup(|app| {
            let data_dir = app
                .path()
                .app_data_dir()
                .unwrap_or_else(|_| PathBuf::from("./pikrush-data"));

            let manager = tauri::async_runtime::block_on(DownloadManager::new(data_dir))
                .expect("failed to initialize PikRush DownloadManager");

            if let Err(e) = setup_system_tray(app, manager.clone()) {
                warn!("failed to initialize system tray: {e}");
            }

            // Forward live snapshots to frontend and update tray tooltip speed
            let mut rx = manager.subscribe();
            let app_handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                while let Ok(snapshot) = rx.recv().await {
                    let _ = app_handle.emit("download-snapshot", &snapshot);
                    if let Some(tray) = app_handle.tray_by_id("pikrush-tray") {
                        let tip = if snapshot.stats.active_count > 0 {
                            format!(
                                "PikRush · ↓ {} · {} 个任务进行中",
                                format_speed_short(snapshot.stats.download_speed),
                                snapshot.stats.active_count
                            )
                        } else {
                            format!(
                                "PikRush · 待命中 (DHT {} 节点)",
                                snapshot.stats.dht_peers
                            )
                        };
                        let _ = tray.set_tooltip(Some(tip));
                    }
                }
            });

            spawn_clipboard_watcher(app.handle().clone(), manager.clone());

            info!("PikRush Tauri desktop application initialized with tray & clipboard watcher");
            app.manage(AppState { manager });
            Ok(())
        })
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                let state = window.app_handle().state::<AppState>();
                let minimize_to_tray = tauri::async_runtime::block_on(async {
                    state.manager.get_settings().await.minimize_to_tray_on_close
                });
                if minimize_to_tray {
                    api.prevent_close();
                    let _ = window.hide();
                } else {
                    let mgr = state.manager.clone();
                    tauri::async_runtime::spawn(async move {
                        mgr.shutdown().await;
                    });
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            get_snapshot,
            add_tasks,
            preview_torrent_bytes,
            add_torrent_bytes,
            update_torrent_files,
            pause_task,
            resume_task,
            retry_task,
            delete_task,
            pause_all,
            resume_all,
            clear_completed,
            get_settings,
            update_settings,
            open_path,
            reveal_in_folder,
        ])
        .run(tauri::generate_context!())
        .expect("error while running PikRush Tauri application");
}
