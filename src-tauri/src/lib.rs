use axum::extract::State as AxumState;
use axum::http::{header::ORIGIN, HeaderMap, HeaderValue, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use pikrush_core::{
    extract_clipboard_download_links, AddTaskRequest, AddTorrentBytesRequest, DownloadManager,
    DownloadTask, DuplicateTaskMatch, EngineSettings, EngineSnapshot, ExtractArchiveResult,
    FileChecksumResult, PanSearchRequest, PanSearchResponse, PanTestConnectionRequest,
    PanTestConnectionResponse, PlaylistInspectResponse, RefreshTaskSourceRequest, TaskStatus,
    TorrentPreviewRequest, TorrentPreviewResponse, UpdateTorrentFilesRequest,
    WebDavDownloadRequest, WebDavListRequest, WebDavListResponse, WebDavProfile,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::window::{ProgressBarState, ProgressBarStatus};
use tauri::{AppHandle, Emitter, Manager, State, WindowEvent};
use tauri_plugin_clipboard_manager::ClipboardExt;
use tower_http::cors::{Any, CorsLayer};
use tracing::{info, warn};

const EXTENSION_BRIDGE_PORT: u16 = 16889;

struct AppState {
    manager: Arc<DownloadManager>,
    pending_open_args: Arc<StdMutex<Vec<String>>>,
}

#[derive(Clone)]
struct BridgeState {
    manager: Arc<DownloadManager>,
    app: AppHandle,
    web_origin_rate: Arc<StdMutex<(Instant, u32)>>,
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
fn frontend_ready(app: AppHandle, state: State<'_, AppState>) {
    let args = {
        let mut guard = state
            .pending_open_args
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut *guard)
    };
    if !args.is_empty() {
        handle_external_args(&app, &args);
    }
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
    let saved = state
        .manager
        .update_settings(settings)
        .await
        .map_err(|e| e.to_string())?;
    if let Ok(exe) = std::env::current_exe() {
        if let Err(e) = pikrush_core::sys_utils::apply_windows_autostart(saved.auto_start_windows, &exe) {
            warn!("failed to update Windows autostart registry: {e}");
        }
        if let Err(e) = pikrush_core::sys_utils::apply_windows_protocol_associations(saved.register_bt_protocols, &exe) {
            warn!("failed to update Windows protocol associations: {e}");
        }
    }
    Ok(saved)
}

#[tauri::command]
async fn refresh_task_source(
    state: State<'_, AppState>,
    request: RefreshTaskSourceRequest,
) -> Result<DownloadTask, String> {
    state
        .manager
        .refresh_task_source(request)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn prioritize_task(
    state: State<'_, AppState>,
    id: String,
) -> Result<DownloadTask, String> {
    state
        .manager
        .prioritize_task(&id)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn verify_task_checksum(
    state: State<'_, AppState>,
    task_id: String,
    expected: Option<String>,
) -> Result<FileChecksumResult, String> {
    state
        .manager
        .verify_task_checksum(&task_id, expected)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn extract_task_archive(
    state: State<'_, AppState>,
    task_id: String,
) -> Result<ExtractArchiveResult, String> {
    state
        .manager
        .extract_task_archive(&task_id)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn list_webdav(
    state: State<'_, AppState>,
    request: WebDavListRequest,
) -> Result<WebDavListResponse, String> {
    state
        .manager
        .list_webdav(request)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn test_webdav_profile(
    state: State<'_, AppState>,
    profile: WebDavProfile,
) -> Result<WebDavListResponse, String> {
    state
        .manager
        .test_webdav_profile(profile)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn download_webdav_files(
    state: State<'_, AppState>,
    request: WebDavDownloadRequest,
) -> Result<Vec<DownloadTask>, String> {
    state
        .manager
        .download_webdav_files(request)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn inspect_playlist(
    state: State<'_, AppState>,
    url: String,
) -> Result<PlaylistInspectResponse, String> {
    state
        .manager
        .inspect_playlist(&url)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn execute_power_action(action: String) -> Result<(), String> {
    pikrush_core::sys_utils::execute_system_power_action(&action).map_err(|e| e.to_string())
}

#[tauri::command]
async fn search_resources(
    state: State<'_, AppState>,
    request: PanSearchRequest,
) -> Result<PanSearchResponse, String> {
    state
        .manager
        .search_resources(request)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn test_search_gateway(
    state: State<'_, AppState>,
    request: PanTestConnectionRequest,
) -> Result<PanTestConnectionResponse, String> {
    state
        .manager
        .test_search_gateway(request)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn open_url(app: AppHandle, url: String) -> Result<(), String> {
    use tauri_plugin_opener::OpenerExt;
    let trimmed = url.trim();
    if !(trimmed.starts_with("http://") || trimmed.starts_with("https://")) {
        return Err("仅支持使用系统浏览器打开 http:// 或 https:// 链接".to_string());
    }
    app.opener()
        .open_url(trimmed, None::<&str>)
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
    let client = state
        .manager
        .get_h2_client(&settings.user_agent, proxy_opt)
        .await;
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
    let client = state
        .manager
        .get_parallel_client(&settings.user_agent, proxy_opt)
        .await;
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

/// Returns true when the bridge request comes from a trusted browser extension, local app, or
/// userscript/native caller (no Origin header). Arbitrary external websites return false.
fn is_trusted_bridge_origin(headers: &HeaderMap) -> bool {
    let Some(origin) = headers.get(ORIGIN).and_then(|v| v.to_str().ok()) else {
        return true;
    };
    let lower = origin.trim().to_ascii_lowercase();
    lower.is_empty()
        || lower == "null"
        || lower.starts_with("chrome-extension://")
        || lower.starts_with("moz-extension://")
        || lower.starts_with("edge-extension://")
        || lower.starts_with("extension://")
        || lower.starts_with("tauri://")
        || lower.starts_with("http://tauri.localhost")
        || lower.starts_with("https://tauri.localhost")
        || lower.starts_with("http://127.0.0.1")
        || lower.starts_with("http://localhost")
}

/// Built-in localhost RPC bridge (http://127.0.0.1:16889) for the PikRush Chrome/Edge sniffer extension.
fn spawn_extension_bridge(app: AppHandle, manager: Arc<DownloadManager>) {
    tauri::async_runtime::spawn(async move {
        let state = BridgeState {
            manager,
            app,
            web_origin_rate: Arc::new(StdMutex::new((Instant::now(), 0))),
        };

        let cors = CorsLayer::new()
            .allow_origin(Any)
            .allow_methods(Any)
            .allow_headers(Any);

        let router = Router::new()
            .route("/api/ping", get(bridge_ping))
            .route("/api/snapshot", get(bridge_snapshot))
            .route("/api/tasks", post(bridge_add_task))
            .route("/api/yt-prewarm", post(bridge_yt_prewarm))
            .route("/api/open-args", post(bridge_open_args))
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

#[derive(Debug, Deserialize, Serialize)]
struct OpenArgsRequest {
    #[serde(default)]
    args: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
struct OpenTorrentFilePayload {
    file_name: String,
    content_base64: String,
}

async fn bridge_open_args(
    AxumState(state): AxumState<BridgeState>,
    Json(req): Json<OpenArgsRequest>,
) -> impl IntoResponse {
    handle_external_args(&state.app, &req.args);
    (StatusCode::OK, Json(serde_json::json!({ "ok": true })))
}

/// Processes CLI / OS-associated arguments (`.torrent` files or `magnet:` / HTTP links) by
/// waking the main PikRush window and emitting the appropriate quick-open event to the UI.
fn handle_external_args(app: &AppHandle, args: &[String]) {
    use base64::Engine as _;

    show_and_focus_main(app);
    let mut links = Vec::new();
    for raw in args {
        let trimmed = raw.trim().trim_matches('"');
        if trimmed.is_empty() || trimmed.starts_with("--") {
            continue;
        }
        let path = PathBuf::from(trimmed);
        if path.is_file()
            && path
                .extension()
                .and_then(|e| e.to_str())
                .map(|s| s.eq_ignore_ascii_case("torrent"))
                .unwrap_or(false)
        {
            if let Ok(bytes) = std::fs::read(&path) {
                let file_name = path
                    .file_name()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_else(|| "download.torrent".to_string());
                let payload = OpenTorrentFilePayload {
                    file_name,
                    content_base64: base64::engine::general_purpose::STANDARD.encode(bytes),
                };
                let _ = app.emit("open-torrent-file", &payload);
            }
            continue;
        }
        let extracted = extract_clipboard_download_links(trimmed);
        for l in extracted {
            if !links.contains(&l) {
                links.push(l);
            }
        }
    }

    if !links.is_empty() {
        let payload = ClipboardDetectedPayload {
            raw: links.join("\n"),
            links,
            file_name: None,
            file_size: None,
            headers: None,
            source_label: Some("系统协议接管".to_string()),
        };
        let _ = app.emit("clipboard-link-detected", &payload);
    }
}

/// Single-instance check: if an existing PikRush desktop process is already listening on
/// `127.0.0.1:16889`, forwards CLI arguments (`.torrent` / `magnet:`) to it and wakes its window.
fn try_forward_to_running_instance(args: &[String]) -> bool {
    use std::io::{Read, Write};
    use std::net::TcpStream;

    let addr = SocketAddr::from(([127, 0, 0, 1], EXTENSION_BRIDGE_PORT));
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, Duration::from_millis(75)) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));

    let body = serde_json::to_string(&OpenArgsRequest {
        args: args.to_vec(),
    })
    .unwrap_or_else(|_| "{\"args\":[]}".to_string());
    let req = format!(
        "POST /api/open-args HTTP/1.1\r\nHost: 127.0.0.1:{EXTENSION_BRIDGE_PORT}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    );
    if stream.write_all(req.as_bytes()).is_err() {
        return false;
    }
    let mut resp = [0u8; 64];
    match stream.read(&mut resp) {
        Ok(n) if n > 0 => {
            let head = String::from_utf8_lossy(&resp[..n]);
            head.contains("200 OK")
        }
        _ => false,
    }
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
    let stats = state.manager.quick_stats().await;
    Json(serde_json::json!({
        "ok": true,
        "app": "PikRush",
        "version": env!("CARGO_PKG_VERSION"),
        "active_count": stats.active_count,
        "download_speed": stats.download_speed,
        "dht_peers": stats.dht_peers,
        "bt_engine": stats.bt_engine_name,
        "cf_worker_active": stats.cf_worker_active,
    }))
}

async fn bridge_snapshot(AxumState(state): AxumState<BridgeState>) -> impl IntoResponse {
    Json(state.manager.snapshot().await)
}

async fn bridge_add_task(
    AxumState(state): AxumState<BridgeState>,
    headers: HeaderMap,
    Json(mut req): Json<BridgeAddTaskRequest>,
) -> impl IntoResponse {
    // Defense-in-depth: arbitrary external websites calling localhost:16889 cannot start silent
    // background downloads or flood the desktop app — enforce rate limiting and always require confirmation.
    if !is_trusted_bridge_origin(&headers) {
        let mut rate = state
            .web_origin_rate
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if rate.0.elapsed() >= Duration::from_secs(60) {
            rate.0 = Instant::now();
            rate.1 = 0;
        }
        if rate.1 >= 15 {
            return (
                StatusCode::TOO_MANY_REQUESTS,
                Json(serde_json::json!({
                    "ok": false,
                    "error": "外部网页请求过于频繁，请稍后再试"
                })),
            )
                .into_response();
        }
        rate.1 += 1;
        req.prompt_confirm = true;
    }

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

#[cfg(target_os = "windows")]
#[link(name = "user32")]
extern "system" {
    fn GetClipboardSequenceNumber() -> u32;
}

/// On Windows, reads the lock-free Win32 clipboard sequence counter without opening the clipboard
/// handle (zero interference with Excel/Photoshop/IDEs while idle).
fn clipboard_sequence_number() -> Option<u32> {
    #[cfg(target_os = "windows")]
    {
        Some(unsafe { GetClipboardSequenceNumber() })
    }
    #[cfg(not(target_os = "windows"))]
    {
        None
    }
}

fn spawn_clipboard_watcher(app_handle: AppHandle, manager: Arc<DownloadManager>) {
    tauri::async_runtime::spawn(async move {
        let mut last_seq = clipboard_sequence_number();
        let mut last_seen = app_handle.clipboard().read_text().unwrap_or_default();
        let mut interval = tokio::time::interval(Duration::from_millis(600));

        loop {
            interval.tick().await;
            let (clipboard_monitor, clipboard_auto_popup) = manager.clipboard_flags();
            if !clipboard_monitor {
                continue;
            }

            if let Some(seq) = clipboard_sequence_number() {
                if last_seq == Some(seq) {
                    continue;
                }
                last_seq = Some(seq);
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

            if clipboard_auto_popup {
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

    let launch_args: Vec<String> = std::env::args().skip(1).collect();
    let start_silent = launch_args.iter().any(|a| a == "--silent" || a == "--minimized");
    let openable_args: Vec<String> = launch_args
        .iter()
        .filter(|a| !a.starts_with("--"))
        .cloned()
        .collect();

    // Single-instance check: if PikRush is already running, wake its window & hand off .torrent/magnet args
    if try_forward_to_running_instance(&openable_args) {
        info!("Forwarded launch args to existing PikRush instance; exiting duplicate process");
        return;
    }

    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_clipboard_manager::init())
        .setup(move |app| {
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

            // Honor silent autostart into system tray when launched with `--silent`
            if start_silent && openable_args.is_empty() {
                if let Some(window) = app.get_webview_window("main") {
                    let _ = window.hide();
                }
            }

            // Start built-in browser extension & single-instance RPC bridge on 127.0.0.1:16889
            spawn_extension_bridge(app.handle().clone(), manager.clone());

            // Store cold-start `.torrent` / `magnet:` arguments so `frontend_ready` drains them the
            // instant React listeners mount (with a 3s safety fallback if WebView loads unusually slowly).
            let pending_open_args = Arc::new(StdMutex::new(openable_args.clone()));
            if !openable_args.is_empty() {
                let app_init = app.handle().clone();
                let pending_fallback = pending_open_args.clone();
                tauri::async_runtime::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(3000)).await;
                    let remaining = {
                        let mut guard = pending_fallback
                            .lock()
                            .unwrap_or_else(|e| e.into_inner());
                        std::mem::take(&mut *guard)
                    };
                    if !remaining.is_empty() {
                        handle_external_args(&app_init, &remaining);
                    }
                });
            }

            // Forward live snapshots to frontend, update tray tooltip speed, drive Windows taskbar
            // progress bar, and emit task-completed / all-downloads-completed notifications
            let mut rx = manager.subscribe();
            let app_handle = app.handle().clone();
            let mgr_watch = manager.clone();
            tauri::async_runtime::spawn(async move {
                let mut prev_statuses: HashMap<String, TaskStatus> = HashMap::new();
                let mut prev_in_flight: u32 = 0;
                let mut initialized = false;
                let mut last_bar_active = false;
                let mut last_tray_tip = String::new();

                while let Ok(snapshot) = rx.recv().await {
                    let _ = app_handle.emit("download-snapshot", &snapshot);

                    if let Some(tray) = app_handle.tray_by_id("pikrush-tray") {
                        let tip = if snapshot.stats.active_count > 0 {
                            format!(
                                "PikRush · ↓ {} · {} 个任务进行中",
                                format_speed_short(snapshot.stats.download_speed),
                                snapshot.stats.active_count
                            )
                        } else if snapshot.stats.dht_peers > 0 {
                            let eng = if snapshot.stats.bt_engine_name == "aria2" {
                                "aria2 加密引擎"
                            } else {
                                "DHT"
                            };
                            format!(
                                "PikRush · 待命中 ({eng} · {} 节点)",
                                snapshot.stats.dht_peers
                            )
                        } else {
                            "PikRush · 极速待命中".to_string()
                        };
                        if tip != last_tray_tip {
                            let _ = tray.set_tooltip(Some(tip.clone()));
                            last_tray_tip = tip;
                        }
                    }

                    // Update Windows taskbar progress bar
                    if let Some(window) = app_handle.get_webview_window("main") {
                        if snapshot.stats.active_count > 0 {
                            let active_tasks: Vec<&DownloadTask> = snapshot
                                .tasks
                                .iter()
                                .filter(|t| {
                                    matches!(
                                        t.status,
                                        TaskStatus::Downloading | TaskStatus::FetchingMeta
                                    )
                                })
                                .collect();
                            let total_b: u64 = active_tasks.iter().map(|t| t.total_bytes).sum();
                            let done_b: u64 =
                                active_tasks.iter().map(|t| t.downloaded_bytes).sum();
                            let pct = if total_b > 0 {
                                ((done_b as f64 / total_b as f64) * 100.0).clamp(0.0, 100.0)
                                    as u64
                            } else {
                                let sum_p: f64 = active_tasks.iter().map(|t| t.progress).sum();
                                (sum_p / active_tasks.len().max(1) as f64).clamp(0.0, 100.0) as u64
                            };
                            let _ = window.set_progress_bar(ProgressBarState {
                                status: Some(ProgressBarStatus::Normal),
                                progress: Some(pct),
                            });
                            last_bar_active = true;
                        } else if last_bar_active {
                            let _ = window.set_progress_bar(ProgressBarState {
                                status: Some(ProgressBarStatus::None),
                                progress: None,
                            });
                            last_bar_active = false;
                        }
                    }

                    // Detect newly completed tasks and queue drain
                    let mut newly_completed = false;
                    if initialized {
                        for t in &snapshot.tasks {
                            if t.status == TaskStatus::Completed {
                                let was_done = matches!(
                                    prev_statuses.get(&t.id),
                                    Some(TaskStatus::Completed)
                                );
                                if !was_done {
                                    newly_completed = true;
                                    let _ = app_handle.emit(
                                        "task-completed",
                                        serde_json::json!({
                                            "id": t.id,
                                            "name": t.name,
                                            "file_path": t.file_path,
                                            "total_bytes": t.total_bytes,
                                        }),
                                    );
                                }
                            }
                        }
                    }

                    let cur_in_flight =
                        snapshot.stats.active_count + snapshot.stats.queued_count;
                    if initialized && prev_in_flight > 0 && cur_in_flight == 0 && newly_completed {
                        let post_action = mgr_watch.get_settings().await.post_complete_action;
                        let _ = app_handle.emit(
                            "all-downloads-completed",
                            serde_json::json!({
                                "action": post_action,
                                "completed_count": snapshot.stats.completed_count,
                            }),
                        );
                    }

                    prev_statuses.clear();
                    for t in &snapshot.tasks {
                        prev_statuses.insert(t.id.clone(), t.status);
                    }
                    prev_in_flight = cur_in_flight;
                    initialized = true;
                }
            });

            spawn_clipboard_watcher(app.handle().clone(), manager.clone());

            info!("PikRush Tauri desktop application initialized");
            app.manage(AppState {
                manager,
                pending_open_args,
            });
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
            frontend_ready,
            get_snapshot,
            check_duplicates,
            add_tasks,
            refresh_task_source,
            prioritize_task,
            verify_task_checksum,
            extract_task_archive,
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
            search_resources,
            test_search_gateway,
            list_webdav,
            test_webdav_profile,
            download_webdav_files,
            inspect_playlist,
            execute_power_action,
            open_url,
            open_path,
            reveal_in_folder,
            check_for_updates,
            install_online_update,
        ])
        .run(tauri::generate_context!())
        .expect("error while running PikRush Tauri application");
}
