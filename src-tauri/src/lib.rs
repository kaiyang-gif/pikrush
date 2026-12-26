use axum::extract::State as AxumState;
use axum::http::{HeaderValue, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use pikrush_core::{
    extract_clipboard_download_links, AddTaskRequest, AddTorrentBytesRequest, DownloadManager,
    DownloadTask, DuplicateTaskMatch, EngineSettings, EngineSnapshot, TorrentPreviewRequest,
    TorrentPreviewResponse, UpdateTorrentFilesRequest,
};
use serde::{Deserialize, Serialize};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, State, WindowEvent};
use tauri_plugin_clipboard_manager::ClipboardExt;
use tower_http::cors::{Any, CorsLayer};
use tracing::{info, warn};

const EXTENSION_BRIDGE_PORT: u16 = 16889;

struct AppState {
    manager: Arc<DownloadManager>,
}

#[derive(Clone)]
struct BridgeState {
    manager: Arc<DownloadManager>,
    app: AppHandle,
}

#[derive(Debug, Clone, Serialize)]
struct ClipboardDetectedPayload {
    links: Vec<String>,
    raw: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    file_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    file_size: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    headers: Option<std::collections::HashMap<String, String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    source_label: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
struct DuplicatePromptPayload {
    request: AddTaskRequest,
    duplicates: Vec<DuplicateTaskMatch>,
}

#[derive(Debug, Deserialize)]
struct BridgeAddTaskRequest {
    #[serde(flatten)]
    task: AddTaskRequest,
    #[serde(default)]
    focus_window: bool,
    /// When true, brings PikRush to front and opens the Black-Gold quick-download confirmation modal
    /// (IDM/MDM style) instead of starting silently in the background.
    #[serde(default)]
    prompt_confirm: bool,
    /// Optional known file size in bytes (from browser extension chrome.downloads.onDeterminingFilename).
    #[serde(default)]
    file_size: Option<u64>,
}

#[tauri::command]
async fn get_snapshot(state: State<'_, AppState>) -> Result<EngineSnapshot, String> {
    Ok(state.manager.snapshot().await)
}

#[tauri::command]
async fn check_duplicates(
    state: State<'_, AppState>,
    source: String,
) -> Result<Vec<DuplicateTaskMatch>, String> {
    Ok(state.manager.find_duplicates(&source).await)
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

#[tauri::command]
async fn check_for_updates(
    state: State<'_, AppState>,
) -> Result<pikrush_core::UpdateCheckResult, String> {
    let settings = state.manager.get_settings().await;
    let proxy_opt = (!settings.bt_proxy_url.trim().is_empty()).then_some(settings.bt_proxy_url.trim());
    let client = pikrush_core::http_engine::build_http_client_with_proxy(
        &settings.user_agent,
        proxy_opt,
    )
    .unwrap_or_else(|_| state.manager.http_client());
    pikrush_core::updater::check_for_updates(
        &client,
        &settings,
        env!("CARGO_PKG_VERSION"),
    )
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
async fn install_online_update(
    app: AppHandle,
    state: State<'_, AppState>,
    download_url: String,
    asset_name: String,
) -> Result<(), String> {
    let settings = state.manager.get_settings().await;
    let proxy_opt = (!settings.bt_proxy_url.trim().is_empty()).then_some(settings.bt_proxy_url.trim());
    let client = pikrush_core::http_engine::build_parallel_download_client(
        &settings.user_agent,
        proxy_opt,
    )
    .unwrap_or_else(|_| state.manager.http_client());
    let app_for_prog = app.clone();
    let installer_path = pikrush_core::updater::download_update_installer(
        client,
        &download_url,
        &asset_name,
        &settings,
        move |evt| {
            let _ = app_for_prog.emit("update-progress", &evt);
        },
    )
    .await
    .map_err(|e| {
        let _ = app.emit(
            "update-progress",
            &pikrush_core::UpdateProgressEvent {
                stage: "error".to_string(),
                downloaded_bytes: 0,
                total_bytes: 0,
                progress: 0.0,
                speed_bps: 0,
                message: format!("更新下载失败: {e}"),
            },
        );
        e.to_string()
    })?;

    // Shut down aria2c & active handles cleanly so Windows NSIS installer can replace files without locks
    state.manager.shutdown().await;

    #[cfg(target_os = "windows")]
    {
        std::process::Command::new(&installer_path)
            .spawn()
            .map_err(|e| format!("无法启动安装程序: {e}"))?;
        app.exit(0);
    }

    #[cfg(not(target_os = "windows"))]
    {
        use tauri_plugin_opener::OpenerExt;
        let _ = app
            .opener()
            .open_path(installer_path.to_string_lossy().to_string(), None::<&str>);
    }

    Ok(())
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

/// Built-in localhost RPC bridge (http://127.0.0.1:16889) for the PikRush Chrome/Edge sniffer extension.
fn spawn_extension_bridge(app: AppHandle, manager: Arc<DownloadManager>) {
    tauri::async_runtime::spawn(async move {
        let state = BridgeState { manager, app };

        let cors = CorsLayer::new()
            .allow_origin(Any)
            .allow_methods(Any)
            .allow_headers(Any);

        let router = Router::new()
            .route("/api/ping", get(bridge_ping))
            .route("/api/snapshot", get(bridge_snapshot))
            .route("/api/tasks", post(bridge_add_task))
            .route("/api/yt-prewarm", post(bridge_yt_prewarm))
            .with_state(state)
            .layer(cors)
            .layer(axum::middleware::map_response(
                |mut resp: axum::response::Response| async move {
                    resp.headers_mut().insert(
                        "access-control-allow-private-network",
                        HeaderValue::from_static("true"),
                    );
                    resp
                },
            ));

        let addr = SocketAddr::from(([127, 0, 0, 1], EXTENSION_BRIDGE_PORT));
        match tokio::net::TcpListener::bind(addr).await {
            Ok(listener) => {
                info!("PikRush browser extension bridge listening on http://{addr}");
                if let Err(e) = axum::serve(listener, router).await {
                    warn!("extension bridge server exited: {e}");
                }
            }
            Err(e) => {
                warn!("failed to bind extension bridge on {addr}: {e}");
            }
        }
    });
}

#[derive(Debug, Deserialize)]
struct BridgePrewarmRequest {
    url: String,
    #[serde(default)]
    quality: Option<String>,
    #[serde(default)]
    headers: Option<std::collections::HashMap<String, String>>,
}

async fn bridge_yt_prewarm(
    AxumState(state): AxumState<BridgeState>,
    Json(req): Json<BridgePrewarmRequest>,
) -> impl IntoResponse {
    let url = req.url.trim().to_string();
    if url.is_empty() {
        return (StatusCode::OK, Json(serde_json::json!({ "ok": false }))).into_response();
    }
    let mgr = state.manager.clone();
    let quality = req.quality;
    let headers = req.headers.unwrap_or_default();
    tokio::spawn(async move {
        let _ = mgr.prewarm_youtube(url, quality, headers).await;
    });
    (StatusCode::OK, Json(serde_json::json!({ "ok": true, "queued": true }))).into_response()
}

async fn bridge_ping(AxumState(state): AxumState<BridgeState>) -> impl IntoResponse {
    let snap = state.manager.snapshot().await;
    Json(serde_json::json!({
        "ok": true,
        "app": "PikRush",
        "version": env!("CARGO_PKG_VERSION"),
        "active_count": snap.stats.active_count,
        "download_speed": snap.stats.download_speed,
        "dht_peers": snap.stats.dht_peers,
        "bt_engine": snap.stats.bt_engine_name,
        "cf_worker_active": snap.stats.cf_worker_active,
    }))
}

async fn bridge_snapshot(AxumState(state): AxumState<BridgeState>) -> impl IntoResponse {
    Json(state.manager.snapshot().await)
}

async fn bridge_add_task(
    AxumState(state): AxumState<BridgeState>,
    Json(req): Json<BridgeAddTaskRequest>,
) -> impl IntoResponse {
    if req.task.duplicate_policy.is_none() {
        let duplicates = state.manager.find_duplicates(&req.task.source).await;
        if !duplicates.is_empty() {
            show_and_focus_main(&state.app);
            let payload = DuplicatePromptPayload {
                request: req.task,
                duplicates: duplicates.clone(),
            };
            let _ = state.app.emit("duplicate-link-detected", &payload);
            return (
                StatusCode::OK,
                Json(serde_json::json!({
                    "ok": true,
                    "duplicate_prompt": true,
                    "duplicates": duplicates,
                    "tasks": []
                })),
            )
                .into_response();
        }
    }

    if req.prompt_confirm {
        let links: Vec<String> = req
            .task
            .source
            .lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .collect();
        if !links.is_empty() {
            show_and_focus_main(&state.app);
            let payload = ClipboardDetectedPayload {
                raw: req.task.source.clone(),
                links,
                file_name: req.task.file_name.clone(),
                file_size: req.file_size.filter(|&s| s > 0),
                headers: req.task.headers.clone(),
                source_label: Some("浏览器已接管下载".to_string()),
            };
            let _ = state.app.emit("clipboard-link-detected", &payload);
            return (
                StatusCode::OK,
                Json(serde_json::json!({
                    "ok": true,
                    "confirm_prompt": true,
                    "tasks": []
                })),
            )
                .into_response();
        }
    }

    match state.manager.add_tasks(req.task).await {
        Ok(tasks) => {
            if req.focus_window {
                show_and_focus_main(&state.app);
            }
            let _ = state.app.emit(
                "extension-task-added",
                serde_json::json!({
                    "count": tasks.len(),
                    "name": tasks.first().map(|t| t.name.clone()).unwrap_or_default(),
                }),
            );
            (
                StatusCode::OK,
                Json(serde_json::json!({ "ok": true, "tasks": tasks })),
            )
                .into_response()
        }
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "ok": false, "error": e.to_string() })),
        )
            .into_response(),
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
        .tooltip("PikRush");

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
        let mut last_seen = app_handle.clipboard().read_text().unwrap_or_default();
        let mut interval = tokio::time::interval(Duration::from_millis(200));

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
                file_name: None,
                file_size: None,
                headers: None,
                source_label: None,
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

            let bundled_aria2 = app.path().resource_dir().ok();
            let manager = tauri::async_runtime::block_on(
                DownloadManager::new_with_aria2_hint(data_dir, bundled_aria2),
            )
            .expect("failed to initialize PikRush DownloadManager");

            if let Err(e) = setup_system_tray(app, manager.clone()) {
                warn!("failed to initialize system tray: {e}");
            }

            // Start built-in browser extension bridge on 127.0.0.1:16889
            spawn_extension_bridge(app.handle().clone(), manager.clone());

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
                            let eng = if snapshot.stats.bt_engine_name == "aria2" {
                                "aria2 加密引擎"
                            } else {
                                "DHT"
                            };
                            format!(
                                "PikRush · 待命中 ({eng} · {} 节点)",
                                snapshot.stats.dht_peers
                            )
                        };
                        let _ = tray.set_tooltip(Some(tip));
                    }
                }
            });

            spawn_clipboard_watcher(app.handle().clone(), manager.clone());

            info!("PikRush Tauri desktop application initialized");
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
                    api.prevent_close();
                    let mgr = state.manager.clone();
                    let app_handle = window.app_handle().clone();
                    tauri::async_runtime::spawn(async move {
                        mgr.shutdown().await;
                        app_handle.exit(0);
                    });
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            get_snapshot,
            check_duplicates,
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
            check_for_updates,
            install_online_update,
        ])
        .run(tauri::generate_context!())
        .expect("error while running PikRush Tauri application");
}
