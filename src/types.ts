export type TaskKind = "http" | "torrent" | "hls" | "yt_dlp";

export type TaskStatus =
  | "queued"
  | "fetching_meta"
  | "downloading"
  | "paused"
  | "seeding"
  | "completed"
  | "error";

export interface SegmentState {
  id: number;
  start: number;
  end: number;
  downloaded: number;
  completed: boolean;
}

export interface TorrentFileInfo {
  index: number;
  name: string;
  length: number;
  downloaded: number;
  included: boolean;
}

export interface DownloadTask {
  id: string;
  kind: TaskKind;
  name: string;
  source: string;
  save_dir: string;
  file_path: string | null;
  temp_path?: string | null;
  status: TaskStatus;
  total_bytes: number;
  downloaded_bytes: number;
  uploaded_bytes: number;
  download_speed: number;
  upload_speed: number;
  eta_seconds: number | null;
  progress: number;
  threads: number;
  peers_live: number;
  peers_seen: number;
  supports_range: boolean;
  segments: SegmentState[];
  files: TorrentFileInfo[];
  info_hash: string | null;
  quality?: string | null;
  status_note?: string | null;
  retry_count: number;
  max_retries: number;
  error_message: string | null;
  created_at: number;
  updated_at: number;
  completed_at: number | null;
}

export interface EngineSettings {
  download_dir: string;
  cache_dir: string;
  disk_cache_mb: number;
  max_concurrent_downloads: number;
  http_threads: number;
  max_download_speed_bps: number;
  max_upload_speed_bps: number;
  max_retries: number;
  enable_dht: boolean;
  enable_upnp: boolean;
  seed_after_complete: boolean;
  user_agent: string;
  clipboard_monitor: boolean;
  clipboard_auto_popup: boolean;
  minimize_to_tray_on_close: boolean;
  auto_sync_trackers: boolean;
  bt_proxy_url: string;
  use_aria2_bt: boolean;
  bt_force_encryption: boolean;
  cf_worker_url: string;
  cf_worker_token: string;
  cf_worker_mode: "off" | "domains" | "all";
  cf_worker_domains: string;
  auto_check_updates: boolean;
  update_repo: string;
  youtube_cookies_path: string;
  youtube_cookies_browser: "auto" | "none" | "firefox" | "edge" | "chrome";
}

export type DuplicatePolicy = "overwrite" | "skip" | "rename" | "resume_existing";

export interface DuplicateTaskMatch {
  input_source: string;
  normalized_source: string;
  existing_task_id: string;
  existing_name: string;
  existing_status: TaskStatus;
  existing_progress: number;
  existing_total_bytes: number;
  existing_downloaded_bytes: number;
  existing_file_path: string | null;
}

export interface DuplicatePromptPayload {
  request: AddTaskRequest;
  duplicates: DuplicateTaskMatch[];
}

export interface UpdateCheckResult {
  current_version: string;
  latest_version: string;
  has_update: boolean;
  release_name: string;
  release_notes: string;
  release_url: string;
  asset_name: string | null;
  download_url: string | null;
  asset_size: number;
  published_at: string | null;
}

export interface UpdateProgressEvent {
  stage: "downloading" | "launching" | "error";
  downloaded_bytes: number;
  total_bytes: number;
  progress: number;
  speed_bps: number;
  message: string;
}

export interface GlobalStats {
  download_speed: number;
  upload_speed: number;
  active_count: number;
  queued_count: number;
  completed_count: number;
  paused_count: number;
  error_count: number;
  dht_enabled: boolean;
  dht_peers: number;
  speed_limit_bps: number;
  bt_engine_name: string;
  cf_worker_active: boolean;
}

export interface EngineSnapshot {
  tasks: DownloadTask[];
  stats: GlobalStats;
}

export interface AddTaskRequest {
  source: string;
  save_dir?: string;
  file_name?: string;
  threads?: number;
  start_immediately?: boolean;
  headers?: Record<string, string>;
  audio_url?: string;
  quality?: string;
  duplicate_policy?: DuplicatePolicy;
}

export interface AddTorrentBytesRequest {
  file_name: string;
  content_base64: string;
  save_dir?: string;
  start_immediately?: boolean;
  only_files?: number[];
}

export interface TorrentPreviewRequest {
  file_name: string;
  content_base64: string;
}

export interface TorrentPreviewResponse {
  name: string;
  info_hash: string;
  total_bytes: number;
  files: TorrentFileInfo[];
}

export interface ClipboardDetectedPayload {
  links: string[];
  raw: string;
  file_name?: string;
  file_size?: number;
  headers?: Record<string, string>;
  source_label?: string;
}

export type NavFilter = "all" | "active" | "paused" | "completed" | "error" | "settings";
