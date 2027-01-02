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
  priority?: number;
  download_subtitles?: boolean;
  embed_thumbnail?: boolean;
  retry_count: number;
  max_retries: number;
  error_message: string | null;
  created_at: number;
  updated_at: number;
  completed_at: number | null;
}

export interface WebDavProfile {
  id: string;
  name: string;
  base_url: string;
  username: string;
  password: string;
  root_path: string;
}

export interface WebDavEntry {
  name: string;
  path: string;
  download_url: string;
  is_dir: boolean;
  size_bytes: number;
  modified_at?: string | null;
  content_type?: string | null;
}

export interface WebDavListResponse {
  profile_id: string;
  profile_name: string;
  current_path: string;
  entries: WebDavEntry[];
  elapsed_ms: number;
}

export interface FileChecksumResult {
  file_path: string;
  file_size: number;
  sha256: string;
  md5: string;
  expected?: string | null;
  matched?: boolean | null;
  matched_algorithm?: string | null;
  elapsed_ms: number;
}

export interface ExtractArchiveResult {
  archive_path: string;
  output_dir: string;
  extracted_files: number;
  total_bytes: number;
}

export interface PlaylistEntry {
  index: number;
  id: string;
  title: string;
  url: string;
  duration_sec?: number | null;
  uploader?: string | null;
  thumbnail?: string | null;
}

export interface PlaylistInspectResponse {
  title: string;
  uploader?: string | null;
  webpage_url: string;
  entries: PlaylistEntry[];
}

export interface OpenTorrentFilePayload {
  file_name: string;
  content_base64: string;
}

export interface TaskCompletedEvent {
  id: string;
  name: string;
  file_path?: string | null;
  total_bytes: number;
}

export interface AllDownloadsCompletedEvent {
  action: "none" | "sleep" | "shutdown";
  completed_count: number;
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
  cloud_torrent_meta?: boolean;
  cf_worker_url: string;
  cf_worker_token: string;
  cf_worker_mode: "off" | "domains" | "all";
  cf_worker_domains: string;
  auto_check_updates: boolean;
  update_repo: string;
  youtube_cookies_path: string;
  youtube_cookies_browser: "auto" | "none" | "firefox" | "edge" | "chrome";
  search_api_url?: string;
  search_app_key?: string;
  search_timeout_secs?: number;
  auto_categorize?: boolean;
  disk_space_check?: boolean;
  auto_extract_zip?: boolean;
  notify_on_complete?: boolean;
  sound_on_complete?: boolean;
  post_complete_action?: "none" | "sleep" | "shutdown";
  quiet_mode_speed_bps?: number;
  auto_start_windows?: boolean;
  register_bt_protocols?: boolean;
  download_subtitles?: boolean;
  embed_thumbnail?: boolean;
  webdav_profiles?: WebDavProfile[];
}

export interface PanSearchRequest {
  kw: string;
}

export interface PanSearchItem {
  cloud_type: string;
  url: string;
  password: string;
  note: string;
  datetime: string;
  source: string;
  images: string[];
  is_direct_download: boolean;
}

export interface PanCloudGroup {
  cloud_type: string;
  count: number;
}

export interface PanSearchResponse {
  kw: string;
  total: number;
  items: PanSearchItem[];
  groups: PanCloudGroup[];
  elapsed_ms: number;
}

export interface PanTestConnectionRequest {
  api_url: string;
  app_key: string;
  timeout_secs: number;
}

export interface PanTestConnectionResponse {
  ok: boolean;
  message: string;
  elapsed_ms: number;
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
  disk_free_bytes?: number;
  cache_disk_free_bytes?: number;
  upnp_status?: string;
  upnp_mapped?: boolean;
  bt_listen_port?: number;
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
  download_subtitles?: boolean;
  embed_thumbnail?: boolean;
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

export type NavFilter =
  | "all"
  | "active"
  | "paused"
  | "completed"
  | "error"
  | "search"
  | "webdav"
  | "settings";
