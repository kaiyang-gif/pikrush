use crate::bt_engine::{
    load_initial_trackers, refresh_public_trackers_to_cache, BtTaskSnapshot,
};
use crate::model::{EngineSettings, TorrentFileInfo};
use anyhow::{anyhow, Context, Result};
use base64::Engine as _;
use reqwest::Client;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::process::{Child, Command};
use tokio::sync::{Mutex, RwLock};
use tracing::{info, warn};
use uuid::Uuid;

pub struct Aria2BtEngine {
    rpc_url: String,
    rpc_secret: String,
    http: Client,
    child: Mutex<Option<Child>>,
    /// Maps PikRush task_id -> aria2 GID
    handles: RwLock<HashMap<String, String>>,
    dht_enabled: bool,
    live_peer_sum: AtomicU32,
    tracker_count: Arc<AtomicU32>,
    shutdown_flag: AtomicBool,
}

pub fn find_aria2c_binary(bundled_hint: Option<&Path>) -> Option<PathBuf> {
    let bin_name = if cfg!(windows) { "aria2c.exe" } else { "aria2c" };

    // 1. Explicit Tauri bundled resource path
    if let Some(hint) = bundled_hint {
        if hint.is_file() {
            return Some(hint.to_path_buf());
        }
        for cand in [hint.join("bin").join(bin_name), hint.join(bin_name)] {
            if cand.is_file() {
                return Some(cand);
            }
        }
    }

    // 2. Environment override
    if let Ok(env_path) = std::env::var("PIKRUSH_ARIA2_PATH") {
        let p = PathBuf::from(env_path);
        if p.is_file() {
            return Some(p);
        }
    }

    // 3. Adjacent to current executable (portable / bundled Windows layout)
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            for cand in [
                dir.join("bin").join(bin_name),
                dir.join("resources").join("bin").join(bin_name),
                dir.join(bin_name),
            ] {
                if cand.is_file() {
                    return Some(cand);
                }
            }
        }
    }

    // 4. Search system PATH
    if let Ok(path_var) = std::env::var("PATH") {
        for entry in std::env::split_paths(&path_var) {
            let cand = entry.join(bin_name);
            if cand.is_file() {
                return Some(cand);
            }
        }
    }

    None
}

impl Aria2BtEngine {
    pub async fn try_start(
        data_dir: &Path,
        settings: &EngineSettings,
        bundled_hint: Option<&Path>,
    ) -> Result<Self> {
        let bin_path = find_aria2c_binary(bundled_hint)
            .ok_or_else(|| anyhow!("aria2c binary not found in bundle or PATH"))?;

        let port = pick_free_local_port()?;
        let rpc_secret = Uuid::new_v4().simple().to_string();
        let rpc_url = format!("http://127.0.0.1:{port}/jsonrpc");

        tokio::fs::create_dir_all(data_dir).await.ok();
        let default_dir = PathBuf::from(&settings.download_dir);
        tokio::fs::create_dir_all(&default_dir).await.ok();

        let dht_file = data_dir.join("aria2_dht.dat");
        let dht6_file = data_dir.join("aria2_dht6.dat");
        let session_file = data_dir.join("aria2.session");
        let cache_file = data_dir.join("auto_trackers.txt");

        let trackers = if settings.auto_sync_trackers {
            load_initial_trackers(&cache_file).await
        } else {
            Vec::new()
        };
        let initial_tracker_count = trackers.len() as u32;

        let mut cmd = Command::new(&bin_path);
        cmd.arg("--enable-rpc=true")
            .arg("--rpc-listen-all=false")
            .arg(format!("--rpc-listen-port={port}"))
            .arg(format!("--rpc-secret={rpc_secret}"))
            .arg("--rpc-max-request-size=32M")
            .arg(format!("--dir={}", default_dir.display()))
            .arg("--continue=true")
            .arg("--allow-overwrite=true")
            .arg("--auto-file-renaming=false")
            .arg("--file-allocation=none")
            .arg(format!("--disk-cache={}M", settings.disk_cache_mb.clamp(8, 512)))
            .arg("--follow-torrent=true")
            .arg("--bt-save-metadata=true")
            .arg("--bt-load-saved-metadata=true")
            .arg("--bt-metadata-only=false")
            .arg("--bt-remove-unselected-file=false")
            .arg("--enable-peer-exchange=true")
            .arg("--bt-enable-lpd=true")
            .arg("--bt-max-peers=256")
            .arg("--bt-request-peer-speed-limit=10M")
            .arg("--bt-max-open-files=256")
            .arg("--bt-tracker-connect-timeout=10")
            .arg("--bt-tracker-timeout=10")
            .arg("--listen-port=51413-52413")
            .arg("--dht-listen-port=51413-52413")
            .arg("--peer-agent=qBittorrent/4.6.7")
            .arg("--peer-id-prefix=-qB4670-")
            .arg(format!(
                "--max-overall-download-limit={}",
                settings.max_download_speed_bps
            ))
            .arg(format!(
                "--max-overall-upload-limit={}",
                settings.max_upload_speed_bps
            ))
            .arg(format!("--save-session={}", session_file.display()))
            .arg("--save-session-interval=15")
            .arg("--quiet=true");

        if session_file.exists() {
            cmd.arg(format!("--input-file={}", session_file.display()));
        }

        if settings.enable_dht {
            cmd.arg("--enable-dht=true")
                .arg("--enable-dht6=true")
                .arg(format!("--dht-file-path={}", dht_file.display()))
                .arg(format!("--dht-file-path6={}", dht6_file.display()))
                .arg("--dht-entry-point=dht.transmissionbt.com:6881")
                .arg("--dht-entry-point6=dht.transmissionbt.com:6881");
        } else {
            cmd.arg("--enable-dht=false").arg("--enable-dht6=false");
        }

        if settings.bt_force_encryption {
            cmd.arg("--bt-force-encryption=true")
                .arg("--bt-require-crypto=true")
                .arg("--bt-min-crypto-level=arc4");
        } else {
            cmd.arg("--bt-force-encryption=false")
                .arg("--bt-require-crypto=false");
        }

        if !settings.seed_after_complete {
            cmd.arg("--seed-time=0");
        }

        if !trackers.is_empty() {
            cmd.arg(format!("--bt-tracker={}", trackers.join(",")));
        }

        let proxy = settings.bt_proxy_url.trim();
        if !proxy.is_empty() {
            cmd.arg(format!("--all-proxy={proxy}"));
        }

        cmd.stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true);

        // Hide console window on Windows
        #[cfg(windows)]
        {
            const CREATE_NO_WINDOW: u32 = 0x08000000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let child = cmd
            .spawn()
            .with_context(|| format!("failed to spawn aria2c from {}", bin_path.display()))?;

        let http = Client::builder()
            .timeout(Duration::from_secs(10))
            .no_proxy()
            .build()?;

        let tracker_count = Arc::new(AtomicU32::new(initial_tracker_count));
        let engine = Self {
            rpc_url,
            rpc_secret,
            http,
            child: Mutex::new(Some(child)),
            handles: RwLock::new(HashMap::new()),
            dht_enabled: settings.enable_dht,
            live_peer_sum: AtomicU32::new(0),
            tracker_count: tracker_count.clone(),
            shutdown_flag: AtomicBool::new(false),
        };

        // Wait up to 4 seconds for aria2c JSON-RPC to become ready (fast 30ms poll for snappy startup)
        let mut ready = false;
        for _ in 0..130 {
            if engine.rpc_call("aria2.getVersion", vec![]).await.is_ok() {
                ready = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
        if !ready {
            engine.stop().await;
            return Err(anyhow!("aria2c RPC did not become ready on port {port}"));
        }

        info!(
            bin = %bin_path.display(),
            port = port,
            encrypted = settings.bt_force_encryption,
            dht = settings.enable_dht,
            trackers = initial_tracker_count,
            "aria2c encrypted BitTorrent sidecar started"
        );

        // Refresh live public trackers silently in background and push directly to aria2c
        if settings.auto_sync_trackers {
            let rpc_url = engine.rpc_url.clone();
            let rpc_secret = engine.rpc_secret.clone();
            let http = engine.http.clone();
            let cache_path = cache_file.clone();
            tokio::spawn(async move {
                if let Some(fresh) = refresh_public_trackers_to_cache(&cache_path).await {
                    let count = fresh.len() as u32;
                    let joined = fresh.join(",");
                    let body = json!({
                        "jsonrpc": "2.0",
                        "id": "pikrush-trackers",
                        "method": "aria2.changeGlobalOption",
                        "params": [format!("token:{rpc_secret}"), { "bt-tracker": joined }]
                    });
                    if let Ok(payload) = serde_json::to_vec(&body) {
                        if let Ok(resp) = http
                            .post(&rpc_url)
                            .header(reqwest::header::CONTENT_TYPE, "application/json")
                            .body(payload)
                            .send()
                            .await
                        {
                            if resp.status().is_success() {
                                tracker_count.store(count, Ordering::Relaxed);
                                info!(count = count, "pushed auto-synced public trackers to aria2c");
                            }
                        }
                    }
                }
            });
        }

        Ok(engine)
    }

    async fn rpc_call(&self, method: &str, mut params: Vec<Value>) -> Result<Value> {
        let mut full_params = Vec::with_capacity(params.len() + 1);
        full_params.push(Value::String(format!("token:{}", self.rpc_secret)));
        full_params.append(&mut params);

        let body = json!({
            "jsonrpc": "2.0",
            "id": "pikrush",
            "method": method,
            "params": full_params,
        });
        let payload = serde_json::to_vec(&body)?;

        let resp = self
            .http
            .post(&self.rpc_url)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(payload)
            .send()
            .await
            .with_context(|| format!("aria2 RPC call {method} network error"))?;

        let raw_bytes = resp
            .bytes()
            .await
            .with_context(|| format!("aria2 RPC call {method} read error"))?;
        let val: Value = serde_json::from_slice(&raw_bytes)
            .with_context(|| format!("aria2 RPC call {method} invalid json"))?;

        if let Some(err) = val.get("error") {
            let msg = err
                .get("message")
                .and_then(|m| m.as_str())
                .unwrap_or("unknown aria2 error");
            return Err(anyhow!("aria2 {method}: {msg}"));
        }

        Ok(val.get("result").cloned().unwrap_or(Value::Null))
    }

    pub async fn apply_limits(&self, download_bps: u64, upload_bps: u64) {
        let _ = self
            .rpc_call(
                "aria2.changeGlobalOption",
                vec![json!({
                    "max-overall-download-limit": download_bps.to_string(),
                    "max-overall-upload-limit": upload_bps.to_string(),
                })],
            )
            .await;
    }

    pub fn dht_status(&self) -> (bool, u32) {
        let peers = self.live_peer_sum.load(Ordering::Relaxed);
        let fallback_hint = self.tracker_count.load(Ordering::Relaxed);
        // Report live connected BT peers when active, or active auto-tracker count when idle
        (self.dht_enabled, if peers > 0 { peers } else { fallback_hint })
    }

    pub async fn add_magnet_or_url(
        &self,
        task_id: &str,
        source: &str,
        save_dir: &str,
        paused: bool,
    ) -> Result<BtTaskSnapshot> {
        tokio::fs::create_dir_all(save_dir).await.ok();
        let mut opts = serde_json::Map::new();
        opts.insert("dir".to_string(), json!(save_dir));
        if paused {
            opts.insert("pause".to_string(), json!("true"));
        }

        let res = self
            .rpc_call("aria2.addUri", vec![json!([source]), Value::Object(opts)])
            .await?;
        let gid = res
            .as_str()
            .ok_or_else(|| anyhow!("aria2.addUri did not return a gid"))?
            .to_string();

        self.handles
            .write()
            .await
            .insert(task_id.to_string(), gid.clone());
        self.fetch_snapshot_for_gid(task_id, &gid).await
    }

    pub async fn add_torrent_bytes(
        &self,
        task_id: &str,
        bytes: Vec<u8>,
        save_dir: &str,
        paused: bool,
        only_files: Option<Vec<usize>>,
    ) -> Result<BtTaskSnapshot> {
        tokio::fs::create_dir_all(save_dir).await.ok();
        let b64 = base64::engine::general_purpose::STANDARD.encode(bytes);

        let mut opts = serde_json::Map::new();
        opts.insert("dir".to_string(), json!(save_dir));
        if paused {
            opts.insert("pause".to_string(), json!("true"));
        }
        if let Some(indices) = only_files.filter(|v| !v.is_empty()) {
            // aria2 uses 1-based file indices in `select-file`
            let spec: String = indices
                .into_iter()
                .map(|i| (i + 1).to_string())
                .collect::<Vec<_>>()
                .join(",");
            opts.insert("select-file".to_string(), json!(spec));
        }

        let res = self
            .rpc_call(
                "aria2.addTorrent",
                vec![json!(b64), json!([]), Value::Object(opts)],
            )
            .await?;
        let gid = res
            .as_str()
            .ok_or_else(|| anyhow!("aria2.addTorrent did not return a gid"))?
            .to_string();

        self.handles
            .write()
            .await
            .insert(task_id.to_string(), gid.clone());
        self.fetch_snapshot_for_gid(task_id, &gid).await
    }

    pub async fn update_only_files(
        &self,
        task_id: &str,
        only_files: &[usize],
    ) -> Result<BtTaskSnapshot> {
        if only_files.is_empty() {
            return Err(anyhow!("请至少勾选一个要下载的文件"));
        }
        let gid = self
            .handles
            .read()
            .await
            .get(task_id)
            .cloned()
            .ok_or_else(|| anyhow!("该种子尚未在 aria2 中初始化"))?;

        let current = self.rpc_call("aria2.tellStatus", vec![json!(&gid)]).await?;
        let was_active = current.get("status").and_then(|s| s.as_str()) == Some("active");

        if was_active {
            let _ = self.rpc_call("aria2.forcePause", vec![json!(&gid)]).await;
            tokio::time::sleep(Duration::from_millis(120)).await;
        }

        let spec: String = only_files
            .iter()
            .map(|i| (i + 1).to_string())
            .collect::<Vec<_>>()
            .join(",");

        self.rpc_call(
            "aria2.changeOption",
            vec![json!(&gid), json!({ "select-file": spec })],
        )
        .await?;

        if was_active {
            let _ = self.rpc_call("aria2.unpause", vec![json!(&gid)]).await;
        }

        self.fetch_snapshot_for_gid(task_id, &gid).await
    }

    pub async fn try_rebind_by_info_hash(&self, task_id: &str, info_hash: &str) -> bool {
        let mut all = Vec::new();
        if let Ok(Value::Array(a)) = self.rpc_call("aria2.tellActive", vec![]).await {
            all.extend(a);
        }
        if let Ok(Value::Array(w)) = self
            .rpc_call("aria2.tellWaiting", vec![json!(0), json!(200)])
            .await
        {
            all.extend(w);
        }
        if let Ok(Value::Array(s)) = self
            .rpc_call("aria2.tellStopped", vec![json!(0), json!(200)])
            .await
        {
            all.extend(s);
        }

        for item in all {
            let ih = item.get("infoHash").and_then(|v| v.as_str()).unwrap_or("");
            if !ih.is_empty() && ih.eq_ignore_ascii_case(info_hash) {
                if let Some(gid) = item.get("gid").and_then(|v| v.as_str()) {
                    self.handles
                        .write()
                        .await
                        .insert(task_id.to_string(), gid.to_string());
                    return true;
                }
            }
        }
        false
    }

    pub async fn get_snapshot(&self, task_id: &str) -> Option<BtTaskSnapshot> {
        let gid = self.handles.read().await.get(task_id).cloned()?;
        self.fetch_snapshot_for_gid(task_id, &gid).await.ok()
    }

    async fn fetch_snapshot_for_gid(&self, task_id: &str, gid: &str) -> Result<BtTaskSnapshot> {
        let mut status = self.rpc_call("aria2.tellStatus", vec![json!(gid)]).await?;

        // CRITICAL: Magnet links in aria2 finish metadata GID and spawn a new GID in `followedBy`!
        if let Some(next_gid) = status
            .get("followedBy")
            .and_then(|v| v.as_array())
            .and_then(|arr| arr.first())
            .and_then(|v| v.as_str())
        {
            let next_gid = next_gid.to_string();
            info!(task_id = %task_id, old_gid = %gid, new_gid = %next_gid, "aria2 magnet metadata resolved; following download GID");
            self.handles
                .write()
                .await
                .insert(task_id.to_string(), next_gid.clone());
            status = self.rpc_call("aria2.tellStatus", vec![json!(next_gid)]).await?;
        }

        let snap = parse_aria2_status(&status);
        if snap.peers_live > 0 {
            self.live_peer_sum.store(snap.peers_live, Ordering::Relaxed);
        }
        Ok(snap)
    }

    pub async fn pause(&self, task_id: &str) -> Result<()> {
        let gid = match self.handles.read().await.get(task_id).cloned() {
            Some(g) => g,
            None => return Ok(()),
        };
        let _ = self.rpc_call("aria2.forcePause", vec![json!(gid)]).await;
        Ok(())
    }

    pub async fn resume(&self, task_id: &str) -> Result<bool> {
        let gid = match self.handles.read().await.get(task_id).cloned() {
            Some(g) => g,
            None => return Ok(false),
        };
        if self.rpc_call("aria2.unpause", vec![json!(gid)]).await.is_ok() {
            return Ok(true);
        }
        Ok(false)
    }

    pub async fn delete(&self, task_id: &str, delete_files: bool) -> Result<()> {
        let gid = self.handles.write().await.remove(task_id);
        if let Some(g) = gid {
            let snap = self.rpc_call("aria2.tellStatus", vec![json!(&g)]).await.ok();
            let _ = self.rpc_call("aria2.forceRemove", vec![json!(&g)]).await;
            let _ = self
                .rpc_call("aria2.removeDownloadResult", vec![json!(&g)])
                .await;
            if delete_files {
                if let Some(val) = snap {
                    if let Some(files) = val.get("files").and_then(|f| f.as_array()) {
                        for f in files {
                            if let Some(p) = f.get("path").and_then(|s| s.as_str()) {
                                if !p.is_empty() {
                                    let _ = tokio::fs::remove_file(p).await;
                                    let _ = tokio::fs::remove_file(format!("{p}.aria2")).await;
                                }
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }

    pub async fn stop(&self) {
        if self.shutdown_flag.swap(true, Ordering::SeqCst) {
            return;
        }
        let _ = self.rpc_call("aria2.saveSession", vec![]).await;
        let _ = self.rpc_call("aria2.forceShutdown", vec![]).await;
        tokio::time::sleep(Duration::from_millis(120)).await;
        if let Some(mut child) = self.child.lock().await.take() {
            let _ = child.kill().await;
        }
    }
}

fn parse_u64(val: &Value, key: &str) -> u64 {
    val.get(key)
        .and_then(|v| {
            v.as_str()
                .and_then(|s| s.parse::<u64>().ok())
                .or_else(|| v.as_u64())
        })
        .unwrap_or(0)
}

fn parse_aria2_status(val: &Value) -> BtTaskSnapshot {
    let status_str = val.get("status").and_then(|s| s.as_str()).unwrap_or("");
    let info_hash = val
        .get("infoHash")
        .and_then(|s| s.as_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let dir = val
        .get("dir")
        .and_then(|s| s.as_str())
        .map(PathBuf::from)
        .unwrap_or_default();

    let total_bytes = parse_u64(val, "totalLength");
    let downloaded_bytes = parse_u64(val, "completedLength");
    let uploaded_bytes = parse_u64(val, "uploadLength");
    let download_speed = parse_u64(val, "downloadSpeed");
    let upload_speed = parse_u64(val, "uploadSpeed");
    let connections = parse_u64(val, "connections") as u32;
    let num_seeders = parse_u64(val, "numSeeders") as u32;

    let bt_name = val
        .get("bittorrent")
        .and_then(|b| b.get("info"))
        .and_then(|i| i.get("name"))
        .and_then(|n| n.as_str())
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.to_string());

    let mut files = Vec::new();
    if let Some(arr) = val.get("files").and_then(|f| f.as_array()) {
        for (i, f) in arr.iter().enumerate() {
            let idx = f
                .get("index")
                .and_then(|v| v.as_str())
                .and_then(|s| s.parse::<usize>().ok())
                .map(|one_based| one_based.saturating_sub(1))
                .unwrap_or(i);
            let raw_path = f.get("path").and_then(|s| s.as_str()).unwrap_or("");
            let display_name = Path::new(raw_path)
                .strip_prefix(&dir)
                .ok()
                .map(|p| p.to_string_lossy().to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| {
                    Path::new(raw_path)
                        .file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_else(|| format!("file_{}", idx + 1))
                });
            let length = parse_u64(f, "length");
            let completed = parse_u64(f, "completedLength");
            let included = f
                .get("selected")
                .and_then(|s| s.as_str())
                .map(|s| s == "true")
                .unwrap_or(true);

            // Filter out internal "[METADATA]..." virtual file while magnet is resolving
            if !display_name.starts_with("[METADATA]") {
                files.push(TorrentFileInfo {
                    index: idx,
                    name: display_name,
                    length,
                    downloaded: completed,
                    included,
                });
            }
        }
    }

    let is_metadata_only = total_bytes == 0
        && files.is_empty()
        && status_str == "active";

    let finished = status_str == "complete"
        || (total_bytes > 0 && downloaded_bytes >= total_bytes && !is_metadata_only);
    let paused = status_str == "paused";
    let error = if status_str == "error" {
        val.get("errorMessage")
            .and_then(|s| s.as_str())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .or_else(|| Some("aria2 下载遇到错误".to_string()))
    } else {
        None
    };

    BtTaskSnapshot {
        name: bt_name,
        info_hash,
        total_bytes,
        downloaded_bytes,
        uploaded_bytes,
        download_speed,
        upload_speed,
        peers_live: connections,
        peers_seen: connections.max(num_seeders),
        finished,
        paused,
        initializing: is_metadata_only || status_str == "waiting",
        error,
        files,
        output_folder: dir,
    }
}

fn pick_free_local_port() -> Result<u16> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    Ok(listener.local_addr()?.port())
}

/// Unified BT backend facade: runs aria2c (forced BT encryption + dual-stack DHT + auto trackers)
/// when available and enabled, with seamless fallback to pure-Rust librqbit.
pub enum BtBackend {
    Aria2 {
        aria2: Arc<Aria2BtEngine>,
        /// Lightweight librqbit parser fallback solely for instant offline `.torrent` preview
        preview_only: Arc<crate::bt_engine::BtEngine>,
    },
    Rqbit(Arc<crate::bt_engine::BtEngine>),
}

impl BtBackend {
    pub async fn new(
        data_dir: &Path,
        settings: &EngineSettings,
        bundled_aria2_hint: Option<&Path>,
    ) -> Result<Self> {
        if settings.use_aria2_bt {
            match Aria2BtEngine::try_start(data_dir, settings, bundled_aria2_hint).await {
                Ok(aria2) => {
                    // Create a minimal librqbit instance with DHT disabled solely for fast offline `.torrent` file listing
                    let mut preview_settings = settings.clone();
                    preview_settings.enable_dht = false;
                    preview_settings.enable_upnp = false;
                    preview_settings.auto_sync_trackers = false;
                    let preview_only =
                        crate::bt_engine::BtEngine::new_preview_only(data_dir, &preview_settings)
                            .await?;
                    return Ok(Self::Aria2 {
                        aria2: Arc::new(aria2),
                        preview_only: Arc::new(preview_only),
                    });
                }
                Err(e) => {
                    warn!("aria2c sidecar unavailable ({e}); falling back to built-in librqbit engine");
                }
            }
        }

        let rqbit = crate::bt_engine::BtEngine::new(data_dir, settings).await?;
        Ok(Self::Rqbit(Arc::new(rqbit)))
    }

    pub fn engine_name(&self) -> &'static str {
        match self {
            Self::Aria2 { .. } => "aria2",
            Self::Rqbit(_) => "librqbit",
        }
    }

    pub async fn apply_limits(&self, download_bps: u64, upload_bps: u64) {
        match self {
            Self::Aria2 { aria2, .. } => aria2.apply_limits(download_bps, upload_bps).await,
            Self::Rqbit(r) => r.apply_limits(download_bps, upload_bps),
        }
    }

    pub fn dht_status(&self) -> (bool, u32) {
        match self {
            Self::Aria2 { aria2, .. } => aria2.dht_status(),
            Self::Rqbit(r) => r.dht_status(),
        }
    }

    pub async fn preview_torrent_bytes(
        &self,
        bytes: Vec<u8>,
        fallback_name: &str,
    ) -> Result<crate::model::TorrentPreviewResponse> {
        match self {
            Self::Aria2 { preview_only, .. } => {
                preview_only.preview_torrent_bytes(bytes, fallback_name).await
            }
            Self::Rqbit(r) => r.preview_torrent_bytes(bytes, fallback_name).await,
        }
    }

    pub async fn add_magnet_or_url(
        &self,
        task_id: &str,
        source: &str,
        save_dir: &str,
        paused: bool,
    ) -> Result<BtTaskSnapshot> {
        match self {
            Self::Aria2 { aria2, .. } => {
                aria2.add_magnet_or_url(task_id, source, save_dir, paused).await
            }
            Self::Rqbit(r) => r.add_magnet_or_url(task_id, source, save_dir, paused).await,
        }
    }

    pub async fn add_torrent_bytes(
        &self,
        task_id: &str,
        bytes: Vec<u8>,
        save_dir: &str,
        paused: bool,
        only_files: Option<Vec<usize>>,
    ) -> Result<BtTaskSnapshot> {
        match self {
            Self::Aria2 { aria2, .. } => {
                aria2
                    .add_torrent_bytes(task_id, bytes, save_dir, paused, only_files)
                    .await
            }
            Self::Rqbit(r) => {
                r.add_torrent_bytes(task_id, bytes, save_dir, paused, only_files)
                    .await
            }
        }
    }

    pub async fn update_only_files(
        &self,
        task_id: &str,
        only_files: &[usize],
    ) -> Result<BtTaskSnapshot> {
        match self {
            Self::Aria2 { aria2, .. } => aria2.update_only_files(task_id, only_files).await,
            Self::Rqbit(r) => r.update_only_files(task_id, only_files).await,
        }
    }

    pub async fn try_rebind_by_info_hash(&self, task_id: &str, info_hash: &str) -> bool {
        match self {
            Self::Aria2 { aria2, .. } => aria2.try_rebind_by_info_hash(task_id, info_hash).await,
            Self::Rqbit(r) => r.try_rebind_by_info_hash(task_id, info_hash).await,
        }
    }

    pub async fn get_snapshot(&self, task_id: &str) -> Option<BtTaskSnapshot> {
        match self {
            Self::Aria2 { aria2, .. } => aria2.get_snapshot(task_id).await,
            Self::Rqbit(r) => r.get_snapshot(task_id).await,
        }
    }

    pub async fn pause(&self, task_id: &str) -> Result<()> {
        match self {
            Self::Aria2 { aria2, .. } => aria2.pause(task_id).await,
            Self::Rqbit(r) => r.pause(task_id).await,
        }
    }

    pub async fn resume(&self, task_id: &str) -> Result<bool> {
        match self {
            Self::Aria2 { aria2, .. } => aria2.resume(task_id).await,
            Self::Rqbit(r) => r.resume(task_id).await,
        }
    }

    pub async fn delete(&self, task_id: &str, delete_files: bool) -> Result<()> {
        match self {
            Self::Aria2 { aria2, .. } => aria2.delete(task_id, delete_files).await,
            Self::Rqbit(r) => r.delete(task_id, delete_files).await,
        }
    }

    pub async fn stop(&self) {
        match self {
            Self::Aria2 { aria2, preview_only } => {
                aria2.stop().await;
                preview_only.stop().await;
            }
            Self::Rqbit(r) => r.stop().await,
        }
    }
}
