use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;

pub const DEFAULT_BROWSER_USER_AGENT: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/134.0.0.0 Safari/537.36";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskKind {
    Http,
    Torrent,
    Hls,
    YtDlp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    Queued,
    FetchingMeta,
    Downloading,
    Paused,
    Seeding,
    Completed,
    Error,
}

impl TaskStatus {
    pub fn is_active(&self) -> bool {
        matches!(self, TaskStatus::FetchingMeta | TaskStatus::Downloading)
    }

    pub fn is_terminal(&self) -> bool {
        matches!(self, TaskStatus::Completed)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SegmentState {
    pub id: u32,
    pub start: u64,
    pub end: u64,
    pub downloaded: u64,
    pub completed: bool,
}

impl SegmentState {
    pub fn total_len(&self) -> u64 {
        if self.end >= self.start {
            self.end - self.start + 1
        } else {
            0
        }
    }

    pub fn current_offset(&self) -> u64 {
        self.start.saturating_add(self.downloaded)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TorrentFileInfo {
    pub index: usize,
    pub name: String,
    pub length: u64,
    pub downloaded: u64,
    pub included: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DownloadTask {
    pub id: String,
    pub kind: TaskKind,
    pub name: String,
    pub source: String,
    pub save_dir: String,
    pub file_path: Option<String>,
    /// Exact path of active temporary `.pikrush.part` cache file (supports custom cache_dir & bulletproof resume).
    #[serde(default)]
    pub temp_path: Option<String>,
    pub status: TaskStatus,
    pub total_bytes: u64,
    pub downloaded_bytes: u64,
    pub uploaded_bytes: u64,
    pub download_speed: u64,
    pub upload_speed: u64,
    pub eta_seconds: Option<u64>,
    pub progress: f64,
    pub threads: u32,
    pub peers_live: u32,
    pub peers_seen: u32,
    pub supports_range: bool,
    pub segments: Vec<SegmentState>,
    pub files: Vec<TorrentFileInfo>,
    pub info_hash: Option<String>,
    /// Optional HTTP request headers (Referer, Cookie, Origin, User-Agent) captured by browser extension.
    #[serde(default)]
    pub headers: HashMap<String, String>,
    /// Optional separate DASH audio stream URL to merge with video stream.
    #[serde(default)]
    pub audio_url: Option<String>,
    /// Optional preferred quality preset for YouTube/yt-dlp tasks ("best" | "2160p" | "1440p" | "1080p" | "720p" | "audio").
    #[serde(default)]
    pub quality: Option<String>,
    /// Optional non-error transient stage note (e.g., auto-provisioning yt-dlp/ffmpeg or lossless merging).
    #[serde(default)]
    pub status_note: Option<String>,
    pub retry_count: u32,
    pub max_retries: u32,
    pub error_message: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
    pub completed_at: Option<i64>,
}

impl DownloadTask {
    pub fn recompute_progress(&mut self) {
        if self.total_bytes > 0 {
            let pct = (self.downloaded_bytes as f64 / self.total_bytes as f64) * 100.0;
            self.progress = pct.clamp(0.0, 100.0);
        } else if self.status == TaskStatus::Completed {
            self.progress = 100.0;
        } else {
            self.progress = 0.0;
        }

        if self.status == TaskStatus::Downloading
            && self.download_speed > 0
            && self.total_bytes > self.downloaded_bytes
        {
            self.eta_seconds = Some((self.total_bytes - self.downloaded_bytes) / self.download_speed);
        } else {
            self.eta_seconds = None;
        }
    }
}

fn default_true() -> bool {
    true
}

fn default_disk_cache_mb() -> u32 {
    64
}

fn default_cf_mode() -> String {
    "domains".to_string()
}

fn default_cf_domains() -> String {
    "github.com, raw.githubusercontent.com, objects.githubusercontent.com, release-assets.githubusercontent.com, codeload.github.com, huggingface.co, archive.org, sourceforge.net".to_string()
}

fn default_update_repo() -> String {
    "kaiyang-gif/pikrush".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EngineSettings {
    pub download_dir: String,
    /// Optional custom directory for temporary `.pikrush.part` / HLS / DASH cache files.
    /// When empty, temporary cache files are placed next to target files in `download_dir`.
    #[serde(default)]
    pub cache_dir: String,
    /// Total in-memory disk write cache budget in MiB (8..=512, default 64 MiB).
    /// Distributed across HTTP segment workers and passed to aria2c `--disk-cache`.
    #[serde(default = "default_disk_cache_mb")]
    pub disk_cache_mb: u32,
    pub max_concurrent_downloads: u32,
    pub http_threads: u32,
    /// 0 means unlimited bandwidth (default).
    pub max_download_speed_bps: u64,
    /// 0 means unlimited upload bandwidth.
    pub max_upload_speed_bps: u64,
    pub max_retries: u32,
    /// Mainline DHT enabled by default for trackerless BitTorrent & Magnet peer discovery.
    pub enable_dht: bool,
    pub enable_upnp: bool,
    pub seed_after_complete: bool,
    pub user_agent: String,
    /// Monitor system clipboard for magnet / torrent / thunder / direct download links.
    #[serde(default = "default_true")]
    pub clipboard_monitor: bool,
    /// Bring window to front and open quick-add popup when clipboard link is detected.
    #[serde(default = "default_true")]
    pub clipboard_auto_popup: bool,
    /// Hide to system tray instead of exiting when clicking the window close button.
    #[serde(default = "default_true")]
    pub minimize_to_tray_on_close: bool,
    /// Automatically merge built-in and auto-updated high-availability public trackers in background (zero manual config).
    #[serde(default = "default_true")]
    pub auto_sync_trackers: bool,
    /// Optional SOCKS5/HTTP proxy for BitTorrent peer/tracker traffic, e.g. socks5://127.0.0.1:7890
    #[serde(default)]
    pub bt_proxy_url: String,
    /// Prefer embedded aria2c BitTorrent engine with forced RC4 encryption and dual-stack DHT.
    #[serde(default = "default_true")]
    pub use_aria2_bt: bool,
    /// Force BitTorrent protocol encryption (MSE/PE) to bypass ISP DPI throttling.
    #[serde(default = "default_true")]
    pub bt_force_encryption: bool,
    /// Optional Cloudflare Worker base URL for free overseas HTTP direct-link acceleration.
    #[serde(default)]
    pub cf_worker_url: String,
    /// Optional secret token matching AUTH_TOKEN in the user's Cloudflare Worker.
    #[serde(default)]
    pub cf_worker_token: String,
    /// "off" | "domains" | "all"
    #[serde(default = "default_cf_mode")]
    pub cf_worker_mode: String,
    /// Comma-separated hostnames accelerated via Cloudflare Worker when mode == "domains".
    #[serde(default = "default_cf_domains")]
    pub cf_worker_domains: String,
    /// Automatically check GitHub Releases for new PikRush versions on startup.
    #[serde(default = "default_true")]
    pub auto_check_updates: bool,
    /// GitHub repo in "owner/repo" format for 1-click online updates.
    #[serde(default = "default_update_repo")]
    pub update_repo: String,
    /// Optional Netscape `cookies.txt` file path for YouTube authenticated downloads (bypasses VPN IP bot-gate).
    #[serde(default)]
    pub youtube_cookies_path: String,
    /// Browser cookie auto-import policy for YouTube: "auto" | "none" | "firefox" | "edge" | "chrome".
    #[serde(default = "default_youtube_cookies_browser")]
    pub youtube_cookies_browser: String,
}

fn default_youtube_cookies_browser() -> String {
    "auto".to_string()
}

impl Default for EngineSettings {
    fn default() -> Self {
        let download_dir = dirs::download_dir()
            .or_else(|| dirs::home_dir().map(|h| h.join("Downloads")))
            .unwrap_or_else(|| PathBuf::from("./downloads"))
            .join("PikRush")
            .to_string_lossy()
            .to_string();

        Self {
            download_dir,
            cache_dir: String::new(),
            disk_cache_mb: default_disk_cache_mb(),
            max_concurrent_downloads: 5,
            http_threads: 16,
            max_download_speed_bps: 0, // Unlimited by default
            max_upload_speed_bps: 0,
            max_retries: 5,
            enable_dht: true,
            enable_upnp: true,
            seed_after_complete: false,
            user_agent: DEFAULT_BROWSER_USER_AGENT.to_string(),
            clipboard_monitor: true,
            clipboard_auto_popup: true,
            minimize_to_tray_on_close: true,
            auto_sync_trackers: true,
            bt_proxy_url: String::new(),
            use_aria2_bt: true,
            bt_force_encryption: true,
            cf_worker_url: String::new(),
            cf_worker_token: String::new(),
            cf_worker_mode: default_cf_mode(),
            cf_worker_domains: default_cf_domains(),
            auto_check_updates: true,
            update_repo: default_update_repo(),
            youtube_cookies_path: String::new(),
            youtube_cookies_browser: default_youtube_cookies_browser(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DuplicatePolicy {
    Overwrite,
    Skip,
    Rename,
    ResumeExisting,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DuplicateTaskMatch {
    pub input_source: String,
    pub normalized_source: String,
    pub existing_task_id: String,
    pub existing_name: String,
    pub existing_status: TaskStatus,
    pub existing_progress: f64,
    pub existing_total_bytes: u64,
    pub existing_downloaded_bytes: u64,
    pub existing_file_path: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateCheckResult {
    pub current_version: String,
    pub latest_version: String,
    pub has_update: bool,
    pub release_name: String,
    pub release_notes: String,
    pub release_url: String,
    pub asset_name: Option<String>,
    pub download_url: Option<String>,
    pub asset_size: u64,
    pub published_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateProgressEvent {
    pub stage: String, // "downloading" | "launching" | "error"
    pub downloaded_bytes: u64,
    pub total_bytes: u64,
    pub progress: f64,
    pub speed_bps: u64,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AddTaskRequest {
    /// One or more URLs / Magnet links separated by newlines.
    pub source: String,
    pub save_dir: Option<String>,
    pub file_name: Option<String>,
    pub threads: Option<u32>,
    pub start_immediately: Option<bool>,
    /// Optional per-request HTTP headers (Referer, Cookie, Origin, User-Agent).
    #[serde(default)]
    pub headers: Option<HashMap<String, String>>,
    /// Optional separate audio URL for DASH (e.g. Bilibili / YouTube) highest-quality video+audio merging.
    #[serde(default)]
    pub audio_url: Option<String>,
    /// Optional preferred quality preset for YouTube/yt-dlp tasks ("best" | "2160p" | "1440p" | "1080p" | "720p" | "audio").
    #[serde(default)]
    pub quality: Option<String>,
    /// How to handle links that duplicate an existing task (None defaults to Rename for API compat).
    #[serde(default)]
    pub duplicate_policy: Option<DuplicatePolicy>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AddTorrentBytesRequest {
    pub file_name: String,
    /// Base64-encoded `.torrent` file bytes.
    pub content_base64: String,
    pub save_dir: Option<String>,
    pub start_immediately: Option<bool>,
    /// Optional explicit file indices to download; None downloads all files.
    #[serde(default)]
    pub only_files: Option<Vec<usize>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TorrentPreviewRequest {
    pub file_name: String,
    pub content_base64: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TorrentPreviewResponse {
    pub name: String,
    pub info_hash: String,
    pub total_bytes: u64,
    pub files: Vec<TorrentFileInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateTorrentFilesRequest {
    pub task_id: String,
    pub only_files: Vec<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GlobalStats {
    pub download_speed: u64,
    pub upload_speed: u64,
    pub active_count: u32,
    pub queued_count: u32,
    pub completed_count: u32,
    pub paused_count: u32,
    pub error_count: u32,
    pub dht_enabled: bool,
    pub dht_peers: u32,
    pub speed_limit_bps: u64,
    /// Active BitTorrent engine label ("aria2" or "librqbit")
    #[serde(default)]
    pub bt_engine_name: String,
    /// Whether Cloudflare Worker direct-link acceleration is configured and active
    #[serde(default)]
    pub cf_worker_active: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EngineSnapshot {
    pub tasks: Vec<DownloadTask>,
    pub stats: GlobalStats,
}

pub fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}
