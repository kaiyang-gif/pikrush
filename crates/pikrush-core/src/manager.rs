use crate::aria2_engine::BtBackend;
use crate::hls_engine::{run_hls_download, try_ffmpeg_merge_av};
use crate::http_engine::{
    build_http_client, build_http_client_with_proxy, build_parallel_download_client,
    build_segments, ensure_unique_file_path_avoiding, filename_from_url, finalize_temp_file,
    normalize_special_download_url, part_path_for, probe_http_target, resolve_accelerated_url,
    resolve_part_path, run_http_download, sanitize_filename, HttpRunOutcome, LiveSegmentProgress,
};
use crate::model::{
    now_ms, AddTaskRequest, AddTorrentBytesRequest, DownloadTask, DuplicatePolicy,
    DuplicateTaskMatch, EngineSettings, EngineSnapshot, ExtractArchiveResult, FileChecksumResult,
    GlobalStats, PanSearchRequest, PanSearchResponse, PanTestConnectionRequest,
    PanTestConnectionResponse, PlaylistInspectResponse, RefreshTaskSourceRequest, TaskKind,
    TaskStatus, TorrentPreviewRequest, TorrentPreviewResponse, WebDavDownloadRequest,
    WebDavListRequest, WebDavListResponse, WebDavProfile,
};
use crate::ratelimit::RateLimiter;
use crate::storage::TaskStore;
use crate::sys_utils::{
    available_disk_space, categorize_filename, check_disk_space_for, compute_file_checksums,
    extract_zip_archive,
};
use crate::torrent_meta::{
    extract_and_normalize_info_hash, extract_magnet_trackers, fetch_cloud_torrent_meta,
    load_local_cached_torrent_meta, resolve_torrent_meta_url, save_local_cached_torrent_meta,
    CloudTorrentMetaResult, TORRENT_META_TIMEOUT_SECS,
};
use crate::webdav::{build_webdav_url, list_webdav_directory, webdav_auth_headers};
use crate::ytdlp_engine::{
    canonicalize_youtube_url, extract_youtube_video_id, find_ffmpeg_binary, inspect_playlist,
    is_ytdlp_url, prewarm_youtube_stream, run_ytdlp_download, YtDlpRunOutcome,
};
use anyhow::{anyhow, Context, Result};
use base64::Engine as _;
use reqwest::Client;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{broadcast, watch, Notify, RwLock};
use tracing::{error, info, warn};
use url::Url;
use uuid::Uuid;

struct ExitSignal(watch::Sender<bool>);

impl Drop for ExitSignal {
    fn drop(&mut self) {
        let _ = self.0.send(true);
    }
}

struct ActiveHttpRuntime {
    run_id: u64,
    cancel_tx: watch::Sender<bool>,
    exited_rx: watch::Receiver<bool>,
    progress: Arc<LiveSegmentProgress>,
    last_bytes: u64,
    last_tick: Instant,
    smoothed_speed: f64,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct QuickBridgeStats {
    pub active_count: u32,
    pub download_speed: u64,
    pub dht_peers: u32,
    pub bt_engine_name: String,
    pub cf_worker_active: bool,
}

const HTTP_CLIENT_CACHE_TTL: Duration = Duration::from_secs(120);

pub struct DownloadManager {
    store: Arc<TaskStore>,
    settings: RwLock<EngineSettings>,
    tasks: RwLock<HashMap<String, DownloadTask>>,
    http_runtimes: RwLock<HashMap<String, ActiveHttpRuntime>>,
    /// Cancellation handles for in-flight async `/torrent-meta` requests keyed by task_id.
    bt_meta_cancels: RwLock<HashMap<String, (u64, watch::Sender<bool>)>>,
    /// Sticky fallback hint shown while a magnet task falls back from cloud `/torrent-meta` to local DHT.
    bt_meta_fallback_notes: RwLock<HashMap<String, String>>,
    next_run_id: AtomicU64,
    http_client: Client,
    parallel_client_cache: RwLock<Option<(String, Instant, Client)>>,
    h2_client_cache: RwLock<Option<(String, Instant, Client)>>,
    search_client_cache: RwLock<Option<(String, Instant, Client)>>,
    rate_limiter: Arc<RateLimiter>,
    bt_engine: Arc<BtBackend>,
    bt_rebound_done: AtomicBool,
    bt_rebound_lock: tokio::sync::Mutex<()>,
    clipboard_monitor: AtomicBool,
    clipboard_auto_popup: AtomicBool,
    ticker_notify: Arc<Notify>,
    events_tx: broadcast::Sender<EngineSnapshot>,
    data_dir: PathBuf,
    bundled_bin_hint: Option<PathBuf>,
    disk_space_cache: RwLock<(Option<Instant>, u64, u64)>,
}

impl DownloadManager {
    pub async fn new(data_dir: PathBuf) -> Result<Arc<Self>> {
        Self::new_with_aria2_hint(data_dir, None).await
    }

    pub async fn new_with_aria2_hint(
        data_dir: PathBuf,
        bundled_aria2_hint: Option<PathBuf>,
    ) -> Result<Arc<Self>> {
        tokio::fs::create_dir_all(&data_dir).await?;
        let db_path = data_dir.join("pikrush.db");
        let store = Arc::new(TaskStore::open(&db_path)?);
        let settings = store.load_settings()?;
        tokio::fs::create_dir_all(&settings.download_dir).await.ok();
        if !settings.cache_dir.trim().is_empty() {
            tokio::fs::create_dir_all(settings.cache_dir.trim()).await.ok();
        }

        let http_client = build_http_client(&settings.user_agent)?;
        let rate_limiter = Arc::new(RateLimiter::new(settings.max_download_speed_bps));
        // Lazy on-demand BT backend: zero aria2c/librqbit startup latency and zero idle RAM on cold launch!
        let bt_engine = Arc::new(BtBackend::new_lazy(
            &data_dir,
            &settings,
            bundled_aria2_hint.as_deref(),
        ));

        let loaded_tasks = store.load_all_tasks()?;
        let mut task_map = HashMap::with_capacity(loaded_tasks.len());
        let mut has_active_bt = false;
        for mut task in loaded_tasks {
            if task.status == TaskStatus::Completed {
                // Reclaim stale auth headers/cookies & historical segment chunks for already-completed tasks
                task.headers.clear();
                task.segments.clear();
            }
            if task.kind == TaskKind::Torrent {
                if task.info_hash.as_deref().map(str::trim).unwrap_or("").is_empty() {
                    if let Some(hash) = extract_magnet_info_hash(&task.source) {
                        task.info_hash = Some(hash);
                    }
                }
                if matches!(
                    task.status,
                    TaskStatus::Downloading
                        | TaskStatus::FetchingMeta
                        | TaskStatus::Queued
                        | TaskStatus::Seeding
                ) {
                    has_active_bt = true;
                }
            }
            task_map.insert(task.id.clone(), task);
        }

        let clip_mon = settings.clipboard_monitor;
        let clip_pop = settings.clipboard_auto_popup;
        let (events_tx, _) = broadcast::channel(16);

        let manager = Arc::new(Self {
            store,
            settings: RwLock::new(settings),
            tasks: RwLock::new(task_map),
            http_runtimes: RwLock::new(HashMap::new()),
            bt_meta_cancels: RwLock::new(HashMap::new()),
            bt_meta_fallback_notes: RwLock::new(HashMap::new()),
            next_run_id: AtomicU64::new(1),
            http_client,
            parallel_client_cache: RwLock::new(None),
            h2_client_cache: RwLock::new(None),
            search_client_cache: RwLock::new(None),
            rate_limiter,
            bt_engine,
            bt_rebound_done: AtomicBool::new(false),
            bt_rebound_lock: tokio::sync::Mutex::new(()),
            clipboard_monitor: AtomicBool::new(clip_mon),
            clipboard_auto_popup: AtomicBool::new(clip_pop),
            ticker_notify: Arc::new(Notify::new()),
            events_tx,
            data_dir,
            bundled_bin_hint: bundled_aria2_hint,
            disk_space_cache: RwLock::new((None, 0, 0)),
        });

        // If the user left active/seeding BT tasks from the previous session, warm up aria2c/librqbit
        // asynchronously in the background so the desktop UI window still opens instantaneously!
        if has_active_bt {
            let mgr_bg = manager.clone();
            tokio::spawn(async move {
                if let Err(e) = mgr_bg.ensure_bt_ready().await {
                    warn!("background BT engine warmup failed: {e}");
                }
                mgr_bg.ticker_notify.notify_one();
            });
        }

        Self::spawn_ticker(manager.clone());
        Ok(manager)
    }

    /// Lock-free atomic read of clipboard watcher settings (avoids cloning `EngineSettings` in hot polling loops).
    pub fn clipboard_flags(&self) -> (bool, bool) {
        (
            self.clipboard_monitor.load(Ordering::Relaxed),
            self.clipboard_auto_popup.load(Ordering::Relaxed),
        )
    }

    /// Returns whether the background BT backend (`aria2c` / `librqbit`) is currently running.
    pub fn is_bt_started(&self) -> bool {
        self.bt_engine.is_started()
    }

    /// Lazily starts the BT engine (`aria2c` or `librqbit` fallback) on first BT demand, rebinds
    /// persisted SQLite torrent tasks, and purges orphaned GIDs from `aria2.session` (anti-duplicate self-healing).
    pub async fn ensure_bt_ready(&self) -> Result<()> {
        self.bt_engine.ensure_ready().await?;
        if self.bt_rebound_done.load(Ordering::Acquire) {
            return Ok(());
        }
        let _guard = self.bt_rebound_lock.lock().await;
        if self.bt_rebound_done.load(Ordering::Acquire) {
            return Ok(());
        }
        let bt_tasks: Vec<(String, Option<String>, TaskStatus)> = {
            let map = self.tasks.read().await;
            map.values()
                .filter(|t| t.kind == TaskKind::Torrent)
                .map(|t| (t.id.clone(), t.info_hash.clone(), t.status))
                .collect()
        };
        let mut known_bt_hashes = std::collections::HashSet::new();
        for (id, ih_opt, status) in bt_tasks {
            if let Some(hash) = ih_opt.filter(|h| !h.trim().is_empty()) {
                known_bt_hashes.insert(hash.to_ascii_lowercase());
                let rebound = self.bt_engine.try_rebind_by_info_hash(&id, &hash).await;
                if rebound
                    && matches!(
                        status,
                        TaskStatus::Paused | TaskStatus::Error | TaskStatus::Completed
                    )
                {
                    let _ = self.bt_engine.pause(&id).await;
                }
            }
        }
        self.bt_engine.prune_orphan_gids(&known_bt_hashes).await;
        self.bt_rebound_done.store(true, Ordering::Release);
        Ok(())
    }

    /// Hibernates the BT backend (`aria2c` / `librqbit`) when there are zero active, queued, or seeding
    /// torrent tasks, reclaiming ~25-45 MB of idle RAM while preserving `aria2.session` for instant wakeup.
    pub async fn suspend_bt_if_idle(&self) -> bool {
        if !self.bt_engine.is_started() {
            return false;
        }
        let has_bt_work = {
            let map = self.tasks.read().await;
            map.values().any(|t| {
                t.kind == TaskKind::Torrent
                    && matches!(
                        t.status,
                        TaskStatus::Downloading
                            | TaskStatus::FetchingMeta
                            | TaskStatus::Queued
                            | TaskStatus::Seeding
                    )
            })
        };
        if has_bt_work {
            return false;
        }
        let _guard = self.bt_rebound_lock.lock().await;
        if self.bt_engine.suspend_if_idle().await {
            self.bt_rebound_done.store(false, Ordering::Release);
            drop(_guard);
            self.emit_snapshot().await;
            true
        } else {
            false
        }
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    pub fn http_client(&self) -> Client {
        self.http_client.clone()
    }

    /// Returns a warm, connection-pooled parallel HTTP/1.1 client keyed by `(user_agent, proxy)` with a
    /// gentle TTL so consecutive downloads reuse TLS/TCP sockets while still picking up OS proxy toggles.
    pub async fn get_parallel_client(&self, user_agent: &str, proxy_opt: Option<&str>) -> Client {
        let key = format!("{user_agent}\0{}", proxy_opt.unwrap_or(""));
        {
            let guard = self.parallel_client_cache.read().await;
            if let Some((cached_key, ts, client)) = guard.as_ref() {
                if cached_key == &key && ts.elapsed() < HTTP_CLIENT_CACHE_TTL {
                    return client.clone();
                }
            }
        }
        let built = build_parallel_download_client(user_agent, proxy_opt)
            .unwrap_or_else(|_| self.http_client.clone());
        *self.parallel_client_cache.write().await = Some((key, Instant::now(), built.clone()));
        built
    }

    /// Returns a warm, connection-pooled HTTP/2-capable client keyed by `(user_agent, proxy)`.
    pub async fn get_h2_client(&self, user_agent: &str, proxy_opt: Option<&str>) -> Client {
        let key = format!("{user_agent}\0{}", proxy_opt.unwrap_or(""));
        {
            let guard = self.h2_client_cache.read().await;
            if let Some((cached_key, ts, client)) = guard.as_ref() {
                if cached_key == &key && ts.elapsed() < HTTP_CLIENT_CACHE_TTL {
                    return client.clone();
                }
            }
        }
        let built = build_http_client_with_proxy(user_agent, proxy_opt)
            .unwrap_or_else(|_| self.http_client.clone());
        *self.h2_client_cache.write().await = Some((key, Instant::now(), built.clone()));
        built
    }

    /// Returns a warm search gateway client (with zstd + gzip decompression) keyed by `user_agent`.
    async fn get_search_client(&self, user_agent: &str) -> Result<Client> {
        {
            let guard = self.search_client_cache.read().await;
            if let Some((cached_key, ts, client)) = guard.as_ref() {
                if cached_key == user_agent && ts.elapsed() < HTTP_CLIENT_CACHE_TTL {
                    return Ok(client.clone());
                }
            }
        }
        let built = crate::search_gateway::build_search_client(user_agent)?;
        *self.search_client_cache.write().await =
            Some((user_agent.to_string(), Instant::now(), built.clone()));
        Ok(built)
    }

    pub fn subscribe(&self) -> broadcast::Receiver<EngineSnapshot> {
        self.events_tx.subscribe()
    }

    pub async fn get_settings(&self) -> EngineSettings {
        self.settings.read().await.clone()
    }

    pub async fn update_settings(&self, mut next: EngineSettings) -> Result<EngineSettings> {
        next.http_threads = next.http_threads.clamp(1, 64);
        next.max_concurrent_downloads = next.max_concurrent_downloads.clamp(1, 32);
        next.max_retries = next.max_retries.min(20);
        next.disk_cache_mb = next.disk_cache_mb.clamp(8, 512);
        if next.download_dir.trim().is_empty() {
            next.download_dir = EngineSettings::default().download_dir;
        }
        next.cache_dir = next.cache_dir.trim().to_string();
        next.cf_worker_url = next.cf_worker_url.trim().trim_end_matches('/').to_string();
        next.cf_worker_token = next.cf_worker_token.trim().to_string();
        if !matches!(next.cf_worker_mode.as_str(), "off" | "domains" | "all") {
            next.cf_worker_mode = "domains".to_string();
        }
        next.search_api_url = next.search_api_url.trim().to_string();
        next.search_app_key = next.search_app_key.trim().to_string();
        next.search_timeout_secs = next.search_timeout_secs.clamp(5, 120);
        if !matches!(next.post_complete_action.as_str(), "none" | "sleep" | "shutdown") {
            next.post_complete_action = "none".to_string();
        }
        if next.quiet_mode_speed_bps == 0 {
            next.quiet_mode_speed_bps = 2 * 1024 * 1024;
        }
        tokio::fs::create_dir_all(&next.download_dir).await.ok();
        if !next.cache_dir.is_empty() {
            tokio::fs::create_dir_all(&next.cache_dir).await.ok();
        }

        self.store.save_settings(&next)?;
        self.clipboard_monitor
            .store(next.clipboard_monitor, Ordering::Relaxed);
        self.clipboard_auto_popup
            .store(next.clipboard_auto_popup, Ordering::Relaxed);
        self.rate_limiter.set_limit(next.max_download_speed_bps);
        self.bt_engine.update_cached_settings(&next).await;
        self.bt_engine
            .apply_limits(next.max_download_speed_bps, next.max_upload_speed_bps)
            .await;

        *self.settings.write().await = next.clone();
        // Invalidate cached disk space & HTTP client pools so updated UA/proxy/dirs apply immediately
        *self.disk_space_cache.write().await = (None, 0, 0);
        *self.parallel_client_cache.write().await = None;
        *self.h2_client_cache.write().await = None;
        *self.search_client_cache.write().await = None;
        self.emit_snapshot().await;
        Ok(next)
    }

    /// Queries the passwordless aggregated search gateway (`POST /search`) from the desktop backend.
    pub async fn search_resources(&self, req: PanSearchRequest) -> Result<PanSearchResponse> {
        let settings = self.settings.read().await.clone();
        let client = self.get_search_client(&settings.user_agent).await?;
        crate::search_gateway::search_gateway(
            &client,
            &settings.search_api_url,
            &settings.search_app_key,
            settings.search_timeout_secs,
            &req,
        )
        .await
    }

    /// Tests connectivity against the default or custom search gateway without echoing any App Key.
    pub async fn test_search_gateway(
        &self,
        req: PanTestConnectionRequest,
    ) -> Result<PanTestConnectionResponse> {
        let settings = self.settings.read().await.clone();
        let client = self.get_search_client(&settings.user_agent).await?;
        crate::search_gateway::test_search_gateway(&client, &req).await
    }

    /// Refreshes an expired HTTP/HLS download URL while preserving the existing `.pikrush.part`
    /// cache file and completed segment offsets (IDM-style expired-link resume).
    pub async fn refresh_task_source(
        self: &Arc<Self>,
        req: RefreshTaskSourceRequest,
    ) -> Result<DownloadTask> {
        let new_raw = req.new_source.trim();
        if !(new_raw.starts_with("http://") || new_raw.starts_with("https://")) {
            return Err(anyhow!("新下载地址必须是有效的 HTTP 或 HTTPS 链接"));
        }
        let normalized_new = normalize_special_download_url(new_raw);

        self.wait_and_cancel_existing_runtime(&req.task_id).await;

        let existing = self
            .tasks
            .read()
            .await
            .get(&req.task_id)
            .cloned()
            .ok_or_else(|| anyhow!("未找到任务 {}", req.task_id))?;

        if !matches!(existing.kind, TaskKind::Http | TaskKind::Hls) {
            return Err(anyhow!("仅 HTTP 直链或 HLS 任务支持更新下载地址续传"));
        }
        if existing.status == TaskStatus::Completed {
            return Err(anyhow!("该任务已完成，无需更新下载地址"));
        }

        let mut merged_headers = existing.headers.clone();
        if let Some(extra) = req.headers {
            for (k, v) in extra {
                if !v.trim().is_empty() {
                    merged_headers.insert(k, v);
                }
            }
        }

        let settings = self.settings.read().await.clone();
        let proxy_opt = (!settings.bt_proxy_url.trim().is_empty())
            .then_some(settings.bt_proxy_url.trim());

        let mut verified_url = normalized_new.clone();
        if existing.kind == TaskKind::Http {
            let client = self
                .get_parallel_client(&settings.user_agent, proxy_opt)
                .await;
            let mut probe_headers = merged_headers.clone();
            let (eff_url, used_cf) =
                resolve_accelerated_url(&normalized_new, &mut probe_headers, &settings);
            let probe = probe_http_target(
                &client,
                &eff_url,
                Some(&existing.name),
                &probe_headers,
            )
            .await
            .with_context(|| "验证新下载地址失败，请确认新链接有效且未过期")?;

            if existing.total_bytes > 0
                && probe.total_bytes > 0
                && probe.total_bytes != existing.total_bytes
            {
                return Err(anyhow!(
                    "新链接文件体积（{}）与原任务（{}）不一致，已阻止替换以防损坏已下载内容",
                    crate::sys_utils::format_bytes_human(probe.total_bytes),
                    crate::sys_utils::format_bytes_human(existing.total_bytes),
                ));
            }
            if existing.downloaded_bytes > 0 && !probe.supports_range {
                return Err(anyhow!(
                    "新下载地址不支持 Range 断点续传，无法衔接已下载的 {} 进度",
                    crate::sys_utils::format_bytes_human(existing.downloaded_bytes),
                ));
            }
            if !used_cf {
                verified_url = probe.final_url;
                merged_headers = probe.effective_headers;
            }
        }

        let updated = {
            let mut map = self.tasks.write().await;
            let t = map
                .get_mut(&req.task_id)
                .ok_or_else(|| anyhow!("任务已不存在"))?;
            t.source = verified_url;
            t.headers = merged_headers;
            t.retry_count = 0;
            t.error_message = None;
            t.status_note = Some("已更新下载地址，正在衔接断点继续下载...".to_string());
            t.status = TaskStatus::Queued;
            t.updated_at = now_ms();
            t.clone()
        };

        self.store.upsert_task(&updated)?;
        self.schedule_queued_tasks().await;
        self.emit_snapshot().await;
        Ok(updated)
    }

    /// Boosts a task's queue priority above all existing tasks and immediately schedules it if queued/paused.
    pub async fn prioritize_task(self: &Arc<Self>, id: &str) -> Result<DownloadTask> {
        let updated = {
            let mut map = self.tasks.write().await;
            let max_prio = map.values().map(|t| t.priority).max().unwrap_or(0);
            let t = map
                .get_mut(id)
                .ok_or_else(|| anyhow!("未找到任务 {id}"))?;
            t.priority = max_prio.saturating_add(1);
            if matches!(t.status, TaskStatus::Paused | TaskStatus::Error) {
                t.status = TaskStatus::Queued;
                t.error_message = None;
                t.retry_count = 0;
            }
            t.updated_at = now_ms();
            t.clone()
        };
        self.store.upsert_task(&updated)?;
        self.schedule_queued_tasks().await;
        self.emit_snapshot().await;
        Ok(updated)
    }

    /// Computes SHA-256 & MD5 checksums for a completed task file and optionally verifies against an expected hash.
    pub async fn verify_task_checksum(
        &self,
        task_id: &str,
        expected: Option<String>,
    ) -> Result<FileChecksumResult> {
        let task = self
            .tasks
            .read()
            .await
            .get(task_id)
            .cloned()
            .ok_or_else(|| anyhow!("未找到任务 {task_id}"))?;
        let file_path = task
            .file_path
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| anyhow!("该任务尚无落盘文件路径"))?;
        compute_file_checksums(PathBuf::from(file_path), expected).await
    }

    /// Safely extracts a completed `.zip` archive task into a sibling folder `<stem>/`.
    pub async fn extract_task_archive(&self, task_id: &str) -> Result<ExtractArchiveResult> {
        let task = self
            .tasks
            .read()
            .await
            .get(task_id)
            .cloned()
            .ok_or_else(|| anyhow!("未找到任务 {task_id}"))?;
        let file_path = task
            .file_path
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| anyhow!("该任务尚无落盘文件路径"))?;
        let res = extract_zip_archive(PathBuf::from(file_path)).await?;
        {
            let mut map = self.tasks.write().await;
            if let Some(t) = map.get_mut(task_id) {
                t.status_note = Some(format!(
                    "已解压 {} 个文件 → {}",
                    res.extracted_files, res.output_dir
                ));
                t.updated_at = now_ms();
                let _ = self.store.upsert_task(t);
            }
        }
        self.emit_snapshot().await;
        Ok(res)
    }

    /// Lists entries inside a saved WebDAV / Alist / NAS profile directory.
    pub async fn list_webdav(&self, req: WebDavListRequest) -> Result<WebDavListResponse> {
        let settings = self.settings.read().await.clone();
        let profile = settings
            .webdav_profiles
            .iter()
            .find(|p| p.id == req.profile_id)
            .cloned()
            .ok_or_else(|| anyhow!("未找到对应的 WebDAV 挂载配置"))?;
        let proxy_opt = (!settings.bt_proxy_url.trim().is_empty())
            .then_some(settings.bt_proxy_url.trim());
        let client = self.get_h2_client(&settings.user_agent, proxy_opt).await;
        list_webdav_directory(&client, &profile, &req.path).await
    }

    /// Tests a WebDAV profile connection before saving.
    pub async fn test_webdav_profile(&self, profile: WebDavProfile) -> Result<WebDavListResponse> {
        let settings = self.settings.read().await.clone();
        let proxy_opt = (!settings.bt_proxy_url.trim().is_empty())
            .then_some(settings.bt_proxy_url.trim());
        let client = self.get_h2_client(&settings.user_agent, proxy_opt).await;
        list_webdav_directory(&client, &profile, "/").await
    }

    /// Queues one or more remote WebDAV files for 16-thread accelerated HTTP download with Basic Auth headers.
    pub async fn download_webdav_files(
        self: &Arc<Self>,
        req: WebDavDownloadRequest,
    ) -> Result<Vec<DownloadTask>> {
        if req.paths.is_empty() {
            return Err(anyhow!("请至少选择一个要下载的云端文件"));
        }
        let settings = self.settings.read().await.clone();
        let profile = settings
            .webdav_profiles
            .iter()
            .find(|p| p.id == req.profile_id)
            .cloned()
            .ok_or_else(|| anyhow!("未找到对应的 WebDAV 挂载配置"))?;
        let auth_headers = webdav_auth_headers(&profile);
        let mut created_all = Vec::new();
        for rel in req.paths {
            let trimmed = rel.trim();
            if trimmed.is_empty() {
                continue;
            }
            let url = build_webdav_url(&profile, trimmed, false)?;
            let name = trimmed
                .rsplit('/')
                .next()
                .filter(|s| !s.is_empty())
                .map(sanitize_filename);
            let tasks = self
                .add_tasks(AddTaskRequest {
                    source: url,
                    save_dir: req.save_dir.clone(),
                    file_name: name,
                    threads: Some(settings.http_threads),
                    start_immediately: Some(true),
                    headers: if auth_headers.is_empty() {
                        None
                    } else {
                        Some(auth_headers.clone())
                    },
                    ..Default::default()
                })
                .await?;
            created_all.extend(tasks);
        }
        Ok(created_all)
    }

    /// Inspects a YouTube / video-site playlist or channel URL to list selectable video items.
    pub async fn inspect_playlist(&self, url: &str) -> Result<PlaylistInspectResponse> {
        let settings = self.settings.read().await.clone();
        let proxy_opt = (!settings.bt_proxy_url.trim().is_empty())
            .then_some(settings.bt_proxy_url.trim());
        let client = self.get_h2_client(&settings.user_agent, proxy_opt).await;
        inspect_playlist(
            &client,
            url,
            &settings,
            &self.data_dir,
            self.bundled_bin_hint.as_deref(),
        )
        .await
    }

    pub async fn list_tasks(&self) -> Vec<DownloadTask> {
        let map = self.tasks.read().await;
        let mut items: Vec<DownloadTask> = map.values().cloned().collect();
        items.sort_by(|a, b| {
            b.priority
                .cmp(&a.priority)
                .then_with(|| b.created_at.cmp(&a.created_at))
        });
        items
    }

    /// Zero-clone lightweight stats for high-frequency extension `/api/ping` health checks
    /// (skips cloning the task list and skips disk free-space syscalls).
    pub async fn quick_stats(&self) -> QuickBridgeStats {
        let mut active_count = 0u32;
        let mut download_speed = 0u64;
        {
            let map = self.tasks.read().await;
            for t in map.values() {
                if matches!(t.status, TaskStatus::Downloading | TaskStatus::FetchingMeta) {
                    active_count += 1;
                    download_speed = download_speed.saturating_add(t.download_speed);
                }
            }
        }
        let cf_worker_active = {
            let settings = self.settings.read().await;
            !settings.cf_worker_url.trim().is_empty() && settings.cf_worker_mode != "off"
        };
        let (_, dht_peers) = self.bt_engine.dht_status();
        let bt_engine_name = self.bt_engine.engine_name().to_string();
        QuickBridgeStats {
            active_count,
            download_speed,
            dht_peers,
            bt_engine_name,
            cf_worker_active,
        }
    }

    async fn cached_disk_free_bytes(&self, download_dir: &str, cache_dir: &str) -> (u64, u64) {
        {
            let guard = self.disk_space_cache.read().await;
            if let Some(ts) = guard.0 {
                if ts.elapsed() < Duration::from_secs(5) {
                    return (guard.1, guard.2);
                }
            }
        }
        let dl_free = available_disk_space(Path::new(download_dir)).unwrap_or(0);
        let cache_free = if !cache_dir.trim().is_empty() {
            available_disk_space(Path::new(cache_dir.trim())).unwrap_or(0)
        } else {
            0
        };
        *self.disk_space_cache.write().await = (Some(Instant::now()), dl_free, cache_free);
        (dl_free, cache_free)
    }

    pub async fn snapshot(&self) -> EngineSnapshot {
        let tasks = self.list_tasks().await;
        let (
            download_dir,
            cache_dir,
            max_download_speed_bps,
            cf_worker_active,
        ) = {
            let settings = self.settings.read().await;
            (
                settings.download_dir.clone(),
                settings.cache_dir.clone(),
                settings.max_download_speed_bps,
                !settings.cf_worker_url.trim().is_empty() && settings.cf_worker_mode != "off",
            )
        };
        let (dht_enabled, dht_peers) = self.bt_engine.dht_status();
        let (upnp_mapped, upnp_status, bt_listen_port) = self.bt_engine.upnp_status();
        let bt_engine_name = self.bt_engine.engine_name().to_string();
        let (disk_free_bytes, cache_disk_free_bytes) =
            self.cached_disk_free_bytes(&download_dir, &cache_dir).await;

        let mut download_speed = 0u64;
        let mut upload_speed = 0u64;
        let mut active_count = 0u32;
        let mut queued_count = 0u32;
        let mut completed_count = 0u32;
        let mut paused_count = 0u32;
        let mut error_count = 0u32;

        for t in &tasks {
            match t.status {
                TaskStatus::Downloading | TaskStatus::FetchingMeta => {
                    active_count += 1;
                    download_speed = download_speed.saturating_add(t.download_speed);
                    upload_speed = upload_speed.saturating_add(t.upload_speed);
                }
                TaskStatus::Seeding => {
                    completed_count += 1;
                    upload_speed = upload_speed.saturating_add(t.upload_speed);
                }
                TaskStatus::Queued => queued_count += 1,
                TaskStatus::Completed => completed_count += 1,
                TaskStatus::Paused => paused_count += 1,
                TaskStatus::Error => error_count += 1,
            }
        }

        EngineSnapshot {
            tasks,
            stats: GlobalStats {
                download_speed,
                upload_speed,
                active_count,
                queued_count,
                completed_count,
                paused_count,
                error_count,
                dht_enabled,
                dht_peers,
                speed_limit_bps: max_download_speed_bps,
                bt_engine_name,
                cf_worker_active,
                disk_free_bytes,
                cache_disk_free_bytes,
                upnp_status,
                upnp_mapped,
                bt_listen_port,
            },
        }
    }

    pub async fn find_duplicates(&self, raw_source: &str) -> Vec<DuplicateTaskMatch> {
        let lines: Vec<String> = raw_source
            .lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .collect();
        if lines.is_empty() {
            return Vec::new();
        }

        let map = self.tasks.read().await;
        let mut matches = Vec::new();
        let mut seen_task_ids = std::collections::HashSet::new();

        for raw_line in lines {
            let Ok((_, normalized_source, _)) = classify_source(&raw_line) else {
                continue;
            };
            let info_hash = extract_magnet_info_hash(&normalized_source)
                .or_else(|| extract_magnet_info_hash(&raw_line));
            let key = canonical_source_key(&normalized_source);

            let best = map
                .values()
                .filter(|t| task_matches_source(t, &key, info_hash.as_deref()))
                .max_by_key(|t| t.updated_at);

            if let Some(existing) = best {
                if seen_task_ids.insert(existing.id.clone()) {
                    matches.push(DuplicateTaskMatch {
                        input_source: raw_line,
                        normalized_source,
                        existing_task_id: existing.id.clone(),
                        existing_name: existing.name.clone(),
                        existing_status: existing.status,
                        existing_progress: existing.progress,
                        existing_total_bytes: existing.total_bytes,
                        existing_downloaded_bytes: existing.downloaded_bytes,
                        existing_file_path: existing.file_path.clone(),
                    });
                }
            }
        }

        matches
    }

    async fn find_matching_task_ids(
        &self,
        normalized_source: &str,
        info_hash: Option<&str>,
    ) -> Vec<DownloadTask> {
        let key = canonical_source_key(normalized_source);
        let map = self.tasks.read().await;
        let mut matched: Vec<DownloadTask> = map
            .values()
            .filter(|t| task_matches_source(t, &key, info_hash))
            .cloned()
            .collect();
        matched.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        matched
    }

    pub async fn add_tasks(self: &Arc<Self>, req: AddTaskRequest) -> Result<Vec<DownloadTask>> {
        let lines: Vec<String> = req
            .source
            .lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .collect();

        if lines.is_empty() {
            return Err(anyhow!("请输入至少一个有效的下载链接或磁力链接"));
        }

        let settings = self.settings.read().await.clone();
        let save_dir = req
            .save_dir
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| settings.download_dir.clone());
        tokio::fs::create_dir_all(&save_dir).await.ok();

        let threads = req
            .threads
            .unwrap_or(settings.http_threads)
            .clamp(1, 64);
        let start_immediately = req.start_immediately.unwrap_or(true);
        let duplicate_policy = req.duplicate_policy.unwrap_or(DuplicatePolicy::Rename);
        let multiple = lines.len() > 1;

        let mut created = Vec::new();
        for raw_line in lines {
            let (kind, normalized_source, initial_name) = classify_source(&raw_line)?;
            let info_hash = extract_magnet_info_hash(&normalized_source)
                .or_else(|| extract_magnet_info_hash(&raw_line));

            let existing_matches = self
                .find_matching_task_ids(&normalized_source, info_hash.as_deref())
                .await;
            if let Some(primary) = existing_matches.first() {
                match duplicate_policy {
                    DuplicatePolicy::Skip => {
                        info!(source = %normalized_source, existing_id = %primary.id, "Skipping duplicate download link");
                        continue;
                    }
                    DuplicatePolicy::ResumeExisting => {
                        if matches!(primary.status, TaskStatus::Paused | TaskStatus::Error) {
                            let _ = self.resume_task(&primary.id).await;
                        }
                        if let Some(refreshed) = self.tasks.read().await.get(&primary.id).cloned() {
                            created.push(refreshed);
                        }
                        continue;
                    }
                    DuplicatePolicy::Overwrite => {
                        for old in &existing_matches {
                            info!(existing_id = %old.id, "Overwriting existing duplicate download task");
                            let _ = self.delete_task(&old.id, true).await;
                        }
                    }
                    DuplicatePolicy::Rename => {
                        if kind == TaskKind::Torrent {
                            // BitTorrent / aria2 enforces a single active session per InfoHash:
                            // reuse & resume/retry the existing task instead of spawning a colliding row.
                            if start_immediately
                                && matches!(primary.status, TaskStatus::Paused | TaskStatus::Error)
                            {
                                let _ = self.resume_task(&primary.id).await;
                            }
                            if let Some(refreshed) =
                                self.tasks.read().await.get(&primary.id).cloned()
                            {
                                created.push(refreshed);
                            }
                            continue;
                        }
                    }
                }
            }

            let name = if !multiple {
                req.file_name
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .map(sanitize_filename)
                    .unwrap_or(initial_name)
            } else {
                initial_name
            };

            let headers = req.headers.clone().unwrap_or_default();
            let audio_url = if !multiple {
                req.audio_url.clone().filter(|s| !s.trim().is_empty())
            } else {
                None
            };
            let quality = if !multiple {
                req.quality.clone().filter(|s| !s.trim().is_empty())
            } else {
                None
            };
            let download_subtitles = req
                .download_subtitles
                .unwrap_or(settings.download_subtitles);
            let embed_thumbnail = req.embed_thumbnail.unwrap_or(settings.embed_thumbnail);

            // Auto-categorize YouTube / HLS tasks immediately into 视频/ or 音频/ when enabled
            let effective_save_dir = if settings.auto_categorize
                && matches!(kind, TaskKind::YtDlp | TaskKind::Hls)
            {
                let cat = if quality
                    .as_deref()
                    .map(|q| q.eq_ignore_ascii_case("audio") || q.eq_ignore_ascii_case("m4a"))
                    .unwrap_or(false)
                {
                    "音频"
                } else {
                    "视频"
                };
                let p = Path::new(&save_dir);
                if p.file_name().and_then(|s| s.to_str()) == Some(cat) {
                    save_dir.clone()
                } else {
                    let sub = p.join(cat);
                    tokio::fs::create_dir_all(&sub).await.ok();
                    sub.to_string_lossy().to_string()
                }
            } else {
                save_dir.clone()
            };

            let ts = now_ms();
            let task = DownloadTask {
                id: Uuid::new_v4().to_string(),
                kind,
                name,
                source: normalized_source,
                save_dir: effective_save_dir,
                file_path: None,
                temp_path: None,
                status: if start_immediately {
                    TaskStatus::Queued
                } else {
                    TaskStatus::Paused
                },
                total_bytes: 0,
                downloaded_bytes: 0,
                uploaded_bytes: 0,
                download_speed: 0,
                upload_speed: 0,
                eta_seconds: None,
                progress: 0.0,
                threads,
                peers_live: 0,
                peers_seen: 0,
                supports_range: false,
                segments: Vec::new(),
                files: Vec::new(),
                info_hash,
                headers,
                audio_url,
                quality,
                status_note: None,
                priority: 0,
                download_subtitles,
                embed_thumbnail,
                retry_count: 0,
                max_retries: settings.max_retries,
                error_message: None,
                created_at: ts,
                updated_at: ts,
                completed_at: None,
            };

            self.store.upsert_task(&task)?;
            self.tasks.write().await.insert(task.id.clone(), task.clone());
            created.push(task);
        }

        self.schedule_queued_tasks().await;
        self.emit_snapshot().await;
        Ok(created)
    }

    pub async fn preview_torrent_bytes(
        &self,
        req: TorrentPreviewRequest,
    ) -> Result<TorrentPreviewResponse> {
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(req.content_base64.trim())
            .context("invalid base64 torrent payload")?;
        self.bt_engine
            .preview_torrent_bytes(bytes, &req.file_name)
            .await
    }

    pub async fn add_torrent_bytes(
        self: &Arc<Self>,
        req: AddTorrentBytesRequest,
    ) -> Result<DownloadTask> {
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(req.content_base64.trim())
            .context("invalid base64 torrent payload")?;

        let settings = self.settings.read().await.clone();
        let save_dir = req
            .save_dir
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| settings.download_dir.clone());
        tokio::fs::create_dir_all(&save_dir).await.ok();

        // Pre-check disk space for selected `.torrent` files before adding to BT engine
        if settings.disk_space_check {
            if let Ok(meta) = librqbit::torrent_from_bytes(&bytes) {
                let needed_bytes: u64 = if let Some(ref only) = req.only_files {
                    if let Some(ref files) = meta.info.data.files {
                        files
                            .iter()
                            .enumerate()
                            .filter(|(i, _)| only.contains(i))
                            .fold(0u64, |acc, (_, f)| acc.saturating_add(f.length))
                    } else {
                        meta.info.data.length.unwrap_or(0)
                    }
                } else if let Some(len) = meta.info.data.length {
                    len
                } else if let Some(ref files) = meta.info.data.files {
                    files.iter().fold(0u64, |acc, f| acc.saturating_add(f.length))
                } else {
                    0
                };
                check_disk_space_for(Path::new(&save_dir), needed_bytes, "目标磁盘")?;
            }
        }

        let start_immediately = req.start_immediately.unwrap_or(true);
        let task_id = Uuid::new_v4().to_string();

        // Save a copy of the .torrent file inside data_dir/torrents for clean retries
        let torrents_dir = self.data_dir.join("torrents");
        tokio::fs::create_dir_all(&torrents_dir).await.ok();
        let stored_torrent = torrents_dir.join(format!("{task_id}.torrent"));
        tokio::fs::write(&stored_torrent, &bytes).await?;

        self.ensure_bt_ready().await?;
        let snap = self
            .bt_engine
            .add_torrent_bytes(
                &task_id,
                bytes,
                &save_dir,
                !start_immediately,
                req.only_files,
            )
            .await?;

        let ts = now_ms();
        let mut task = DownloadTask {
            id: task_id,
            kind: TaskKind::Torrent,
            name: snap.name.unwrap_or_else(|| {
                req.file_name
                    .trim_end_matches(".torrent")
                    .to_string()
            }),
            source: stored_torrent.to_string_lossy().to_string(),
            save_dir: save_dir.clone(),
            file_path: Some(save_dir.clone()),
            temp_path: None,
            status: if start_immediately {
                if snap.finished {
                    TaskStatus::Completed
                } else {
                    TaskStatus::Downloading
                }
            } else {
                TaskStatus::Paused
            },
            total_bytes: snap.total_bytes,
            downloaded_bytes: snap.downloaded_bytes,
            uploaded_bytes: snap.uploaded_bytes,
            download_speed: snap.download_speed,
            upload_speed: snap.upload_speed,
            eta_seconds: None,
            progress: 0.0,
            threads: snap.peers_live,
            peers_live: snap.peers_live,
            peers_seen: snap.peers_seen,
            supports_range: true,
            segments: Vec::new(),
            files: snap.files,
            info_hash: Some(snap.info_hash),
            headers: HashMap::new(),
            audio_url: None,
            quality: None,
            status_note: None,
            priority: 0,
            download_subtitles: false,
            embed_thumbnail: false,
            retry_count: 0,
            max_retries: settings.max_retries,
            error_message: snap.error,
            created_at: ts,
            updated_at: ts,
            completed_at: if snap.finished { Some(ts) } else { None },
        };
        task.recompute_progress();

        self.store.upsert_task(&task)?;
        self.tasks.write().await.insert(task.id.clone(), task.clone());
        self.ticker_notify.notify_one();
        self.emit_snapshot().await;
        Ok(task)
    }

    pub async fn update_torrent_files(
        self: &Arc<Self>,
        task_id: &str,
        only_files: Vec<usize>,
    ) -> Result<DownloadTask> {
        self.ensure_bt_ready().await?;
        let snap = self.bt_engine.update_only_files(task_id, &only_files).await?;
        let updated = {
            let mut map = self.tasks.write().await;
            let Some(t) = map.get_mut(task_id) else {
                return Err(anyhow!("task not found: {task_id}"));
            };
            t.total_bytes = snap.total_bytes;
            t.downloaded_bytes = snap.downloaded_bytes;
            t.files = snap.files;
            t.updated_at = now_ms();
            if snap.finished && t.status != TaskStatus::Paused {
                t.status = TaskStatus::Completed;
                if t.completed_at.is_none() {
                    t.completed_at = Some(t.updated_at);
                }
            } else if !snap.finished && t.status == TaskStatus::Completed {
                t.status = TaskStatus::Paused;
                t.completed_at = None;
            }
            t.recompute_progress();
            t.clone()
        };

        self.store.upsert_task(&updated)?;
        self.emit_snapshot().await;
        Ok(updated)
    }

    async fn wait_and_cancel_existing_runtime(&self, id: &str) {
        let exited_opt = {
            let rts = self.http_runtimes.read().await;
            if let Some(rt) = rts.get(id) {
                let _ = rt.cancel_tx.send(true);
                Some(rt.exited_rx.clone())
            } else {
                None
            }
        };
        if let Some(mut rx) = exited_opt {
            if !*rx.borrow() {
                let _ = tokio::time::timeout(Duration::from_secs(3), async {
                    while !*rx.borrow() {
                        if rx.changed().await.is_err() {
                            break;
                        }
                    }
                })
                .await;
            }
        }
    }

    pub async fn pause_task(self: &Arc<Self>, id: &str) -> Result<()> {
        let kind = {
            let map = self.tasks.read().await;
            let Some(task) = map.get(id) else {
                return Err(anyhow!("task not found: {id}"));
            };
            task.kind
        };

        match kind {
            TaskKind::Http | TaskKind::Hls | TaskKind::YtDlp => {
                self.wait_and_cancel_existing_runtime(id).await;
            }
            TaskKind::Torrent => {
                self.cancel_bt_meta_fetch(id).await;
                let _ = self.bt_engine.pause(id).await;
            }
        }

        let updated = {
            let mut map = self.tasks.write().await;
            if let Some(task) = map.get_mut(id) {
                if task.status != TaskStatus::Completed {
                    task.status = TaskStatus::Paused;
                    task.download_speed = 0;
                    task.upload_speed = 0;
                    task.eta_seconds = None;
                    task.status_note = None;
                    task.updated_at = now_ms();
                }
                Some(task.clone())
            } else {
                None
            }
        };

        if let Some(t) = updated {
            let _ = self.store.upsert_task(&t);
        }

        self.schedule_queued_tasks().await;
        self.emit_snapshot().await;
        Ok(())
    }

    pub async fn resume_task(self: &Arc<Self>, id: &str) -> Result<()> {
        self.bt_meta_fallback_notes.write().await.remove(id);
        let updated = {
            let mut map = self.tasks.write().await;
            let Some(task) = map.get_mut(id) else {
                return Err(anyhow!("task not found: {id}"));
            };
            if task.status == TaskStatus::Completed {
                return Ok(());
            }
            task.status = TaskStatus::Queued;
            task.error_message = None;
            task.status_note = None;
            task.updated_at = now_ms();
            task.clone()
        };

        let _ = self.store.upsert_task(&updated);
        self.schedule_queued_tasks().await;
        self.emit_snapshot().await;
        Ok(())
    }

    pub async fn retry_task(self: &Arc<Self>, id: &str) -> Result<()> {
        self.bt_meta_fallback_notes.write().await.remove(id);
        let updated = {
            let mut map = self.tasks.write().await;
            let Some(task) = map.get_mut(id) else {
                return Err(anyhow!("task not found: {id}"));
            };
            task.status = TaskStatus::Queued;
            task.retry_count = 0;
            task.error_message = None;
            task.status_note = None;
            task.updated_at = now_ms();
            task.clone()
        };
        let _ = self.store.upsert_task(&updated);
        self.schedule_queued_tasks().await;
        self.emit_snapshot().await;
        Ok(())
    }

    pub async fn delete_task(self: &Arc<Self>, id: &str, delete_files: bool) -> Result<()> {
        // Wait for active HTTP/HLS/yt-dlp workers to flush & close file handles first (prevents Windows lock errors on overwrite/delete)
        self.wait_and_cancel_existing_runtime(id).await;
        self.cancel_bt_meta_fetch(id).await;
        let removed = self.tasks.write().await.remove(id);
        self.http_runtimes.write().await.remove(id);

        if let Some(task) = removed {
            match task.kind {
                TaskKind::Torrent => {
                    let ih = task
                        .info_hash
                        .clone()
                        .or_else(|| extract_magnet_info_hash(&task.source));
                    let _ = self
                        .bt_engine
                        .delete_with_hash(id, ih.as_deref(), delete_files)
                        .await;
                    // Remove stored .torrent copy if it was inside data_dir/torrents
                    if task.source.ends_with(".torrent") && Path::new(&task.source).starts_with(&self.data_dir) {
                        let _ = tokio::fs::remove_file(&task.source).await;
                    }
                }
                TaskKind::Http | TaskKind::Hls | TaskKind::YtDlp => {
                    if let Some(ref tp) = task.temp_path {
                        let _ = tokio::fs::remove_file(tp).await;
                    }
                    if let Some(ref fp) = task.file_path {
                        let path = PathBuf::from(fp);
                        let part = part_path_for(&path);
                        let _ = tokio::fs::remove_file(&part).await;
                        if delete_files {
                            let _ = tokio::fs::remove_file(&path).await;
                        }
                    }
                }
            }
        }

        let _ = self.store.delete_task(id);
        self.schedule_queued_tasks().await;
        self.emit_snapshot().await;
        Ok(())
    }

    pub async fn pause_all(self: &Arc<Self>) -> Result<()> {
        let ids: Vec<String> = {
            let map = self.tasks.read().await;
            map.values()
                .filter(|t| matches!(t.status, TaskStatus::Downloading | TaskStatus::FetchingMeta | TaskStatus::Queued))
                .map(|t| t.id.clone())
                .collect()
        };
        for id in ids {
            let _ = self.pause_task(&id).await;
        }
        Ok(())
    }

    pub async fn resume_all(self: &Arc<Self>) -> Result<()> {
        let ids: Vec<String> = {
            let map = self.tasks.read().await;
            map.values()
                .filter(|t| matches!(t.status, TaskStatus::Paused | TaskStatus::Error))
                .map(|t| t.id.clone())
                .collect()
        };
        for id in ids {
            let _ = self.resume_task(&id).await;
        }
        Ok(())
    }

    pub async fn clear_completed(self: &Arc<Self>) -> Result<()> {
        let ids: Vec<String> = {
            let map = self.tasks.read().await;
            map.values()
                .filter(|t| t.status == TaskStatus::Completed)
                .map(|t| t.id.clone())
                .collect()
        };
        for id in ids {
            let _ = self.delete_task(&id, false).await;
        }
        Ok(())
    }

    pub async fn shutdown(&self) {
        for (_, rt) in self.http_runtimes.read().await.iter() {
            let _ = rt.cancel_tx.send(true);
        }
        self.bt_engine.stop().await;
    }

    async fn schedule_queued_tasks(self: &Arc<Self>) {
        let (max_concurrent, cloud_torrent_meta) = {
            let s = self.settings.read().await;
            (s.max_concurrent_downloads as usize, s.cloud_torrent_meta)
        };

        let to_start: Vec<DownloadTask> = {
            let mut map = self.tasks.write().await;
            let active_count = map
                .values()
                .filter(|t| t.status.is_active())
                .count();

            if active_count >= max_concurrent {
                return;
            }

            let slots = max_concurrent - active_count;
            let mut queued: Vec<(i32, i64, String)> = map
                .values()
                .filter(|t| t.status == TaskStatus::Queued)
                .map(|t| (t.priority, t.created_at, t.id.clone()))
                .collect();
            queued.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));

            let mut started = Vec::new();
            for (_, _, id) in queued.into_iter().take(slots) {
                if let Some(task) = map.get_mut(&id) {
                    task.status = TaskStatus::FetchingMeta;
                    task.error_message = None;
                    let is_fresh_magnet = task.kind == TaskKind::Torrent
                        && task.total_bytes == 0
                        && task.files.is_empty()
                        && extract_and_normalize_info_hash(&task.source).is_some();
                    task.status_note = if is_fresh_magnet && cloud_torrent_meta {
                        Some("正在云端秒拉种子元数据...".to_string())
                    } else {
                        None
                    };
                    task.updated_at = now_ms();
                    started.push(task.clone());
                }
            }
            started
        };

        if !to_start.is_empty() {
            self.ticker_notify.notify_one();
        }
        for task in to_start {
            let _ = self.store.upsert_task(&task);
            match task.kind {
                TaskKind::Http => self.spawn_http_task(task),
                TaskKind::Hls => self.spawn_hls_task(task),
                TaskKind::YtDlp => self.spawn_ytdlp_task(task),
                TaskKind::Torrent => self.spawn_torrent_task(task),
            }
        }
    }

    /// Triggers a lightweight background pre-resolve for a YouTube watch URL (triggered on hover over
    /// the browser floating download pill) so clicking Download starts 16-thread transfer instantaneously!
    pub async fn prewarm_youtube(
        &self,
        url: String,
        quality: Option<String>,
        headers: HashMap<String, String>,
    ) -> bool {
        if !is_ytdlp_url(&url) {
            return false;
        }
        let settings = self.settings.read().await.clone();
        prewarm_youtube_stream(
            url,
            quality,
            headers,
            settings,
            self.data_dir.clone(),
            self.bundled_bin_hint.clone(),
        )
        .await
    }

    fn spawn_ytdlp_task(self: &Arc<Self>, task: DownloadTask) {
        let mgr = self.clone();
        tokio::spawn(async move {
            let task_id = task.id.clone();
            mgr.wait_and_cancel_existing_runtime(&task_id).await;

            let task = match mgr.tasks.read().await.get(&task_id).cloned() {
                Some(t) if !matches!(t.status, TaskStatus::Paused | TaskStatus::Completed) => t,
                _ => return,
            };

            let run_id = mgr.next_run_id.fetch_add(1, Ordering::Relaxed);
            let (cancel_tx, cancel_rx) = watch::channel(false);
            let (exited_tx, exited_rx) = watch::channel(false);
            let _exit_signal = ExitSignal(exited_tx);
            let progress = Arc::new(LiveSegmentProgress::new(Vec::new(), task.total_bytes));
            progress
                .downloaded_bytes
                .store(task.downloaded_bytes, Ordering::Relaxed);

            {
                let mut rts = mgr.http_runtimes.write().await;
                rts.insert(
                    task_id.clone(),
                    ActiveHttpRuntime {
                        run_id,
                        cancel_tx,
                        exited_rx,
                        progress: progress.clone(),
                        last_bytes: task.downloaded_bytes,
                        last_tick: Instant::now(),
                        smoothed_speed: 0.0,
                    },
                );
            }

            {
                let mut map = mgr.tasks.write().await;
                if let Some(t) = map.get_mut(&task_id) {
                    if t.status == TaskStatus::Paused {
                        drop(map);
                        let mut rts = mgr.http_runtimes.write().await;
                        if rts.get(&task_id).map(|r| r.run_id) == Some(run_id) {
                            rts.remove(&task_id);
                        }
                        return;
                    }
                    t.status = TaskStatus::Downloading;
                    t.status_note = Some("正在初始化 YouTube 高速下载引擎...".to_string());
                    t.updated_at = now_ms();
                    let _ = mgr.store.upsert_task(t);
                } else {
                    let mut rts = mgr.http_runtimes.write().await;
                    if rts.get(&task_id).map(|r| r.run_id) == Some(run_id) {
                        rts.remove(&task_id);
                    }
                    return;
                }
            }
            mgr.emit_snapshot().await;

            let mut settings_snap = mgr.settings.read().await.clone();
            settings_snap.download_subtitles = task.download_subtitles;
            settings_snap.embed_thumbnail = task.embed_thumbnail;
            let mgr_note = mgr.clone();
            let tid_note = task_id.clone();
            let on_status = move |msg: &str| {
                let m = mgr_note.clone();
                let tid = tid_note.clone();
                let note = if msg.trim().is_empty() {
                    None
                } else {
                    Some(msg.to_string())
                };
                tokio::spawn(async move {
                    let mut map = m.tasks.write().await;
                    if let Some(t) = map.get_mut(&tid) {
                        if t.status_note != note {
                            t.status_note = note;
                            t.updated_at = now_ms();
                        }
                    }
                    drop(map);
                    m.emit_snapshot().await;
                });
            };

            let custom_proxy = settings_snap.bt_proxy_url.trim();
            let custom_proxy_opt = if custom_proxy.is_empty() {
                None
            } else {
                Some(custom_proxy)
            };
            let tool_client = mgr
                .get_h2_client(&settings_snap.user_agent, custom_proxy_opt)
                .await;

            let result = run_ytdlp_download(
                tool_client,
                task.source.clone(),
                PathBuf::from(&task.save_dir),
                task.name.clone(),
                task.quality.clone(),
                task.headers.clone(),
                settings_snap,
                mgr.data_dir.clone(),
                mgr.bundled_bin_hint.clone(),
                progress.clone(),
                cancel_rx,
                on_status,
            )
            .await;

            let final_downloaded = progress.downloaded_bytes.load(Ordering::Relaxed);
            let final_total = progress.total_bytes.load(Ordering::Relaxed);
            let final_segments = progress.snapshot_segments();
            let still_owner = {
                let mut rts = mgr.http_runtimes.write().await;
                if rts.get(&task_id).map(|r| r.run_id) == Some(run_id) {
                    rts.remove(&task_id);
                    true
                } else {
                    false
                }
            };
            if !still_owner {
                return;
            }

            match result {
                Ok(YtDlpRunOutcome::Completed {
                    file_path,
                    total_bytes,
                }) => {
                    let final_name = file_path
                        .file_name()
                        .map(|s| s.to_string_lossy().to_string())
                        .unwrap_or_else(|| task.name.clone());
                    let ts = now_ms();
                    let updated = {
                        let mut map = mgr.tasks.write().await;
                        if let Some(t) = map.get_mut(&task_id) {
                            t.name = final_name;
                            t.file_path = Some(file_path.to_string_lossy().to_string());
                            t.total_bytes = total_bytes;
                            t.downloaded_bytes = total_bytes;
                            t.download_speed = 0;
                            t.eta_seconds = None;
                            t.status_note = None;
                            t.segments.clear();
                            t.headers.clear();
                            t.status = TaskStatus::Completed;
                            t.progress = 100.0;
                            t.completed_at = Some(ts);
                            t.updated_at = ts;
                            Some(t.clone())
                        } else {
                            None
                        }
                    };
                    if let Some(t) = updated {
                        let _ = mgr.store.upsert_task(&t);
                    }
                    mgr.schedule_queued_tasks().await;
                    mgr.emit_snapshot().await;
                }
                Ok(YtDlpRunOutcome::Paused) => {
                    let updated = {
                        let mut map = mgr.tasks.write().await;
                        if let Some(t) = map.get_mut(&task_id) {
                            t.downloaded_bytes = final_downloaded;
                            if final_total > 0 {
                                t.total_bytes = final_total;
                            }
                            if !final_segments.is_empty() {
                                t.segments = final_segments;
                            }
                            t.download_speed = 0;
                            t.eta_seconds = None;
                            t.status_note = None;
                            t.status = TaskStatus::Paused;
                            t.updated_at = now_ms();
                            t.recompute_progress();
                            Some(t.clone())
                        } else {
                            None
                        }
                    };
                    if let Some(t) = updated {
                        let _ = mgr.store.upsert_task(&t);
                    }
                    mgr.emit_snapshot().await;
                }
                Err(e) => {
                    {
                        let mut map = mgr.tasks.write().await;
                        if let Some(t) = map.get_mut(&task_id) {
                            t.status_note = None;
                        }
                    }
                    mgr.handle_task_error(&task_id, e.to_string()).await;
                }
            }
        });
    }

    fn spawn_hls_task(self: &Arc<Self>, task: DownloadTask) {
        let mgr = self.clone();
        tokio::spawn(async move {
            let task_id = task.id.clone();
            mgr.wait_and_cancel_existing_runtime(&task_id).await;

            let task = match mgr.tasks.read().await.get(&task_id).cloned() {
                Some(t) if !matches!(t.status, TaskStatus::Paused | TaskStatus::Completed) => t,
                _ => return,
            };

            let run_id = mgr.next_run_id.fetch_add(1, Ordering::Relaxed);
            let (cancel_tx, cancel_rx) = watch::channel(false);
            let (exited_tx, exited_rx) = watch::channel(false);
            let _exit_signal = ExitSignal(exited_tx);
            let progress = Arc::new(LiveSegmentProgress::new(Vec::new(), 0));

            {
                let mut rts = mgr.http_runtimes.write().await;
                rts.insert(
                    task_id.clone(),
                    ActiveHttpRuntime {
                        run_id,
                        cancel_tx,
                        exited_rx,
                        progress: progress.clone(),
                        last_bytes: 0,
                        last_tick: Instant::now(),
                        smoothed_speed: 0.0,
                    },
                );
            }

            {
                let mut map = mgr.tasks.write().await;
                if let Some(t) = map.get_mut(&task_id) {
                    if t.status == TaskStatus::Paused {
                        drop(map);
                        let mut rts = mgr.http_runtimes.write().await;
                        if rts.get(&task_id).map(|r| r.run_id) == Some(run_id) {
                            rts.remove(&task_id);
                        }
                        return;
                    }
                    t.status = TaskStatus::Downloading;
                    t.updated_at = now_ms();
                    let _ = mgr.store.upsert_task(t);
                } else {
                    let mut rts = mgr.http_runtimes.write().await;
                    if rts.get(&task_id).map(|r| r.run_id) == Some(run_id) {
                        rts.remove(&task_id);
                    }
                    return;
                }
            }
            mgr.emit_snapshot().await;

            let settings_snap = mgr.settings.read().await.clone();
            let custom_proxy = settings_snap.bt_proxy_url.trim();
            let custom_proxy_opt = if custom_proxy.is_empty() {
                None
            } else {
                Some(custom_proxy)
            };
            let hls_client = mgr
                .get_parallel_client(&settings_snap.user_agent, custom_proxy_opt)
                .await;
            let ffmpeg_bin = find_ffmpeg_binary(mgr.bundled_bin_hint.as_deref(), &mgr.data_dir);
            let result = run_hls_download(
                hls_client,
                task.source.clone(),
                PathBuf::from(&task.save_dir),
                task.name.clone(),
                task.threads,
                task.max_retries,
                task.headers.clone(),
                settings_snap,
                ffmpeg_bin,
                progress.clone(),
                mgr.rate_limiter.clone(),
                cancel_rx,
            )
            .await;

            let still_owner = {
                let mut rts = mgr.http_runtimes.write().await;
                if rts.get(&task_id).map(|r| r.run_id) == Some(run_id) {
                    rts.remove(&task_id);
                    true
                } else {
                    false
                }
            };
            if !still_owner {
                return;
            }

            match result {
                Ok(HttpRunOutcome::Completed { file_path, total_bytes }) => {
                    let final_name = file_path
                        .file_name()
                        .map(|s| s.to_string_lossy().to_string())
                        .unwrap_or_else(|| task.name.clone());
                    let ts = now_ms();
                    let updated = {
                        let mut map = mgr.tasks.write().await;
                        if let Some(t) = map.get_mut(&task_id) {
                            t.name = final_name;
                            t.file_path = Some(file_path.to_string_lossy().to_string());
                            t.total_bytes = total_bytes;
                            t.downloaded_bytes = total_bytes;
                            t.download_speed = 0;
                            t.eta_seconds = None;
                            t.segments.clear();
                            t.headers.clear();
                            t.status = TaskStatus::Completed;
                            t.progress = 100.0;
                            t.completed_at = Some(ts);
                            t.updated_at = ts;
                            Some(t.clone())
                        } else {
                            None
                        }
                    };
                    if let Some(t) = updated {
                        let _ = mgr.store.upsert_task(&t);
                    }
                    mgr.schedule_queued_tasks().await;
                    mgr.emit_snapshot().await;
                }
                Ok(HttpRunOutcome::Paused) => {
                    let updated = {
                        let mut map = mgr.tasks.write().await;
                        if let Some(t) = map.get_mut(&task_id) {
                            t.download_speed = 0;
                            t.eta_seconds = None;
                            t.status = TaskStatus::Paused;
                            t.updated_at = now_ms();
                            Some(t.clone())
                        } else {
                            None
                        }
                    };
                    if let Some(t) = updated {
                        let _ = mgr.store.upsert_task(&t);
                    }
                    mgr.emit_snapshot().await;
                }
                Err(e) => {
                    mgr.handle_task_error(&task_id, format!("HLS 视频下载失败: {e}"))
                        .await;
                }
            }
        });
    }

    fn spawn_http_task(self: &Arc<Self>, task: DownloadTask) {
        let mgr = self.clone();
        tokio::spawn(async move {
            let task_id = task.id.clone();
            // Ensure any previous run for this task has flushed & exited before reading segment checkpoints
            mgr.wait_and_cancel_existing_runtime(&task_id).await;
            let task = match mgr.tasks.read().await.get(&task_id).cloned() {
                Some(t) if !matches!(t.status, TaskStatus::Paused | TaskStatus::Completed) => t,
                _ => return,
            };

            let run_id = mgr.next_run_id.fetch_add(1, Ordering::Relaxed);
            let settings_snap = mgr.settings.read().await.clone();
            let custom_proxy = settings_snap.bt_proxy_url.trim();
            let custom_proxy_opt = if custom_proxy.is_empty() {
                None
            } else {
                Some(custom_proxy)
            };

            // Reuse warm IDM/MDM-grade parallel HTTP/1.1 multi-TCP client pool (zero TLS-config rebuilds
            // per task while still refreshing on settings changes or TTL for Clash/v2rayN proxy switches).
            let mut active_client = mgr
                .get_parallel_client(&settings_snap.user_agent, custom_proxy_opt)
                .await;
            let ua_for_h2 = settings_snap.user_agent.clone();
            let proxy_for_h2 = custom_proxy_opt.map(|s| s.to_string());

            let normalized_origin = normalize_special_download_url(&task.source);
            let mut custom_headers = task.headers.clone();
            let (mut effective_source, mut accelerated) =
                resolve_accelerated_url(&normalized_origin, &mut custom_headers, &settings_snap);
            if accelerated {
                info!(task_id = %task_id, origin = %normalized_origin, "Accelerating HTTP download via Cloudflare Worker");
            }
            let audio_url = task.audio_url.clone();
            let (cancel_tx, cancel_rx) = watch::channel(false);
            let (exited_tx, exited_rx) = watch::channel(false);
            let _exit_signal = ExitSignal(exited_tx);

            // Helper: probe via parallel HTTP/1.1 client (1-RTT), bypassing CF Worker on error,
            // and lazily falling back to HTTP/2 only if a rare origin rejects HTTP/1.1.
            let probe_with_cf_fallback = |h1_client: Client,
                                          ua_h2: String,
                                          proxy_h2: Option<String>,
                                          mgr_h2: Arc<DownloadManager>,
                                          eff_url: String,
                                          orig_url: String,
                                          is_accel: bool,
                                          pref_name: Option<String>,
                                          eff_hdrs: HashMap<String, String>,
                                          orig_hdrs: HashMap<String, String>| async move {
                match probe_http_target(&h1_client, &eff_url, pref_name.as_deref(), &eff_hdrs).await {
                    Ok(info) => Ok((info, is_accel, h1_client)),
                    Err(e) if is_accel => {
                        warn!(
                            origin = %orig_url,
                            err = %e,
                            "Cloudflare Worker probe failed; automatically bypassing Worker to download direct"
                        );
                        match probe_http_target(&h1_client, &orig_url, pref_name.as_deref(), &orig_hdrs)
                            .await
                        {
                            Ok(direct) => Ok((direct, false, h1_client)),
                            Err(_) => {
                                let h2_client = mgr_h2
                                    .get_h2_client(&ua_h2, proxy_h2.as_deref())
                                    .await;
                                let direct_h2 = probe_http_target(
                                    &h2_client,
                                    &orig_url,
                                    pref_name.as_deref(),
                                    &orig_hdrs,
                                )
                                .await?;
                                Ok((direct_h2, false, h2_client))
                            }
                        }
                    }
                    Err(h1_err) => {
                        let h2_client = mgr_h2
                            .get_h2_client(&ua_h2, proxy_h2.as_deref())
                            .await;
                        match probe_http_target(&h2_client, &eff_url, pref_name.as_deref(), &eff_hdrs)
                            .await
                        {
                            Ok(info) => {
                                info!(url = %eff_url, "Origin required HTTP/2 fallback during probe");
                                Ok((info, is_accel, h2_client))
                            }
                            Err(_) => Err(h1_err),
                        }
                    }
                }
            };

            // Probe if we don't yet have target file / verified resumable part file
            let (final_url, target_path, part_path, total_bytes, supports_range, segments, working_headers) =
                if let Some(ref existing_fp) = task.file_path {
                    let fp = PathBuf::from(existing_fp);
                    let existing_part = task
                        .temp_path
                        .as_deref()
                        .filter(|s| !s.trim().is_empty())
                        .map(PathBuf::from)
                        .unwrap_or_else(|| part_path_for(&fp));
                    let part_valid = !task.segments.is_empty()
                        && task.total_bytes > 0
                        && tokio::fs::metadata(&existing_part)
                            .await
                            .map(|m| m.len() == task.total_bytes)
                            .unwrap_or(false);

                    if part_valid {
                        info!(
                            task_id = %task_id,
                            part = %existing_part.display(),
                            downloaded = task.downloaded_bytes,
                            total = task.total_bytes,
                            "Resuming HTTP download from verified segment checkpoint"
                        );
                        (
                            effective_source.clone(),
                            fp,
                            existing_part,
                            task.total_bytes,
                            task.supports_range,
                            task.segments.clone(),
                            custom_headers.clone(),
                        )
                    } else {
                        match probe_with_cf_fallback(
                            active_client.clone(),
                            ua_for_h2.clone(),
                            proxy_for_h2.clone(),
                            mgr.clone(),
                            effective_source.clone(),
                            normalized_origin.clone(),
                            accelerated,
                            Some(task.name.clone()),
                            custom_headers.clone(),
                            task.headers.clone(),
                        )
                        .await
                        {
                            Ok((info, used_accel, chosen_client)) => {
                                accelerated = used_accel;
                                active_client = chosen_client;
                                let segs = build_segments(info.total_bytes, task.threads, info.supports_range);
                                let pp = resolve_part_path(&fp, &task_id, &settings_snap.cache_dir);
                                (
                                    info.final_url,
                                    fp,
                                    pp,
                                    info.total_bytes,
                                    info.supports_range,
                                    segs,
                                    info.effective_headers,
                                )
                            }
                            Err(e) => {
                                mgr.handle_task_error(&task_id, format!("连接目标失败: {e}")).await;
                                return;
                            }
                        }
                    }
                } else {
                    let auto_name = classify_source(&normalized_origin).ok().map(|(_, _, n)| n);
                    let custom_name = if auto_name.as_deref() == Some(task.name.as_str()) {
                        None
                    } else {
                        Some(task.name.clone())
                    };
                    match probe_with_cf_fallback(
                        active_client.clone(),
                        ua_for_h2.clone(),
                        proxy_for_h2.clone(),
                        mgr.clone(),
                        effective_source.clone(),
                        normalized_origin.clone(),
                        accelerated,
                        custom_name,
                        custom_headers.clone(),
                        task.headers.clone(),
                    )
                    .await
                    {
                        Ok((info, used_accel, chosen_client)) => {
                            accelerated = used_accel;
                            active_client = chosen_client;
                            let reserved: Vec<String> = mgr
                                .tasks
                                .read()
                                .await
                                .values()
                                .filter(|other| other.id != task_id)
                                .filter_map(|other| other.file_path.clone())
                                .collect();
                            let save_dir_buf = if settings_snap.auto_categorize {
                                if let Some(cat) = categorize_filename(&info.file_name) {
                                    let base = Path::new(&task.save_dir);
                                    if base.file_name().and_then(|s| s.to_str()) == Some(cat) {
                                        base.to_path_buf()
                                    } else {
                                        let sub = base.join(cat);
                                        tokio::fs::create_dir_all(&sub).await.ok();
                                        sub
                                    }
                                } else {
                                    PathBuf::from(&task.save_dir)
                                }
                            } else {
                                PathBuf::from(&task.save_dir)
                            };
                            let fp = ensure_unique_file_path_avoiding(
                                &save_dir_buf,
                                &info.file_name,
                                &reserved,
                            );
                            let pp = resolve_part_path(&fp, &task_id, &settings_snap.cache_dir);
                            let segs = build_segments(info.total_bytes, task.threads, info.supports_range);
                            (
                                info.final_url,
                                fp,
                                pp,
                                info.total_bytes,
                                info.supports_range,
                                segs,
                                info.effective_headers,
                            )
                        }
                        Err(e) => {
                            mgr.handle_task_error(&task_id, format!("解析 HTTP 资源失败: {e}")).await;
                            return;
                        }
                    }
                };

            let _ = &mut effective_source;
            let final_name = target_path
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| task.name.clone());

            let progress = Arc::new(LiveSegmentProgress::new(segments.clone(), total_bytes));
            let initial_downloaded = progress.downloaded_bytes.load(Ordering::Relaxed);

            // Pre-check available disk space on both cache drive and target drive before writing!
            if settings_snap.disk_space_check && total_bytes > 0 {
                let remaining = total_bytes.saturating_sub(initial_downloaded);
                if let Some(cache_parent) = part_path.parent() {
                    if let Err(e) = check_disk_space_for(cache_parent, remaining, "缓存磁盘") {
                        mgr.handle_task_error(&task_id, e.to_string()).await;
                        return;
                    }
                }
                if let Some(target_parent) = target_path.parent() {
                    if part_path.parent() != Some(target_parent) {
                        if let Err(e) = check_disk_space_for(target_parent, total_bytes, "目标磁盘") {
                            mgr.handle_task_error(&task_id, e.to_string()).await;
                            return;
                        }
                    }
                }
            }

            // Register live runtime
            {
                let mut rts = mgr.http_runtimes.write().await;
                rts.insert(
                    task_id.clone(),
                    ActiveHttpRuntime {
                        run_id,
                        cancel_tx,
                        exited_rx,
                        progress: progress.clone(),
                        last_bytes: initial_downloaded,
                        last_tick: Instant::now(),
                        smoothed_speed: 0.0,
                    },
                );
            }

            // Update task metadata to Downloading
            {
                let mut map = mgr.tasks.write().await;
                if let Some(t) = map.get_mut(&task_id) {
                    if t.status == TaskStatus::Paused {
                        drop(map);
                        let mut rts = mgr.http_runtimes.write().await;
                        if rts.get(&task_id).map(|r| r.run_id) == Some(run_id) {
                            rts.remove(&task_id);
                        }
                        return;
                    }
                    t.name = final_name;
                    // Preserve original normalized source URL when accelerated via Cloudflare Worker so UI & resume stay clean
                    if !accelerated {
                        t.source = final_url.clone();
                        t.headers = working_headers.clone();
                    } else if normalized_origin != task.source {
                        t.source = normalized_origin.clone();
                    }
                    t.file_path = Some(target_path.to_string_lossy().to_string());
                    t.temp_path = Some(part_path.to_string_lossy().to_string());
                    t.total_bytes = total_bytes;
                    t.supports_range = supports_range;
                    t.segments = segments;
                    t.status = TaskStatus::Downloading;
                    t.updated_at = now_ms();
                    t.recompute_progress();
                    let _ = mgr.store.upsert_task(t);
                } else {
                    let mut rts = mgr.http_runtimes.write().await;
                    if rts.get(&task_id).map(|r| r.run_id) == Some(run_id) {
                        rts.remove(&task_id);
                    }
                    return;
                }
            }
            mgr.emit_snapshot().await;

            // If a separate DASH audio track was provided (e.g. Bilibili highest quality),
            // download the audio track CONCURRENTLY alongside the video track so it is already
            // ready for instant lossless ffmpeg muxing the moment video completes!
            let audio_bg = audio_url.as_ref().map(|a_url| {
                let cache_root = if !settings_snap.cache_dir.trim().is_empty() {
                    PathBuf::from(settings_snap.cache_dir.trim())
                } else {
                    PathBuf::from(&task.save_dir)
                };
                let audio_tmp = cache_root.join(format!(
                    ".pikrush_audio_{}.m4a",
                    uuid::Uuid::new_v4().simple()
                ));
                let audio_part = part_path_for(&audio_tmp);
                let a_url_owned = a_url.clone();
                let a_client = active_client.clone();
                let a_headers_orig = task.headers.clone();
                let a_settings = settings_snap.clone();
                let a_retries = task.max_retries;
                let a_limiter = mgr.rate_limiter.clone();
                let a_cancel = cancel_rx.clone();
                let cleanup_tmp = audio_tmp.clone();
                let cleanup_part = audio_part.clone();

                let handle = tokio::spawn(async move {
                    let mut a_headers = a_headers_orig;
                    let (eff_a_url, _) =
                        resolve_accelerated_url(&a_url_owned, &mut a_headers, &a_settings);
                    let Ok(a_probe) = probe_http_target(
                        &a_client,
                        &eff_a_url,
                        Some("audio.m4a"),
                        &a_headers,
                    )
                    .await
                    else {
                        return None;
                    };
                    let a_segs = build_segments(a_probe.total_bytes, 4, a_probe.supports_range);
                    let a_prog = Arc::new(LiveSegmentProgress::new(a_segs, a_probe.total_bytes));
                    match run_http_download(
                        a_client,
                        a_probe.final_url,
                        audio_tmp,
                        audio_part,
                        a_probe.total_bytes,
                        a_probe.supports_range,
                        a_retries,
                        16,
                        a_probe.effective_headers,
                        a_prog,
                        a_limiter,
                        a_cancel,
                    )
                    .await
                    {
                        Ok(HttpRunOutcome::Completed { file_path, .. }) => Some(file_path),
                        _ => None,
                    }
                });
                (handle, cache_root, cleanup_tmp, cleanup_part)
            });

            let result = run_http_download(
                active_client.clone(),
                final_url,
                target_path.clone(),
                part_path.clone(),
                total_bytes,
                supports_range,
                task.max_retries,
                settings_snap.disk_cache_mb,
                working_headers.clone(),
                progress.clone(),
                mgr.rate_limiter.clone(),
                cancel_rx.clone(),
            )
            .await;

            // Sync final segment checkpoint before removing runtime (lock-free!)
            let final_segments = progress.snapshot_segments();
            let final_downloaded = progress.downloaded_bytes.load(Ordering::Relaxed);
            let final_total = progress.total_bytes.load(Ordering::Relaxed);
            let still_owner = {
                let mut rts = mgr.http_runtimes.write().await;
                if rts.get(&task_id).map(|r| r.run_id) == Some(run_id) {
                    rts.remove(&task_id);
                    true
                } else {
                    false
                }
            };
            if !still_owner {
                if let Some((h, _, tmp_a, tmp_p)) = audio_bg {
                    h.abort();
                    let _ = tokio::fs::remove_file(tmp_a).await;
                    let _ = tokio::fs::remove_file(tmp_p).await;
                }
                return;
            }

            match result {
                Ok(HttpRunOutcome::Completed { file_path, mut total_bytes }) => {
                    if let Some((audio_handle, cache_root, _, _)) = audio_bg {
                        if let Ok(Some(audio_path)) = audio_handle.await {
                            let merged_tmp = cache_root.join(format!(
                                ".pikrush_merged_{}.mp4",
                                uuid::Uuid::new_v4().simple()
                            ));
                            let ffmpeg_bin = find_ffmpeg_binary(
                                mgr.bundled_bin_hint.as_deref(),
                                &mgr.data_dir,
                            );
                            if try_ffmpeg_merge_av(
                                &file_path,
                                &audio_path,
                                &merged_tmp,
                                ffmpeg_bin.as_deref(),
                            )
                            .await
                            {
                                let _ = tokio::fs::remove_file(&file_path).await;
                                let _ = tokio::fs::remove_file(&audio_path).await;
                                let _ = finalize_temp_file(&merged_tmp, &file_path).await;
                                if let Ok(meta) = tokio::fs::metadata(&file_path).await {
                                    total_bytes = meta.len();
                                }
                            } else {
                                // Keep clean audio file next to video when ffmpeg isn't installed
                                let side_audio = file_path.with_extension("m4a");
                                let _ = finalize_temp_file(&audio_path, &side_audio).await;
                            }
                        }
                    }

                    info!(task_id = %task_id, file = %file_path.display(), "HTTP download completed");
                    let ts = now_ms();
                    let updated = {
                        let mut map = mgr.tasks.write().await;
                        if let Some(t) = map.get_mut(&task_id) {
                            t.file_path = Some(file_path.to_string_lossy().to_string());
                            t.temp_path = None;
                            t.total_bytes = total_bytes;
                            t.downloaded_bytes = total_bytes;
                            t.download_speed = 0;
                            t.eta_seconds = None;
                            t.segments = final_segments;
                            t.headers.clear();
                            t.status = TaskStatus::Completed;
                            t.status_note = None;
                            t.progress = 100.0;
                            t.completed_at = Some(ts);
                            t.updated_at = ts;
                            Some(t.clone())
                        } else {
                            None
                        }
                    };
                    if let Some(t) = updated {
                        let _ = mgr.store.upsert_task(&t);
                    }
                    mgr.schedule_queued_tasks().await;
                    mgr.emit_snapshot().await;

                    if settings_snap.auto_extract_zip
                        && file_path
                            .extension()
                            .and_then(|e| e.to_str())
                            .map(|s| s.eq_ignore_ascii_case("zip"))
                            .unwrap_or(false)
                    {
                        let mgr_ex = mgr.clone();
                        let tid_ex = task_id.clone();
                        tokio::spawn(async move {
                            match mgr_ex.extract_task_archive(&tid_ex).await {
                                Ok(res) => info!(
                                    task_id = %tid_ex,
                                    files = res.extracted_files,
                                    dir = %res.output_dir,
                                    "Auto-extracted completed ZIP archive"
                                ),
                                Err(e) => warn!(
                                    task_id = %tid_ex,
                                    err = %e,
                                    "Auto-extract ZIP skipped/failed"
                                ),
                            }
                        });
                    }
                }
                Ok(HttpRunOutcome::Paused) => {
                    if let Some((h, _, tmp_a, tmp_p)) = audio_bg {
                        h.abort();
                        let _ = tokio::fs::remove_file(tmp_a).await;
                        let _ = tokio::fs::remove_file(tmp_p).await;
                    }
                    let updated = {
                        let mut map = mgr.tasks.write().await;
                        if let Some(t) = map.get_mut(&task_id) {
                            t.downloaded_bytes = final_downloaded;
                            if final_total > 0 {
                                t.total_bytes = final_total;
                            }
                            t.segments = final_segments;
                            t.download_speed = 0;
                            t.eta_seconds = None;
                            t.status = TaskStatus::Paused;
                            t.updated_at = now_ms();
                            t.recompute_progress();
                            Some(t.clone())
                        } else {
                            None
                        }
                    };
                    if let Some(t) = updated {
                        let _ = mgr.store.upsert_task(&t);
                    }
                    mgr.emit_snapshot().await;
                }
                Err(e) => {
                    if let Some((h, _, tmp_a, tmp_p)) = audio_bg {
                        h.abort();
                        let _ = tokio::fs::remove_file(tmp_a).await;
                        let _ = tokio::fs::remove_file(tmp_p).await;
                    }
                    {
                        let mut map = mgr.tasks.write().await;
                        if let Some(t) = map.get_mut(&task_id) {
                            t.downloaded_bytes = final_downloaded;
                            t.segments = final_segments;
                        }
                    }
                    mgr.handle_task_error(&task_id, e.to_string()).await;
                }
            }
        });
    }

    async fn cancel_bt_meta_fetch(&self, task_id: &str) {
        if let Some((_, tx)) = self.bt_meta_cancels.write().await.remove(task_id) {
            let _ = tx.send(true);
        }
        self.bt_meta_fallback_notes.write().await.remove(task_id);
    }

    async fn is_bt_meta_run_active(
        &self,
        task_id: &str,
        run_id: u64,
        cancel_rx: &watch::Receiver<bool>,
    ) -> bool {
        if *cancel_rx.borrow() {
            return false;
        }
        let handle_matches = self
            .bt_meta_cancels
            .read()
            .await
            .get(task_id)
            .map(|(rid, _)| *rid == run_id)
            .unwrap_or(false);
        if !handle_matches {
            return false;
        }
        self.tasks
            .read()
            .await
            .get(task_id)
            .map(|t| matches!(t.status, TaskStatus::FetchingMeta | TaskStatus::Downloading))
            .unwrap_or(false)
    }

    fn spawn_torrent_task(self: &Arc<Self>, task: DownloadTask) {
        let mgr = self.clone();
        tokio::spawn(async move {
            let task_id = task.id.clone();
            let run_id = mgr.next_run_id.fetch_add(1, Ordering::Relaxed);
            let (cancel_tx, mut cancel_rx) = watch::channel(false);
            {
                let mut cancels = mgr.bt_meta_cancels.write().await;
                if let Some((_, prev_tx)) = cancels.insert(task_id.clone(), (run_id, cancel_tx)) {
                    let _ = prev_tx.send(true);
                }
            }

            let cleanup_cancel_entry = |mgr_ref: Arc<DownloadManager>, tid: String, rid: u64| async move {
                let mut cancels = mgr_ref.bt_meta_cancels.write().await;
                if cancels.get(&tid).map(|(r, _)| *r == rid).unwrap_or(false) {
                    cancels.remove(&tid);
                }
            };

            let is_local_torrent =
                Path::new(&task.source).exists() && task.source.ends_with(".torrent");
            let magnet_info_hash = if is_local_torrent {
                None
            } else {
                extract_and_normalize_info_hash(&task.source)
            };
            let only_files = if task.files.iter().any(|f| !f.included) {
                let selected: Vec<usize> = task
                    .files
                    .iter()
                    .filter(|f| f.included)
                    .map(|f| f.index)
                    .collect();
                if selected.is_empty() {
                    None
                } else {
                    Some(selected)
                }
            } else {
                None
            };

            // First try resuming if already managed in aria2 / librqbit session
            let mut resumed = false;
            if mgr.bt_engine.is_started() || task.total_bytes > 0 || !task.files.is_empty() {
                if let Err(e) = mgr.ensure_bt_ready().await {
                    cleanup_cancel_entry(mgr.clone(), task_id.clone(), run_id).await;
                    mgr.handle_task_error(&task_id, format!("BT 引擎启动失败: {e}"))
                        .await;
                    return;
                }
                if !mgr.is_bt_meta_run_active(&task_id, run_id, &cancel_rx).await {
                    cleanup_cancel_entry(mgr.clone(), task_id, run_id).await;
                    return;
                }
                resumed = mgr.bt_engine.resume(&task_id).await.unwrap_or(false);
            }

            let snap_res = if resumed {
                match mgr.bt_engine.get_snapshot(&task_id).await {
                    Some(s) => Ok(s),
                    None => Err(anyhow!("torrent handle vanished after resume")),
                }
            } else if is_local_torrent {
                if let Err(e) = mgr.ensure_bt_ready().await {
                    cleanup_cancel_entry(mgr.clone(), task_id.clone(), run_id).await;
                    mgr.handle_task_error(&task_id, format!("BT 引擎启动失败: {e}"))
                        .await;
                    return;
                }
                if !mgr.is_bt_meta_run_active(&task_id, run_id, &cancel_rx).await {
                    cleanup_cancel_entry(mgr.clone(), task_id, run_id).await;
                    return;
                }
                match tokio::fs::read(&task.source).await {
                    Ok(bytes) => {
                        mgr.bt_engine
                            .add_torrent_bytes(&task_id, bytes, &task.save_dir, false, only_files)
                            .await
                    }
                    Err(e) => Err(anyhow!("无法读取种子文件: {e}")),
                }
            } else if let Some(ref ih) = magnet_info_hash {
                let extra_trackers = extract_magnet_trackers(&task.source);
                let mut resolved_torrent: Option<(Vec<u8>, crate::model::TorrentPreviewResponse)> =
                    load_local_cached_torrent_meta(&mgr.data_dir, &task.save_dir, ih).await;

                if resolved_torrent.is_none() {
                    let (cloud_enabled, search_api_url, search_app_key, user_agent) = {
                        let s = mgr.settings.read().await;
                        (
                            s.cloud_torrent_meta,
                            s.search_api_url.clone(),
                            s.search_app_key.clone(),
                            s.user_agent.clone(),
                        )
                    };

                    if cloud_enabled {
                        {
                            let mut map = mgr.tasks.write().await;
                            if let Some(t) = map.get_mut(&task_id) {
                                t.status = TaskStatus::FetchingMeta;
                                t.error_message = None;
                                t.status_note = Some("正在云端秒拉种子元数据...".to_string());
                            }
                        }
                        mgr.emit_snapshot().await;

                        let endpoint = resolve_torrent_meta_url(&search_api_url);
                        let app_key = crate::search_gateway::resolve_app_key(&search_app_key);
                        let merged_trackers = mgr
                            .bt_engine
                            .current_merged_trackers(&extra_trackers)
                            .await;

                        let cloud_res = match mgr.get_search_client(&user_agent).await {
                            Ok(client) => {
                                tokio::select! {
                                    res = fetch_cloud_torrent_meta(
                                        &client,
                                        &endpoint,
                                        app_key.as_deref(),
                                        &task.source,
                                        &merged_trackers,
                                        Some(ih),
                                        Duration::from_secs(TORRENT_META_TIMEOUT_SECS),
                                    ) => Some(res),
                                    _ = cancel_rx.changed() => None,
                                }
                            }
                            Err(_) => Some(CloudTorrentMetaResult::Fallback {
                                reason: crate::torrent_meta::CloudTorrentMetaFallbackReason::NetworkError,
                            }),
                        };

                        // If user paused or deleted the task while waiting for `/torrent-meta`, stop immediately!
                        if cloud_res.is_none()
                            || !mgr.is_bt_meta_run_active(&task_id, run_id, &cancel_rx).await
                        {
                            info!(task_id = %task_id, "Magnet task cancelled/paused during cloud /torrent-meta fetch; skipping aria2 submit");
                            cleanup_cancel_entry(mgr.clone(), task_id, run_id).await;
                            return;
                        }

                        match cloud_res.unwrap() {
                            CloudTorrentMetaResult::Hit(hit) => {
                                save_local_cached_torrent_meta(
                                    &mgr.data_dir,
                                    &hit.preview.info_hash,
                                    &hit.bytes,
                                )
                                .await;
                                resolved_torrent = Some((hit.bytes, hit.preview));
                            }
                            CloudTorrentMetaResult::Fallback { reason } => {
                                let hint = reason.user_hint().to_string();
                                mgr.bt_meta_fallback_notes
                                    .write()
                                    .await
                                    .insert(task_id.clone(), hint.clone());
                                {
                                    let mut map = mgr.tasks.write().await;
                                    if let Some(t) = map.get_mut(&task_id) {
                                        t.status = TaskStatus::FetchingMeta;
                                        t.error_message = None;
                                        t.status_note = Some(hint);
                                    }
                                }
                                mgr.emit_snapshot().await;
                            }
                        }
                    } else {
                        {
                            let mut map = mgr.tasks.write().await;
                            if let Some(t) = map.get_mut(&task_id) {
                                t.status = TaskStatus::FetchingMeta;
                                t.error_message = None;
                                t.status_note =
                                    Some("正在通过本地 DHT 与公共 Tracker 搜索节点解析元数据...".to_string());
                            }
                        }
                        mgr.emit_snapshot().await;
                    }
                }

                // Re-verify cancellation before booting/calling aria2
                if !mgr.is_bt_meta_run_active(&task_id, run_id, &cancel_rx).await {
                    cleanup_cancel_entry(mgr.clone(), task_id, run_id).await;
                    return;
                }
                if let Err(e) = mgr.ensure_bt_ready().await {
                    cleanup_cancel_entry(mgr.clone(), task_id.clone(), run_id).await;
                    mgr.handle_task_error(&task_id, format!("BT 引擎启动失败: {e}"))
                        .await;
                    return;
                }
                if !mgr.is_bt_meta_run_active(&task_id, run_id, &cancel_rx).await {
                    cleanup_cancel_entry(mgr.clone(), task_id, run_id).await;
                    return;
                }

                if let Some((torrent_bytes, preview)) = resolved_torrent {
                    {
                        let mut map = mgr.tasks.write().await;
                        if let Some(t) = map.get_mut(&task_id) {
                            if !preview.name.trim().is_empty() {
                                t.name = preview.name.clone();
                            }
                            if preview.total_bytes > 0 {
                                t.total_bytes = preview.total_bytes;
                            }
                            if !preview.files.is_empty() {
                                t.files = preview.files.clone();
                            }
                            if !preview.info_hash.is_empty() {
                                t.info_hash = Some(preview.info_hash.clone());
                            }
                        }
                    }
                    mgr.emit_snapshot().await;

                    match mgr
                        .bt_engine
                        .add_torrent_bytes_with_trackers(
                            &task_id,
                            torrent_bytes,
                            &task.save_dir,
                            false,
                            only_files,
                            Some(&preview.info_hash),
                            &extra_trackers,
                        )
                        .await
                    {
                        Ok(snap) => {
                            mgr.bt_meta_fallback_notes.write().await.remove(&task_id);
                            Ok(snap)
                        }
                        Err(e) => {
                            warn!(task_id = %task_id, err = %e, "addTorrent from cloud/local metadata failed; falling back to local magnet addUri");
                            if !mgr.is_bt_meta_run_active(&task_id, run_id, &cancel_rx).await {
                                cleanup_cancel_entry(mgr.clone(), task_id, run_id).await;
                                return;
                            }
                            let hint = "种子导入异常，已切回本地 DHT 解析".to_string();
                            mgr.bt_meta_fallback_notes
                                .write()
                                .await
                                .insert(task_id.clone(), hint);
                            mgr.bt_engine
                                .add_magnet_direct(&task_id, &task.source, &task.save_dir, false)
                                .await
                        }
                    }
                } else {
                    mgr.bt_engine
                        .add_magnet_direct(&task_id, &task.source, &task.save_dir, false)
                        .await
                }
            } else {
                // Direct HTTP(S) `.torrent` URL or other BT source
                if let Err(e) = mgr.ensure_bt_ready().await {
                    cleanup_cancel_entry(mgr.clone(), task_id.clone(), run_id).await;
                    mgr.handle_task_error(&task_id, format!("BT 引擎启动失败: {e}"))
                        .await;
                    return;
                }
                if !mgr.is_bt_meta_run_active(&task_id, run_id, &cancel_rx).await {
                    cleanup_cancel_entry(mgr.clone(), task_id, run_id).await;
                    return;
                }
                {
                    let mut map = mgr.tasks.write().await;
                    if let Some(t) = map.get_mut(&task_id) {
                        t.status = TaskStatus::FetchingMeta;
                        t.error_message = None;
                        t.status_note = Some("正在解析种子链接...".to_string());
                    }
                }
                mgr.emit_snapshot().await;
                mgr.bt_engine
                    .add_magnet_direct(&task_id, &task.source, &task.save_dir, false)
                    .await
            };

            let still_active = mgr.is_bt_meta_run_active(&task_id, run_id, &cancel_rx).await;
            cleanup_cancel_entry(mgr.clone(), task_id.clone(), run_id).await;

            if !still_active {
                // Task was paused or deleted while aria2 RPC was in flight; ensure aria2 does not keep running it.
                let exists = mgr.tasks.read().await.contains_key(&task_id);
                if exists {
                    let _ = mgr.bt_engine.pause(&task_id).await;
                } else {
                    let _ = mgr
                        .bt_engine
                        .delete_with_hash(&task_id, magnet_info_hash.as_deref(), false)
                        .await;
                }
                return;
            }

            match snap_res {
                Ok(snap) => {
                    if let Some(err) = snap.error {
                        mgr.bt_meta_fallback_notes.write().await.remove(&task_id);
                        mgr.handle_task_error(&task_id, format!("BT/磁力解析失败: {err}"))
                            .await;
                        return;
                    }
                    let fallback_note = mgr
                        .bt_meta_fallback_notes
                        .read()
                        .await
                        .get(&task_id)
                        .cloned();
                    let ts = now_ms();
                    let updated = {
                        let mut map = mgr.tasks.write().await;
                        if let Some(t) = map.get_mut(&task_id) {
                            if let Some(name) = snap.name {
                                t.name = name;
                            }
                            if !snap.info_hash.is_empty() {
                                t.info_hash = Some(snap.info_hash);
                            }
                            if t.file_path.is_none() {
                                t.file_path = Some(t.save_dir.clone());
                            }
                            if snap.total_bytes > 0 {
                                t.total_bytes = snap.total_bytes;
                            }
                            t.downloaded_bytes = snap.downloaded_bytes;
                            t.uploaded_bytes = snap.uploaded_bytes;
                            if !snap.files.is_empty() {
                                t.files = snap.files;
                            }
                            t.error_message = None;
                            if snap.finished {
                                t.completed_at = Some(ts);
                                t.status = TaskStatus::Completed;
                                t.status_note = None;
                            } else if snap.initializing {
                                t.status = TaskStatus::FetchingMeta;
                                t.status_note = Some(if let Some(ref fb) = fallback_note {
                                    if snap.peers_live > 0 {
                                        format!("{fb}（已连接 {} 个节点）", snap.peers_live)
                                    } else {
                                        fb.clone()
                                    }
                                } else if snap.peers_live > 0 {
                                    format!(
                                        "已连接 {} 个节点，正在拉取种子文件目录...",
                                        snap.peers_live
                                    )
                                } else {
                                    "正在通过 DHT 与全球 Tracker 搜索节点解析元数据...".to_string()
                                });
                            } else {
                                t.status = TaskStatus::Downloading;
                                t.status_note = None;
                            }
                            t.updated_at = ts;
                            t.recompute_progress();
                            Some(t.clone())
                        } else {
                            None
                        }
                    };
                    if !snap.initializing {
                        mgr.bt_meta_fallback_notes.write().await.remove(&task_id);
                    }
                    if let Some(t) = updated {
                        let _ = mgr.store.upsert_task(&t);
                    }
                    mgr.emit_snapshot().await;
                }
                Err(e) => {
                    mgr.bt_meta_fallback_notes.write().await.remove(&task_id);
                    mgr.handle_task_error(&task_id, format!("BT/磁力解析失败: {e}"))
                        .await;
                }
            }
        });
    }

    async fn handle_task_error(self: &Arc<Self>, task_id: &str, err_msg: String) {
        error!(task_id = %task_id, error = %err_msg, "download task failed");
        let non_retryable = err_msg.contains("人机验证")
            || err_msg.contains("私享视频")
            || err_msg.contains("地区限制")
            || err_msg.contains("非真实文件直链")
            || err_msg.contains("Sign in to confirm");
        let should_auto_retry = {
            let mut map = self.tasks.write().await;
            if let Some(t) = map.get_mut(task_id) {
                t.download_speed = 0;
                t.upload_speed = 0;
                t.eta_seconds = None;
                t.error_message = Some(err_msg);
                t.updated_at = now_ms();
                if !non_retryable && t.retry_count < t.max_retries {
                    t.retry_count += 1;
                    t.status = TaskStatus::Queued;
                    let _ = self.store.upsert_task(t);
                    true
                } else {
                    t.status = TaskStatus::Error;
                    let _ = self.store.upsert_task(t);
                    false
                }
            } else {
                false
            }
        };

        self.emit_snapshot().await;

        if should_auto_retry {
            let mgr = self.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_secs(3)).await;
                mgr.schedule_queued_tasks().await;
            });
        } else {
            self.schedule_queued_tasks().await;
        }
    }

    fn spawn_ticker(mgr: Arc<Self>) {
        tokio::spawn(async move {
            // Event-driven idle sleep (0 wakeups while idle, 30s gentle disk refresh) + snappy 333ms active tick!
            // Also hibernates the BT backend (aria2c/librqbit) after 5 minutes with zero active/queued/seeding BT tasks.
            const BT_IDLE_HIBERNATE: Duration = Duration::from_secs(300);
            let mut tick_count = 0u64;
            let mut bt_idle_since: Option<Instant> = None;

            loop {
                let has_http = !mgr.http_runtimes.read().await.is_empty();
                let (has_active_any, has_active_bt, has_any_bt_work) = {
                    let map = mgr.tasks.read().await;
                    let mut any = false;
                    let mut active_bt = false;
                    let mut any_bt_work = false;
                    for t in map.values() {
                        if t.kind == TaskKind::Torrent
                            && matches!(
                                t.status,
                                TaskStatus::Downloading
                                    | TaskStatus::FetchingMeta
                                    | TaskStatus::Queued
                                    | TaskStatus::Seeding
                            )
                        {
                            any_bt_work = true;
                        }
                        if matches!(
                            t.status,
                            TaskStatus::Downloading
                                | TaskStatus::FetchingMeta
                                | TaskStatus::Seeding
                        ) {
                            any = true;
                            if t.kind == TaskKind::Torrent {
                                active_bt = true;
                            }
                        }
                    }
                    (any, active_bt && mgr.bt_engine.is_started(), any_bt_work)
                };

                // Track BT idle duration and hibernate aria2c/librqbit after 5 min of inactivity
                if mgr.bt_engine.is_started() && !has_any_bt_work {
                    let idle_start = *bt_idle_since.get_or_insert_with(Instant::now);
                    if idle_start.elapsed() >= BT_IDLE_HIBERNATE {
                        if mgr.suspend_bt_if_idle().await {
                            bt_idle_since = None;
                        }
                    }
                } else {
                    bt_idle_since = None;
                }

                let is_active = has_http || has_active_any;

                if !is_active {
                    tokio::select! {
                        _ = mgr.ticker_notify.notified() => {
                            continue;
                        }
                        _ = tokio::time::sleep(Duration::from_secs(30)) => {
                            mgr.emit_snapshot().await;
                            continue;
                        }
                    }
                }

                tokio::time::sleep(Duration::from_millis(333)).await;
                tick_count += 1;

                let mut any_changed = false;
                let mut dirty_for_db: Vec<DownloadTask> = Vec::new();
                let persist_this_tick = tick_count % 6 == 0; // persist checkpoints every ~2s off the async runtime
                let seed_after_complete = mgr.settings.read().await.seed_after_complete;

                // 1. Sample active HTTP tasks lock-free, then update task map in ONE write-lock acquisition
                let http_samples: Vec<(String, u64, u64, u64, Vec<crate::model::SegmentState>)> = {
                    let mut rts = mgr.http_runtimes.write().await;
                    let now = Instant::now();
                    let mut out = Vec::with_capacity(rts.len());
                    for (id, rt) in rts.iter_mut() {
                        let dt = now.duration_since(rt.last_tick).as_secs_f64().max(0.05);
                        let curr = rt.progress.downloaded_bytes.load(Ordering::Relaxed);
                        let total = rt.progress.total_bytes.load(Ordering::Relaxed);
                        let override_spd = rt.progress.override_speed_bps.load(Ordering::Relaxed);
                        let inst_speed = if override_spd > 0 {
                            override_spd as f64
                        } else {
                            let delta = curr.saturating_sub(rt.last_bytes);
                            delta as f64 / dt
                        };
                        rt.smoothed_speed = if rt.smoothed_speed == 0.0 || override_spd > 0 {
                            inst_speed
                        } else {
                            rt.smoothed_speed * 0.62 + inst_speed * 0.38
                        };
                        let speed_u64 = rt.smoothed_speed as u64;
                        rt.progress
                            .live_total_speed_bps
                            .store(speed_u64, Ordering::Relaxed);
                        rt.last_bytes = curr;
                        rt.last_tick = now;
                        let segs = rt.progress.snapshot_segments();
                        out.push((id.clone(), curr, total, speed_u64, segs));
                    }
                    out
                };

                if !http_samples.is_empty() {
                    let ts = now_ms();
                    let mut map = mgr.tasks.write().await;
                    for (id, downloaded, total, speed, segs) in http_samples {
                        if let Some(t) = map.get_mut(&id) {
                            t.downloaded_bytes = downloaded;
                            if total > 0 {
                                t.total_bytes = total;
                            }
                            t.download_speed = speed;
                            t.segments = segs;
                            t.updated_at = ts;
                            t.recompute_progress();
                            any_changed = true;
                            if persist_this_tick {
                                dirty_for_db.push(t.clone());
                            }
                        }
                    }
                }

                // 2. Update active/seeding BitTorrent tasks (poll RPC every 2nd tick ~= 666ms to keep aria2 snappy)
                let mut completed_bt_ids = Vec::new();
                if has_active_bt && tick_count % 2 == 0 {
                    let bt_ids: Vec<String> = {
                        let map = mgr.tasks.read().await;
                        map.values()
                            .filter(|t| {
                                t.kind == TaskKind::Torrent
                                    && matches!(
                                        t.status,
                                        TaskStatus::Downloading
                                            | TaskStatus::FetchingMeta
                                            | TaskStatus::Seeding
                                    )
                            })
                            .map(|t| t.id.clone())
                            .collect()
                    };

                    for id in bt_ids {
                        if let Some(snap) = mgr.bt_engine.get_snapshot(&id).await {
                            let fallback_note = mgr
                                .bt_meta_fallback_notes
                                .read()
                                .await
                                .get(&id)
                                .cloned();
                            let clear_fallback = !snap.initializing || snap.error.is_some() || snap.finished || snap.paused;
                            let mut map = mgr.tasks.write().await;
                            if let Some(t) = map.get_mut(&id) {
                                if let Some(name) = snap.name {
                                    t.name = name;
                                }
                                if !snap.info_hash.is_empty() {
                                    t.info_hash = Some(snap.info_hash);
                                }
                                if snap.total_bytes > 0 || t.total_bytes == 0 {
                                    t.total_bytes = snap.total_bytes;
                                }
                                t.downloaded_bytes = snap.downloaded_bytes;
                                t.uploaded_bytes = snap.uploaded_bytes;
                                t.download_speed = snap.download_speed;
                                t.upload_speed = snap.upload_speed;
                                t.peers_live = snap.peers_live;
                                t.peers_seen = snap.peers_seen;
                                t.threads = snap.peers_live;
                                if !snap.files.is_empty() {
                                    t.files = snap.files;
                                }
                                if let Some(err) = snap.error {
                                    t.error_message = Some(err);
                                    t.status_note = None;
                                    t.status = TaskStatus::Error;
                                    t.download_speed = 0;
                                    t.upload_speed = 0;
                                } else if snap.finished {
                                    t.error_message = None;
                                    t.status_note = None;
                                    t.headers.clear();
                                    if t.completed_at.is_none() {
                                        t.completed_at = Some(now_ms());
                                    }
                                    if seed_after_complete {
                                        t.status = TaskStatus::Seeding;
                                    } else {
                                        t.status = TaskStatus::Completed;
                                        t.download_speed = 0;
                                        t.upload_speed = 0;
                                        completed_bt_ids.push(id.clone());
                                    }
                                    t.progress = 100.0;
                                } else if snap.initializing {
                                    t.error_message = None;
                                    t.status = TaskStatus::FetchingMeta;
                                    t.status_note = Some(if let Some(ref fb) = fallback_note {
                                        if snap.peers_live > 0 {
                                            format!("{fb}（已连接 {} 个节点）", snap.peers_live)
                                        } else {
                                            fb.clone()
                                        }
                                    } else if snap.peers_live > 0 {
                                        format!(
                                            "已连接 {} 个节点，正在拉取种子文件目录...",
                                            snap.peers_live
                                        )
                                    } else {
                                        "正在通过 DHT 与全球 Tracker 搜索节点解析元数据...".to_string()
                                    });
                                } else if snap.paused {
                                    t.status_note = None;
                                    t.status = TaskStatus::Paused;
                                } else {
                                    t.error_message = None;
                                    t.status_note = None;
                                    t.status = TaskStatus::Downloading;
                                }
                                t.updated_at = now_ms();
                                t.recompute_progress();
                                any_changed = true;
                                if persist_this_tick || snap.finished {
                                    dirty_for_db.push(t.clone());
                                }
                            }
                            drop(map);
                            if clear_fallback && fallback_note.is_some() {
                                mgr.bt_meta_fallback_notes.write().await.remove(&id);
                            }
                        }
                    }
                }

                // Offload SQLite writes to blocking pool in ONE atomic transaction with stale-write guard
                if !dirty_for_db.is_empty() {
                    let store = mgr.store.clone();
                    tokio::task::spawn_blocking(move || {
                        if let Err(e) = store.upsert_tasks_batch(&dirty_for_db) {
                            warn!("batch SQLite checkpoint failed: {e}");
                        }
                    });
                }

                for id in completed_bt_ids {
                    if let Err(e) = mgr.bt_engine.pause(&id).await {
                        warn!(task_id = %id, "failed to auto-pause completed torrent: {e}");
                    }
                    mgr.schedule_queued_tasks().await;
                }

                if any_changed || tick_count % 6 == 0 {
                    mgr.emit_snapshot().await;
                }
            }
        });
    }

    async fn emit_snapshot(&self) {
        if self.events_tx.receiver_count() > 0 {
            let snap = self.snapshot().await;
            let _ = self.events_tx.send(snap);
        }
    }
}

pub fn classify_source(raw: &str) -> Result<(TaskKind, String, String)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(anyhow!("链接不能为空"));
    }

    let lower = trimmed.to_ascii_lowercase();

    if lower.starts_with("magnet:?") {
        let name = extract_magnet_display_name(trimmed)
            .unwrap_or_else(|| {
                let hash = extract_magnet_info_hash(trimmed).unwrap_or_else(|| "magnet".into());
                format!("磁力任务 {}", &hash[..hash.len().min(12)])
            });
        return Ok((TaskKind::Torrent, trimmed.to_string(), name));
    }

    // Support bare 40-char SHA1 info-hash (e.g. copied from BT sites)
    if trimmed.len() == 40 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        let magnet = format!("magnet:?xt=urn:btih:{trimmed}");
        return Ok((
            TaskKind::Torrent,
            magnet,
            format!("磁力任务 {}", &trimmed[..12]),
        ));
    }

    if lower.starts_with("thunder://") {
        let decoded = decode_thunder_url(trimmed)?;
        return classify_source(&decoded);
    }

    if lower.starts_with("http://") || lower.starts_with("https://") {
        // Native YouTube / youtu.be video handling via auto-provisioned yt-dlp engine
        if let Some(canonical_yt) = canonicalize_youtube_url(trimmed) {
            let vid = extract_youtube_video_id(&canonical_yt).unwrap_or_else(|| "video".into());
            return Ok((TaskKind::YtDlp, canonical_yt, format!("YouTube_{vid}.mp4")));
        }

        // Automatically unwrap known anti-bot confirmation links (e.g. NVIDIA DriverDownloads/confirmation.php)
        let normalized = normalize_special_download_url(trimmed);
        let norm_lower = normalized.to_ascii_lowercase();
        let parsed = Url::parse(&normalized).with_context(|| format!("无效的 URL: {trimmed}"))?;
        let path_lower = parsed.path().to_ascii_lowercase();
        let file_name = filename_from_url(&normalized)
            .map(|s| sanitize_filename(&s))
            .unwrap_or_else(|| "download".to_string());

        if path_lower.ends_with(".torrent") {
            return Ok((TaskKind::Torrent, normalized, file_name));
        }
        if path_lower.ends_with(".m3u8") || norm_lower.contains(".m3u8?") {
            let video_name = if file_name.to_ascii_lowercase().ends_with(".m3u8") {
                format!("{}.mp4", file_name.trim_end_matches(".m3u8"))
            } else {
                format!("{file_name}.mp4")
            };
            return Ok((TaskKind::Hls, normalized, video_name));
        }
        return Ok((TaskKind::Http, normalized, file_name));
    }

    Err(anyhow!(
        "不支持的链接格式，目前支持 HTTP/HTTPS 直链、YouTube 视频链接、Magnet 磁力链接、40 位 InfoHash、迅雷 thunder:// 链接以及 .torrent 种子文件"
    ))
}

fn decode_thunder_url(url: &str) -> Result<String> {
    let encoded = &url["thunder://".len()..];
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(encoded.trim())
        .context("无法解析 thunder:// 链接")?;
    let text = String::from_utf8(bytes).context("thunder:// 链接编码无效")?;
    let stripped = text
        .strip_prefix("AA")
        .and_then(|s| s.strip_suffix("ZZ"))
        .unwrap_or(&text);
    Ok(stripped.to_string())
}

fn extract_magnet_display_name(magnet: &str) -> Option<String> {
    let parsed = Url::parse(magnet).ok()?;
    for (k, v) in parsed.query_pairs() {
        if k == "dn" && !v.trim().is_empty() {
            return Some(sanitize_filename(&v));
        }
    }
    None
}

fn extract_magnet_info_hash(raw: &str) -> Option<String> {
    crate::aria2_engine::extract_magnet_info_hash(raw)
}

fn canonical_source_key(normalized_source: &str) -> String {
    if let Some(canonical_yt) = canonicalize_youtube_url(normalized_source) {
        return canonical_yt;
    }
    let unwrapped = normalize_special_download_url(normalized_source.trim());
    if let Ok(mut parsed) = Url::parse(&unwrapped) {
        parsed.set_fragment(None);
        return parsed.to_string();
    }
    unwrapped.to_ascii_lowercase()
}

fn task_matches_source(task: &DownloadTask, key: &str, info_hash: Option<&str>) -> bool {
    if let (Some(h1), Some(h2)) = (info_hash, task.info_hash.as_deref()) {
        if !h1.is_empty() && h1.eq_ignore_ascii_case(h2) {
            return true;
        }
    }
    canonical_source_key(&task.source).eq_ignore_ascii_case(key)
}

fn is_direct_download_http_url(url_str: &str) -> bool {
    if is_ytdlp_url(url_str) {
        return true;
    }
    let Ok(parsed) = Url::parse(url_str) else {
        return false;
    };
    if !matches!(parsed.scheme(), "http" | "https") {
        return false;
    }
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let host_low = host.to_ascii_lowercase();
    let path_low = parsed.path().to_ascii_lowercase();
    let query_low = parsed.query().unwrap_or("").to_ascii_lowercase();

    // Known wrapper / release / cloud-drive download endpoints (NVIDIA, GitHub Releases, Lanzou, WebGetStore, OSS/COS)
    if (host_low.ends_with(".nvidia.cn")
        || host_low == "nvidia.cn"
        || host_low.ends_with(".nvidia.com")
        || host_low == "nvidia.com")
        && path_low.contains("driverdownloads/confirmation.php")
    {
        return true;
    }
    if host_low.ends_with(".webgetstore.com") {
        return true;
    }
    if path_low.contains("/releases/download/") {
        return true;
    }
    if query_low.contains("response-content-disposition=attachment")
        || query_low.contains("attname=")
        || query_low.contains("fn=")
    {
        return true;
    }

    const DOWNLOAD_EXTS: &[&str] = &[
        ".torrent", ".exe", ".msi", ".msix", ".zip", ".rar", ".7z", ".tar", ".gz", ".tgz", ".xz",
        ".bz2", ".zst", ".iso", ".img", ".dmg", ".pkg", ".deb", ".rpm", ".appimage", ".apk",
        ".xapk", ".ipa", ".mp4", ".mkv", ".mov", ".avi", ".flv", ".wmv", ".webm", ".m4v", ".ts",
        ".m3u8", ".mp3", ".flac", ".wav", ".aac", ".m4a", ".pdf", ".epub", ".bin", ".cab", ".whl",
        ".jar", ".vsix", ".crx", ".xpi", ".nupkg",
    ];
    DOWNLOAD_EXTS.iter().any(|ext| path_low.ends_with(ext))
}

/// Extract high-confidence downloadable links (Magnet, 40-char InfoHash, thunder://,
/// .torrent URL, and direct downloadable HTTP/HTTPS file/video/driver links)
/// from arbitrary clipboard text while ignoring regular web page URLs and plain prose.
pub fn extract_clipboard_download_links(text: &str) -> Vec<String> {
    let mut results = Vec::new();
    let mut seen = std::collections::HashSet::new();

    for line in text.lines() {
        let trimmed = line
            .trim()
            .trim_matches(|c| c == '<' || c == '>' || c == '"' || c == '\'');
        if trimmed.is_empty() {
            continue;
        }
        let lower = trimmed.to_ascii_lowercase();

        // Direct line match
        let candidate: Option<String> = if lower.starts_with("magnet:?xt=urn:") {
            Some(trimmed.to_string())
        } else if trimmed.len() == 40 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
            Some(format!("magnet:?xt=urn:btih:{}", trimmed.to_ascii_lowercase()))
        } else if lower.starts_with("thunder://") && trimmed.len() > 16 {
            Some(trimmed.to_string())
        } else if (lower.starts_with("http://") || lower.starts_with("https://"))
            && is_direct_download_http_url(trimmed)
        {
            Some(trimmed.to_string())
        } else if let Some(pos) = lower.find("magnet:?xt=urn:") {
            let token: String = trimmed[pos..]
                .chars()
                .take_while(|c| !c.is_whitespace() && *c != '"' && *c != '\'' && *c != '>')
                .collect();
            if token.len() > 24 {
                Some(token)
            } else {
                None
            }
        } else if let Some(pos) = lower.find("thunder://") {
            let token: String = trimmed[pos..]
                .chars()
                .take_while(|c| !c.is_whitespace() && *c != '"' && *c != '\'' && *c != '>')
                .collect();
            if token.len() > 16 {
                Some(token)
            } else {
                None
            }
        } else {
            None
        };

        if let Some(link) = candidate {
            if seen.insert(link.clone()) {
                results.push(link);
            }
        }
    }

    results
}
