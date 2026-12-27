use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use pikrush_core::{
    AddTaskRequest, AddTorrentBytesRequest, CheckMagnetsHealthRequest, DownloadManager,
    EngineSettings, RefreshTaskSourceRequest, TorrentPreviewRequest, TorrentSearchRequest,
    WebDavDownloadRequest, WebDavListRequest, WebDavProfile,
};
use serde::Deserialize;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use tower_http::cors::CorsLayer;
use tower_http::services::{ServeDir, ServeFile};
use tracing::info;

#[derive(Deserialize)]
struct DeleteQuery {
    #[serde(default)]
    delete_files: bool,
}

#[derive(Deserialize)]
struct UpdateFilesBody {
    only_files: Vec<usize>,
}

#[derive(Deserialize)]
struct CheckDuplicatesBody {
    source: String,
}

#[derive(Deserialize)]
struct ChecksumBody {
    #[serde(default)]
    expected: Option<String>,
}

#[derive(Deserialize)]
struct PlaylistBody {
    url: String,
}

#[derive(Deserialize)]
struct PowerActionBody {
    action: String,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "pikrush_core=info,pikrush_server=info,warn".into()),
        )
        .init();

    let data_dir = std::env::var("PIKRUSH_DATA_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            dirs::data_local_dir()
                .unwrap_or_else(|| PathBuf::from("."))
                .join("pikrush")
        });

    let dist_dir = std::env::var("PIKRUSH_DIST_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("dist"));

    let port: u16 = std::env::var("PIKRUSH_PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(16888);

    let manager = DownloadManager::new(data_dir).await?;

    let api = Router::new()
        .route("/snapshot", get(api_snapshot))
        .route("/tasks", post(api_add_tasks))
        .route("/tasks/check-duplicates", post(api_check_duplicates))
        .route("/tasks/refresh-source", post(api_refresh_task_source))
        .route("/tasks/torrent", post(api_add_torrent))
        .route("/tasks/torrent/preview", post(api_preview_torrent))
        .route("/tasks/pause-all", post(api_pause_all))
        .route("/tasks/resume-all", post(api_resume_all))
        .route("/tasks/clear-completed", post(api_clear_completed))
        .route("/tasks/{id}/pause", post(api_pause_task))
        .route("/tasks/{id}/resume", post(api_resume_task))
        .route("/tasks/{id}/retry", post(api_retry_task))
        .route("/tasks/{id}/prioritize", post(api_prioritize_task))
        .route("/tasks/{id}/checksum", post(api_verify_checksum))
        .route("/tasks/{id}/extract", post(api_extract_archive))
        .route("/tasks/{id}/files", put(api_update_torrent_files))
        .route("/tasks/{id}", delete(api_delete_task))
        .route("/search/torrents", post(api_search_torrents))
        .route("/search/check-magnets", post(api_check_magnets))
        .route("/webdav/list", post(api_webdav_list))
        .route("/webdav/test", post(api_webdav_test))
        .route("/webdav/download", post(api_webdav_download))
        .route("/playlist/inspect", post(api_inspect_playlist))
        .route("/system/power", post(api_power_action))
        .route("/settings", get(api_get_settings).put(api_update_settings))
        .route("/update/check", get(api_check_updates))
        .route("/ws", get(api_ws))
        .with_state(manager);

    let index_html = dist_dir.join("index.html");
    let static_service = ServeDir::new(&dist_dir).not_found_service(ServeFile::new(index_html));

    let app = Router::new()
        .nest("/api", api)
        .fallback_service(static_service)
        .layer(CorsLayer::permissive());

    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    info!("PikRush standalone server listening on http://{addr}");
    let listener = tokio::net::TcpListener::bind(addr).await?;
    axum::serve(listener, app).await?;
    Ok(())
}

async fn api_snapshot(State(mgr): State<Arc<DownloadManager>>) -> impl IntoResponse {
    Json(mgr.snapshot().await)
}

async fn api_check_duplicates(
    State(mgr): State<Arc<DownloadManager>>,
    Json(body): Json<CheckDuplicatesBody>,
) -> impl IntoResponse {
    Json(mgr.find_duplicates(&body.source).await)
}

async fn api_add_tasks(
    State(mgr): State<Arc<DownloadManager>>,
    Json(req): Json<AddTaskRequest>,
) -> impl IntoResponse {
    match mgr.add_tasks(req).await {
        Ok(tasks) => (StatusCode::OK, Json(serde_json::json!(tasks))).into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn api_add_torrent(
    State(mgr): State<Arc<DownloadManager>>,
    Json(req): Json<AddTorrentBytesRequest>,
) -> impl IntoResponse {
    match mgr.add_torrent_bytes(req).await {
        Ok(task) => (StatusCode::OK, Json(serde_json::json!(task))).into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn api_preview_torrent(
    State(mgr): State<Arc<DownloadManager>>,
    Json(req): Json<TorrentPreviewRequest>,
) -> impl IntoResponse {
    match mgr.preview_torrent_bytes(req).await {
        Ok(preview) => (StatusCode::OK, Json(serde_json::json!(preview))).into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn api_update_torrent_files(
    State(mgr): State<Arc<DownloadManager>>,
    Path(id): Path<String>,
    Json(body): Json<UpdateFilesBody>,
) -> impl IntoResponse {
    match mgr.update_torrent_files(&id, body.only_files).await {
        Ok(task) => (StatusCode::OK, Json(serde_json::json!(task))).into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn api_pause_task(
    State(mgr): State<Arc<DownloadManager>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    match mgr.pause_task(&id).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, e.to_string()).into_response(),
    }
}

async fn api_resume_task(
    State(mgr): State<Arc<DownloadManager>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    match mgr.resume_task(&id).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, e.to_string()).into_response(),
    }
}

async fn api_retry_task(
    State(mgr): State<Arc<DownloadManager>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    match mgr.retry_task(&id).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, e.to_string()).into_response(),
    }
}

async fn api_delete_task(
    State(mgr): State<Arc<DownloadManager>>,
    Path(id): Path<String>,
    Query(q): Query<DeleteQuery>,
) -> impl IntoResponse {
    match mgr.delete_task(&id, q.delete_files).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, e.to_string()).into_response(),
    }
}

async fn api_pause_all(State(mgr): State<Arc<DownloadManager>>) -> impl IntoResponse {
    let _ = mgr.pause_all().await;
    StatusCode::NO_CONTENT
}

async fn api_resume_all(State(mgr): State<Arc<DownloadManager>>) -> impl IntoResponse {
    let _ = mgr.resume_all().await;
    StatusCode::NO_CONTENT
}

async fn api_clear_completed(State(mgr): State<Arc<DownloadManager>>) -> impl IntoResponse {
    let _ = mgr.clear_completed().await;
    StatusCode::NO_CONTENT
}

async fn api_get_settings(State(mgr): State<Arc<DownloadManager>>) -> impl IntoResponse {
    Json(mgr.get_settings().await)
}

async fn api_update_settings(
    State(mgr): State<Arc<DownloadManager>>,
    Json(settings): Json<EngineSettings>,
) -> impl IntoResponse {
    match mgr.update_settings(settings).await {
        Ok(s) => (StatusCode::OK, Json(serde_json::json!(s))).into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn api_search_torrents(
    State(mgr): State<Arc<DownloadManager>>,
    Json(req): Json<TorrentSearchRequest>,
) -> impl IntoResponse {
    match mgr.search_torrents(req).await {
        Ok(res) => (StatusCode::OK, Json(serde_json::json!(res))).into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn api_check_magnets(
    State(mgr): State<Arc<DownloadManager>>,
    Json(req): Json<CheckMagnetsHealthRequest>,
) -> impl IntoResponse {
    match mgr.check_magnets_health(&req.sources).await {
        Ok(items) => (StatusCode::OK, Json(serde_json::json!(items))).into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn api_refresh_task_source(
    State(mgr): State<Arc<DownloadManager>>,
    Json(req): Json<RefreshTaskSourceRequest>,
) -> impl IntoResponse {
    match mgr.refresh_task_source(req).await {
        Ok(task) => (StatusCode::OK, Json(serde_json::json!(task))).into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn api_prioritize_task(
    State(mgr): State<Arc<DownloadManager>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    match mgr.prioritize_task(&id).await {
        Ok(task) => (StatusCode::OK, Json(serde_json::json!(task))).into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn api_verify_checksum(
    State(mgr): State<Arc<DownloadManager>>,
    Path(id): Path<String>,
    Json(body): Json<ChecksumBody>,
) -> impl IntoResponse {
    match mgr.verify_task_checksum(&id, body.expected).await {
        Ok(res) => (StatusCode::OK, Json(serde_json::json!(res))).into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn api_extract_archive(
    State(mgr): State<Arc<DownloadManager>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    match mgr.extract_task_archive(&id).await {
        Ok(res) => (StatusCode::OK, Json(serde_json::json!(res))).into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn api_webdav_list(
    State(mgr): State<Arc<DownloadManager>>,
    Json(req): Json<WebDavListRequest>,
) -> impl IntoResponse {
    match mgr.list_webdav(req).await {
        Ok(res) => (StatusCode::OK, Json(serde_json::json!(res))).into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn api_webdav_test(
    State(mgr): State<Arc<DownloadManager>>,
    Json(profile): Json<WebDavProfile>,
) -> impl IntoResponse {
    match mgr.test_webdav_profile(profile).await {
        Ok(res) => (StatusCode::OK, Json(serde_json::json!(res))).into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn api_webdav_download(
    State(mgr): State<Arc<DownloadManager>>,
    Json(req): Json<WebDavDownloadRequest>,
) -> impl IntoResponse {
    match mgr.download_webdav_files(req).await {
        Ok(tasks) => (StatusCode::OK, Json(serde_json::json!(tasks))).into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn api_inspect_playlist(
    State(mgr): State<Arc<DownloadManager>>,
    Json(body): Json<PlaylistBody>,
) -> impl IntoResponse {
    match mgr.inspect_playlist(&body.url).await {
        Ok(res) => (StatusCode::OK, Json(serde_json::json!(res))).into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn api_power_action(Json(body): Json<PowerActionBody>) -> impl IntoResponse {
    match pikrush_core::sys_utils::execute_system_power_action(&body.action) {
        Ok(()) => (StatusCode::OK, Json(serde_json::json!({ "ok": true }))).into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn api_check_updates(State(mgr): State<Arc<DownloadManager>>) -> impl IntoResponse {
    let settings = mgr.get_settings().await;
    match pikrush_core::updater::check_for_updates(
        &mgr.http_client(),
        &settings,
        env!("CARGO_PKG_VERSION"),
    )
    .await
    {
        Ok(info) => (StatusCode::OK, Json(serde_json::json!(info))).into_response(),
        Err(e) => (
            StatusCode::BAD_GATEWAY,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn api_ws(
    ws: WebSocketUpgrade,
    State(mgr): State<Arc<DownloadManager>>,
) -> impl IntoResponse {
    ws.on_upgrade(move |socket| handle_ws(socket, mgr))
}

async fn handle_ws(mut socket: WebSocket, mgr: Arc<DownloadManager>) {
    // Send initial snapshot immediately
    if let Ok(text) = serde_json::to_string(&mgr.snapshot().await) {
        if socket.send(Message::Text(text.into())).await.is_err() {
            return;
        }
    }

    let mut rx = mgr.subscribe();
    loop {
        tokio::select! {
            snap = rx.recv() => {
                match snap {
                    Ok(s) => {
                        if let Ok(text) = serde_json::to_string(&s) {
                            if socket.send(Message::Text(text.into())).await.is_err() {
                                break;
                            }
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(_) => break,
                }
            }
            msg = socket.recv() => {
                match msg {
                    Some(Ok(Message::Close(_))) | None => break,
                    _ => {}
                }
            }
        }
    }
}
