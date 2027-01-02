use crate::bt_engine::{
    load_initial_trackers, refresh_public_trackers_to_cache, BtTaskSnapshot,
};
use crate::http_engine::build_http_client_with_proxy;
use crate::model::{EngineSettings, TorrentFileInfo};
use crate::torrent_meta::{
    extract_and_normalize_info_hash, format_aria2_tracker_csv, merge_and_dedup_trackers,
    MAX_MERGED_TRACKERS,
};
use crate::upnp::UpnpPortMapper;
use anyhow::{anyhow, Context, Result};
use base64::Engine as _;
use reqwest::Client;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::net::{TcpListener, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::process::{Child, Command};
use tokio::sync::{Mutex, RwLock};
use tracing::{info, warn};
use url::Url;
use uuid::Uuid;

/// Public HTTPS `.torrent` metadata caches (fallback helper when cloud `/torrent-meta` is disabled).
const ONLINE_TORRENT_CACHE_URLS: &[&str] = &[
    "https://itorrents.org/torrent/{HASH_UPPER}.torrent",
    "https://torrage.info/torrent.php?h={HASH_UPPER}",
    "https://btcache.me/torrent/{HASH_UPPER}",
];

/// Extracts the canonical 40-char lowercase hex BitTorrent v1 InfoHash from a `magnet:?` URI
/// (supporting both 40-char hex and 32-char Base32 `xt=urn:btih:` formats).
pub fn extract_magnet_info_hash(source: &str) -> Option<String> {
    extract_and_normalize_info_hash(source)
}

/// Extracts, filters (`udp://`, `http://`, `https://`), and deduplicates `tr=` trackers from a magnet URI.
pub fn extract_magnet_trackers(source: &str) -> Vec<String> {
    crate::torrent_meta::extract_magnet_trackers(source)
}

fn extract_info_hash_from_error_msg(err: &str) -> Option<String> {
    // Matches aria2 message: "InfoHash 9b01109ce5be72d0b53325e96ec3b415bc20f655 is already registered."
    for token in err.split_whitespace() {
        let clean = token.trim_matches(|c: char| !c.is_ascii_alphanumeric());
        if clean.len() == 40 && clean.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Some(clean.to_ascii_lowercase());
        }
    }
    None
}

pub struct Aria2BtEngine {
    rpc_url: String,
    rpc_secret: String,
    http: Client,
    child: Mutex<Option<Child>>,
    /// Maps PikRush task_id -> aria2 GID
    handles: RwLock<HashMap<String, String>>,
    /// Latest curated + auto-synced public trackers merged into every newly added magnet/torrent
    trackers: Arc<RwLock<Vec<String>>>,
    dht_enabled: bool,
    bt_listen_port: u16,
    upnp: UpnpPortMapper,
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

        let bt_port = pick_fixed_bt_port();
        let dht_file = data_dir.join("dht.dat");
        let dht6_file = data_dir.join("dht6.dat");
        let legacy_dht_file = data_dir.join("aria2_dht.dat");
        let legacy_dht6_file = data_dir.join("aria2_dht6.dat");
        if !dht_file.exists() && legacy_dht_file.exists() {
            let _ = tokio::fs::copy(&legacy_dht_file, &dht_file).await;
        }
        if !dht6_file.exists() && legacy_dht6_file.exists() {
            let _ = tokio::fs::copy(&legacy_dht6_file, &dht6_file).await;
        }

        let session_file = data_dir.join("aria2.session");
        let cache_file = data_dir.join("auto_trackers.txt");

        let trackers = if settings.auto_sync_trackers {
            load_initial_trackers(&cache_file).await
        } else {
            merge_and_dedup_trackers(&[], &[], true, MAX_MERGED_TRACKERS)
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
            .arg("--bt-max-peers=512")
            .arg("--bt-request-peer-speed-limit=100M")
            .arg("--bt-detach-seed-only=true")
            .arg("--max-concurrent-downloads=16")
            .arg("--max-connection-per-server=16")
            .arg("--split=16")
            .arg("--min-split-size=1M")
            .arg("--bt-max-open-files=256")
            .arg("--bt-tracker-connect-timeout=10")
            .arg("--bt-tracker-timeout=10")
            .arg(format!("--listen-port={bt_port}"))
            .arg(format!("--dht-listen-port={bt_port}"))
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

        // CRITICAL: Prefer MSE/PE encryption without hard-blocking non-RC4 peers!
        // Setting `--bt-force-encryption=true --bt-min-crypto-level=arc4` drops 50-80% of swarm peers
        // (especially during magnet BEP-9 `ut_metadata` fetching, causing permanent `0 节点` stalls).
        // With `plain` min-level + `require-crypto=false`, aria2 negotiates MSE/PE encryption with
        // every supporting peer (defeating plaintext DPI) while still accepting legacy seeders.
        cmd.arg("--bt-force-encryption=false")
            .arg("--bt-require-crypto=false")
            .arg("--bt-min-crypto-level=plain");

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
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let child = cmd
            .spawn()
            .with_context(|| format!("failed to spawn aria2c from {}", bin_path.display()))?;

        let http = Client::builder()
            .timeout(Duration::from_secs(10))
            .no_proxy()
            .build()?;

        let upnp = if settings.enable_upnp {
            UpnpPortMapper::spawn(bt_port)
        } else {
            UpnpPortMapper::disabled(bt_port)
        };

        let tracker_count = Arc::new(AtomicU32::new(initial_tracker_count));
        let trackers_store = Arc::new(RwLock::new(trackers));
        let engine = Self {
            rpc_url,
            rpc_secret,
            http,
            child: Mutex::new(Some(child)),
            handles: RwLock::new(HashMap::new()),
            trackers: trackers_store.clone(),
            dht_enabled: settings.enable_dht,
            bt_listen_port: bt_port,
            upnp,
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
            rpc_port = port,
            bt_port = bt_port,
            dht = settings.enable_dht,
            upnp = settings.enable_upnp,
            trackers = initial_tracker_count,
            "aria2c BitTorrent sidecar started"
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
                    *trackers_store.write().await = fresh;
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

    async fn list_all_aria2_items(&self) -> Vec<Value> {
        let mut all = Vec::new();
        if let Ok(Value::Array(a)) = self.rpc_call("aria2.tellActive", vec![]).await {
            all.extend(a);
        }
        if let Ok(Value::Array(w)) = self
            .rpc_call("aria2.tellWaiting", vec![json!(0), json!(500)])
            .await
        {
            all.extend(w);
        }
        if let Ok(Value::Array(s)) = self
            .rpc_call("aria2.tellStopped", vec![json!(0), json!(500)])
            .await
        {
            all.extend(s);
        }
        all
    }

    fn item_matches_info_hash(item: &Value, target_hash_lower: &str) -> bool {
        let ih = item.get("infoHash").and_then(|v| v.as_str()).unwrap_or("");
        if !ih.is_empty() && ih.eq_ignore_ascii_case(target_hash_lower) {
            return true;
        }
        if let Some(files) = item.get("files").and_then(|f| f.as_array()) {
            for f in files {
                if let Some(uris) = f.get("uris").and_then(|u| u.as_array()) {
                    for u in uris {
                        if let Some(uri_str) = u.get("uri").and_then(|s| s.as_str()) {
                            if let Some(extracted) = extract_magnet_info_hash(uri_str) {
                                if extracted.eq_ignore_ascii_case(target_hash_lower) {
                                    return true;
                                }
                            }
                        }
                    }
                }
            }
        }
        false
    }

    async fn force_remove_gid(&self, gid: &str) {
        let _ = self.rpc_call("aria2.forceRemove", vec![json!(gid)]).await;
        let _ = self
            .rpc_call("aria2.removeDownloadResult", vec![json!(gid)])
            .await;
    }

    /// Removes ALL aria2 GIDs (active, waiting, paused, stopped, AND `followedBy` children)
    /// that own `info_hash`, preventing aria2's infamous `"InfoHash ... is already registered."` error!
    async fn purge_info_hash_gids(&self, info_hash: &str, keep_gid: Option<&str>) -> usize {
        let target = info_hash.trim().to_ascii_lowercase();
        if target.is_empty() {
            return 0;
        }
        let all = self.list_all_aria2_items().await;
        let mut to_remove: Vec<String> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();

        for item in &all {
            if !Self::item_matches_info_hash(item, &target) {
                continue;
            }
            if let Some(gid) = item.get("gid").and_then(|v| v.as_str()) {
                if keep_gid != Some(gid) && seen.insert(gid.to_string()) {
                    to_remove.push(gid.to_string());
                }
            }
            if let Some(arr) = item.get("followedBy").and_then(|v| v.as_array()) {
                for child in arr {
                    if let Some(cgid) = child.as_str() {
                        if keep_gid != Some(cgid) && seen.insert(cgid.to_string()) {
                            to_remove.push(cgid.to_string());
                        }
                    }
                }
            }
        }

        for gid in &to_remove {
            self.force_remove_gid(gid).await;
        }
        if !to_remove.is_empty() {
            let _ = self.rpc_call("aria2.saveSession", vec![]).await;
            // Give aria2's BtRegistry a brief tick to finalize removal before a fresh addUri/addTorrent
            tokio::time::sleep(Duration::from_millis(60)).await;
        }
        to_remove.len()
    }

    /// Prunes orphaned GIDs reloaded from `aria2.session` that no longer exist in PikRush's task database.
    pub async fn prune_orphan_gids(&self, known_info_hashes: &HashSet<String>) {
        let mapped_gids: HashSet<String> = self.handles.read().await.values().cloned().collect();
        let all = self.list_all_aria2_items().await;
        let mut pruned = 0usize;

        for item in &all {
            let Some(gid) = item.get("gid").and_then(|v| v.as_str()) else {
                continue;
            };
            if mapped_gids.contains(gid) {
                continue;
            }
            let status_str = item.get("status").and_then(|s| s.as_str()).unwrap_or("");
            let ih = item
                .get("infoHash")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            let is_known_live = !ih.is_empty()
                && known_info_hashes.contains(&ih)
                && matches!(status_str, "active" | "waiting" | "paused");
            if !is_known_live {
                self.force_remove_gid(gid).await;
                pruned += 1;
            }
        }

        if pruned > 0 {
            let _ = self.rpc_call("aria2.saveSession", vec![]).await;
            info!(pruned, "pruned orphaned GIDs from aria2.session on startup");
        }
    }

    async fn build_merged_tracker_csv(&self, extra_trackers: &[String]) -> Option<String> {
        let global = self.trackers.read().await;
        format_aria2_tracker_csv(extra_trackers, &global, true)
    }

    pub async fn current_merged_trackers(&self, extra_trackers: &[String]) -> Vec<String> {
        let global = self.trackers.read().await;
        merge_and_dedup_trackers(extra_trackers, &global, true, MAX_MERGED_TRACKERS)
    }

    pub fn upnp_status(&self) -> (bool, String, u16) {
        let snap = self.upnp.snapshot();
        (snap.mapped, snap.status, self.bt_listen_port)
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

        // Clean any old handle owned by this task_id first
        if let Some(old_gid) = self.handles.write().await.remove(task_id) {
            self.force_remove_gid(&old_gid).await;
        }

        let magnet_hash = extract_magnet_info_hash(source);
        if let Some(ref ih) = magnet_hash {
            self.purge_info_hash_gids(ih, None).await;
        }

        let extra_trackers = extract_magnet_trackers(source);
        let merged_trackers = self.build_merged_tracker_csv(&extra_trackers).await;

        let mut opts = serde_json::Map::new();
        opts.insert("dir".to_string(), json!(save_dir));
        if paused {
            opts.insert("pause".to_string(), json!("true"));
        }
        if let Some(ref tr_csv) = merged_trackers {
            opts.insert("bt-tracker".to_string(), json!(tr_csv));
        }

        let res = self
            .rpc_call("aria2.addUri", vec![json!([source]), Value::Object(opts.clone())])
            .await?;
        let mut gid = res
            .as_str()
            .ok_or_else(|| anyhow!("aria2.addUri did not return a gid"))?
            .to_string();

        self.handles
            .write()
            .await
            .insert(task_id.to_string(), gid.clone());

        // Brief settle check: catch immediate async "InfoHash ... is already registered." collisions
        // and self-heal transparently on the spot!
        tokio::time::sleep(Duration::from_millis(90)).await;
        let snap = self.fetch_snapshot_for_gid(task_id, &gid).await?;
        if let Some(ref err) = snap.error {
            if err.to_ascii_lowercase().contains("already registered") {
                warn!(task_id, err = %err, "Detected aria2 InfoHash registration race; purging & retrying cleanly");
                if let Some(ih) = magnet_hash.or_else(|| extract_info_hash_from_error_msg(err)) {
                    self.purge_info_hash_gids(&ih, None).await;
                } else {
                    self.force_remove_gid(&gid).await;
                }
                let retry_res = self
                    .rpc_call("aria2.addUri", vec![json!([source]), Value::Object(opts)])
                    .await?;
                gid = retry_res
                    .as_str()
                    .ok_or_else(|| anyhow!("aria2.addUri retry did not return a gid"))?
                    .to_string();
                self.handles
                    .write()
                    .await
                    .insert(task_id.to_string(), gid.clone());
                let _ = self.rpc_call("aria2.saveSession", vec![]).await;
                return self.fetch_snapshot_for_gid(task_id, &gid).await;
            }
        }

        let _ = self.rpc_call("aria2.saveSession", vec![]).await;
        Ok(snap)
    }

    pub async fn add_torrent_bytes(
        &self,
        task_id: &str,
        bytes: Vec<u8>,
        save_dir: &str,
        paused: bool,
        only_files: Option<Vec<usize>>,
        known_info_hash: Option<&str>,
        extra_trackers: &[String],
    ) -> Result<BtTaskSnapshot> {
        tokio::fs::create_dir_all(save_dir).await.ok();

        if let Some(old_gid) = self.handles.write().await.remove(task_id) {
            self.force_remove_gid(&old_gid).await;
        }
        if let Some(ih) = known_info_hash {
            self.purge_info_hash_gids(ih, None).await;
        }

        let b64 = base64::engine::general_purpose::STANDARD.encode(bytes);
        let merged_trackers = self.build_merged_tracker_csv(extra_trackers).await;

        let mut opts = serde_json::Map::new();
        opts.insert("dir".to_string(), json!(save_dir));
        if paused {
            opts.insert("pause".to_string(), json!("true"));
        }
        if let Some(ref tr_csv) = merged_trackers {
            opts.insert("bt-tracker".to_string(), json!(tr_csv));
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
                vec![json!(b64), json!([]), Value::Object(opts.clone())],
            )
            .await?;
        let mut gid = res
            .as_str()
            .ok_or_else(|| anyhow!("aria2.addTorrent did not return a gid"))?
            .to_string();

        self.handles
            .write()
            .await
            .insert(task_id.to_string(), gid.clone());

        tokio::time::sleep(Duration::from_millis(90)).await;
        let snap = self.fetch_snapshot_for_gid(task_id, &gid).await?;
        if let Some(ref err) = snap.error {
            if err.to_ascii_lowercase().contains("already registered") {
                warn!(task_id, err = %err, "Detected aria2 torrent InfoHash collision; purging & retrying cleanly");
                if let Some(ih) = known_info_hash
                    .map(|s| s.to_string())
                    .or_else(|| extract_info_hash_from_error_msg(err))
                {
                    self.purge_info_hash_gids(&ih, None).await;
                } else {
                    self.force_remove_gid(&gid).await;
                }
                let retry_res = self
                    .rpc_call(
                        "aria2.addTorrent",
                        vec![json!(b64), json!([]), Value::Object(opts)],
                    )
                    .await?;
                gid = retry_res
                    .as_str()
                    .ok_or_else(|| anyhow!("aria2.addTorrent retry did not return a gid"))?
                    .to_string();
                self.handles
                    .write()
                    .await
                    .insert(task_id.to_string(), gid.clone());
                let _ = self.rpc_call("aria2.saveSession", vec![]).await;
                return self.fetch_snapshot_for_gid(task_id, &gid).await;
            }
        }

        let _ = self.rpc_call("aria2.saveSession", vec![]).await;
        Ok(snap)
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
        let target = info_hash.trim().to_ascii_lowercase();
        if target.is_empty() {
            return false;
        }
        let all = self.list_all_aria2_items().await;

        // Only bind to healthy live/paused/waiting GIDs — NEVER bind to an errored/removed stopped GID!
        for item in &all {
            if !Self::item_matches_info_hash(item, &target) {
                continue;
            }
            let status_str = item.get("status").and_then(|s| s.as_str()).unwrap_or("");
            if !matches!(status_str, "active" | "waiting" | "paused") {
                continue;
            }
            let effective_gid = item
                .get("followedBy")
                .and_then(|v| v.as_array())
                .and_then(|arr| arr.first())
                .and_then(|v| v.as_str())
                .or_else(|| item.get("gid").and_then(|v| v.as_str()));

            if let Some(gid) = effective_gid {
                self.handles
                    .write()
                    .await
                    .insert(task_id.to_string(), gid.to_string());
                return true;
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
        let mut active_gid = gid.to_string();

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
            active_gid = next_gid;
            status = self
                .rpc_call("aria2.tellStatus", vec![json!(&active_gid)])
                .await?;
        }

        let snap = parse_aria2_status(&status);

        // Self-heal asynchronous "InfoHash ... is already registered." if another live GID holds it!
        if let Some(ref err) = snap.error {
            if err.to_ascii_lowercase().contains("already registered") {
                if let Some(ih) = (!snap.info_hash.is_empty())
                    .then(|| snap.info_hash.clone())
                    .or_else(|| extract_info_hash_from_error_msg(err))
                {
                    if self.try_rebind_by_info_hash(task_id, &ih).await {
                        let rebound_gid = self.handles.read().await.get(task_id).cloned();
                        if let Some(new_gid) = rebound_gid {
                            if new_gid != active_gid {
                                self.force_remove_gid(&active_gid).await;
                                let _ = self.rpc_call("aria2.unpause", vec![json!(&new_gid)]).await;
                                if let Ok(rebound_status) =
                                    self.rpc_call("aria2.tellStatus", vec![json!(&new_gid)]).await
                                {
                                    let healed = parse_aria2_status(&rebound_status);
                                    if healed.peers_live > 0 {
                                        self.live_peer_sum
                                            .store(healed.peers_live, Ordering::Relaxed);
                                    }
                                    return Ok(healed);
                                }
                            }
                        }
                    }
                }
            }
        }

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
        let _ = self.rpc_call("aria2.saveSession", vec![]).await;
        Ok(())
    }

    pub async fn resume(&self, task_id: &str) -> Result<bool> {
        let gid = match self.handles.read().await.get(task_id).cloned() {
            Some(g) => g,
            None => return Ok(false),
        };

        // Check live state first! Calling `aria2.unpause` on an ALREADY active GID returns an error,
        // which previously tricked `spawn_torrent_task` into calling `addUri` a second time and triggering
        // `InfoHash ... is already registered.`!
        let Ok(mut status) = self.rpc_call("aria2.tellStatus", vec![json!(&gid)]).await else {
            self.handles.write().await.remove(task_id);
            return Ok(false);
        };

        let mut target_gid = gid;
        if let Some(next_gid) = status
            .get("followedBy")
            .and_then(|v| v.as_array())
            .and_then(|arr| arr.first())
            .and_then(|v| v.as_str())
        {
            target_gid = next_gid.to_string();
            self.handles
                .write()
                .await
                .insert(task_id.to_string(), target_gid.clone());
            if let Ok(s) = self.rpc_call("aria2.tellStatus", vec![json!(&target_gid)]).await {
                status = s;
            }
        }

        let status_str = status.get("status").and_then(|s| s.as_str()).unwrap_or("");
        match status_str {
            "active" | "waiting" => Ok(true),
            "paused" => Ok(self
                .rpc_call("aria2.unpause", vec![json!(&target_gid)])
                .await
                .is_ok()),
            _ => {
                // Dead/errored/removed GID: purge it cleanly so `spawn_torrent_task` can re-add fresh!
                self.handles.write().await.remove(task_id);
                self.force_remove_gid(&target_gid).await;
                Ok(false)
            }
        }
    }

    pub async fn delete(
        &self,
        task_id: &str,
        info_hash: Option<&str>,
        delete_files: bool,
    ) -> Result<()> {
        let gid = self.handles.write().await.remove(task_id);
        let mut removed_paths: Vec<String> = Vec::new();

        if let Some(g) = gid {
            if let Ok(val) = self.rpc_call("aria2.tellStatus", vec![json!(&g)]).await {
                if let Some(arr) = val.get("followedBy").and_then(|v| v.as_array()) {
                    for child in arr {
                        if let Some(cgid) = child.as_str() {
                            self.force_remove_gid(cgid).await;
                        }
                    }
                }
                if delete_files {
                    if let Some(files) = val.get("files").and_then(|f| f.as_array()) {
                        for f in files {
                            if let Some(p) = f.get("path").and_then(|s| s.as_str()) {
                                if !p.is_empty() {
                                    removed_paths.push(p.to_string());
                                }
                            }
                        }
                    }
                }
            }
            self.force_remove_gid(&g).await;
        }

        if let Some(ih) = info_hash.filter(|s| !s.trim().is_empty()) {
            self.purge_info_hash_gids(ih, None).await;
        }

        if delete_files {
            for p in removed_paths {
                let _ = tokio::fs::remove_file(&p).await;
                let _ = tokio::fs::remove_file(format!("{p}.aria2")).await;
            }
        }

        let _ = self.rpc_call("aria2.saveSession", vec![]).await;
        Ok(())
    }

    pub async fn stop(&self) {
        if self.shutdown_flag.swap(true, Ordering::SeqCst) {
            return;
        }
        self.upnp.stop().await;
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

    let is_metadata_only = total_bytes == 0 && files.is_empty() && status_str == "active";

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

/// Picks a deterministic fixed BT listening port (preferring 51413, probing 51413..=51513)
/// that is simultaneously free on TCP and UDP so aria2c and UPnP map the exact same port.
fn pick_fixed_bt_port() -> u16 {
    for port in 51413u16..=51513u16 {
        if let Ok(tcp) = TcpListener::bind(("0.0.0.0", port)) {
            if let Ok(udp) = UdpSocket::bind(("0.0.0.0", port)) {
                drop(udp);
                drop(tcp);
                return port;
            }
        }
    }
    51413
}

/// Races public HTTPS `.torrent` metadata caches in parallel (2.5s budget, automatically inheriting
/// Windows system proxy!) and cryptographically verifies the bencoded `info_hash` in-memory
/// so magnet links resolve instantaneously without waiting on UDP DHT!
async fn fetch_verified_torrent_from_caches(
    info_hash_lower: &str,
    save_dir: &str,
    custom_proxy: Option<&str>,
) -> Option<Vec<u8>> {
    // 1. Check if aria2 already saved `<save_dir>/<hash>.torrent` locally from a previous run!
    for cand in [
        Path::new(save_dir).join(format!("{info_hash_lower}.torrent")),
        Path::new(save_dir).join(format!("{}.torrent", info_hash_lower.to_ascii_uppercase())),
    ] {
        if let Ok(bytes) = tokio::fs::read(&cand).await {
            if bytes.len() >= 64 && bytes.len() <= 16 * 1024 * 1024 && bytes[0] == b'd' {
                if let Ok(meta) = crate::bt_engine::parse_torrent_preview_bytes(&bytes, "cached.torrent") {
                    if meta.info_hash.eq_ignore_ascii_case(info_hash_lower) {
                        info!(info_hash = %info_hash_lower, path = %cand.display(), "Loaded verified local saved .torrent metadata (0ms)");
                        return Some(bytes);
                    }
                }
            }
        }
    }

    // 2. Race public HTTPS .torrent caches in parallel with a tight 2.5s timeout
    let client = build_http_client_with_proxy(crate::model::DEFAULT_BROWSER_USER_AGENT, custom_proxy).ok()?;
    let hash_upper = info_hash_lower.to_ascii_uppercase();

    let mut handles = Vec::with_capacity(ONLINE_TORRENT_CACHE_URLS.len());
    for &tmpl in ONLINE_TORRENT_CACHE_URLS {
        let url = tmpl.replace("{HASH_UPPER}", &hash_upper);
        let c = client.clone();
        handles.push(tokio::spawn(async move {
            let resp = tokio::time::timeout(Duration::from_millis(2400), c.get(&url).send())
                .await
                .ok()?
                .ok()?;
            if !resp.status().is_success() {
                return None;
            }
            let bytes = tokio::time::timeout(Duration::from_millis(1800), resp.bytes())
                .await
                .ok()?
                .ok()?;
            let vec = bytes.to_vec();
            // Genuine bencoded torrent dictionaries always start with `d`
            if vec.len() < 64 || vec.len() > 16 * 1024 * 1024 || vec[0] != b'd' {
                return None;
            }
            Some((url, vec))
        }));
    }

    for h in handles {
        if let Ok(Some((url, bytes))) = h.await {
            if let Ok(meta) = crate::bt_engine::parse_torrent_preview_bytes(&bytes, "cache.torrent") {
                if meta.info_hash.eq_ignore_ascii_case(info_hash_lower) {
                    info!(
                        info_hash = %info_hash_lower,
                        source = %url,
                        files = meta.files.len(),
                        "Instant magnet metadata resolved via verified HTTPS .torrent cache!"
                    );
                    return Some(bytes);
                }
            }
        }
    }
    None
}

/// Fetches a direct `http(s)://.../*.torrent` URL via reqwest (inheriting system/custom proxy and
/// modern browser User-Agent) and verifies its bencoded metainfo so aria2 starts immediately via
/// `aria2.addTorrent` without leaving a stray `.torrent` file on disk or hitting proxy mismatches.
async fn fetch_direct_torrent_url(
    url: &str,
    custom_proxy: Option<&str>,
) -> Option<(Vec<u8>, String)> {
    let trimmed = url.trim();
    let lower = trimmed.to_ascii_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        return None;
    }
    let path_is_torrent = Url::parse(trimmed)
        .ok()
        .map(|u| u.path().to_ascii_lowercase().ends_with(".torrent"))
        .unwrap_or(false);
    if !path_is_torrent {
        return None;
    }

    let client = build_http_client_with_proxy(crate::model::DEFAULT_BROWSER_USER_AGENT, custom_proxy).ok()?;
    let resp = tokio::time::timeout(Duration::from_secs(8), client.get(trimmed).send())
        .await
        .ok()?
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let bytes = tokio::time::timeout(Duration::from_secs(8), resp.bytes())
        .await
        .ok()?
        .ok()?
        .to_vec();
    if bytes.len() < 40 || bytes.len() > 16 * 1024 * 1024 || bytes[0] != b'd' {
        return None;
    }
    let meta = librqbit::torrent_from_bytes(&bytes).ok()?;
    let info_hash = meta.info_hash.as_string().to_ascii_lowercase();
    if info_hash.len() != 40 {
        return None;
    }
    info!(
        url = %trimmed,
        info_hash = %info_hash,
        size = bytes.len(),
        "Pre-fetched direct HTTP(S) .torrent metainfo for instant aria2 startup"
    );
    Some((bytes, info_hash))
}

enum BtBackendInner {
    Aria2 {
        aria2: Arc<Aria2BtEngine>,
        custom_proxy: Option<String>,
    },
    Rqbit(Arc<crate::bt_engine::BtEngine>),
}

/// Unified lazy on-demand BT backend facade:
/// - Zero child processes and zero `librqbit::Session` RAM at app startup when no BT tasks are active.
/// - Boots `aria2c` (MSE/PE encryption + dual-stack DHT + auto trackers + HTTPS `.torrent` cache)
///   automatically on first BT/magnet demand, with seamless fallback to pure-Rust `librqbit`.
pub struct BtBackend {
    data_dir: PathBuf,
    bundled_aria2_hint: Option<PathBuf>,
    settings: RwLock<EngineSettings>,
    expected_aria2: AtomicBool,
    dht_enabled: AtomicBool,
    upnp_enabled: AtomicBool,
    inner: std::sync::RwLock<Option<Arc<BtBackendInner>>>,
    init_lock: Mutex<()>,
}

impl BtBackend {
    /// Creates a zero-overhead standby BT backend that defers process/session startup until needed.
    pub fn new_lazy(
        data_dir: &Path,
        settings: &EngineSettings,
        bundled_aria2_hint: Option<&Path>,
    ) -> Self {
        let expected_aria2 =
            settings.use_aria2_bt && find_aria2c_binary(bundled_aria2_hint).is_some();
        Self {
            data_dir: data_dir.to_path_buf(),
            bundled_aria2_hint: bundled_aria2_hint.map(|p| p.to_path_buf()),
            settings: RwLock::new(settings.clone()),
            expected_aria2: AtomicBool::new(expected_aria2),
            dht_enabled: AtomicBool::new(settings.enable_dht),
            upnp_enabled: AtomicBool::new(settings.enable_upnp),
            inner: std::sync::RwLock::new(None),
            init_lock: Mutex::new(()),
        }
    }

    pub async fn new(
        data_dir: &Path,
        settings: &EngineSettings,
        bundled_aria2_hint: Option<&Path>,
    ) -> Result<Self> {
        let backend = Self::new_lazy(data_dir, settings, bundled_aria2_hint);
        backend.ensure_started().await?;
        Ok(backend)
    }

    fn current_inner(&self) -> Option<Arc<BtBackendInner>> {
        self.inner
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn is_started(&self) -> bool {
        self.current_inner().is_some()
    }

    pub async fn update_cached_settings(&self, next: &EngineSettings) {
        self.dht_enabled.store(next.enable_dht, Ordering::Relaxed);
        self.upnp_enabled.store(next.enable_upnp, Ordering::Relaxed);
        if !self.is_started() {
            let expected_aria2 =
                next.use_aria2_bt && find_aria2c_binary(self.bundled_aria2_hint.as_deref()).is_some();
            self.expected_aria2.store(expected_aria2, Ordering::Relaxed);
        }
        *self.settings.write().await = next.clone();
    }

    async fn ensure_started(&self) -> Result<Arc<BtBackendInner>> {
        if let Some(existing) = self.current_inner() {
            return Ok(existing);
        }
        let _guard = self.init_lock.lock().await;
        if let Some(existing) = self.current_inner() {
            return Ok(existing);
        }

        let settings = self.settings.read().await.clone();
        let created = if settings.use_aria2_bt {
            match Aria2BtEngine::try_start(
                &self.data_dir,
                &settings,
                self.bundled_aria2_hint.as_deref(),
            )
            .await
            {
                Ok(aria2) => {
                    let custom_proxy = (!settings.bt_proxy_url.trim().is_empty())
                        .then(|| settings.bt_proxy_url.trim().to_string());
                    self.expected_aria2.store(true, Ordering::Relaxed);
                    Some(Arc::new(BtBackendInner::Aria2 {
                        aria2: Arc::new(aria2),
                        custom_proxy,
                    }))
                }
                Err(e) => {
                    warn!("aria2c sidecar unavailable ({e}); falling back to built-in librqbit engine");
                    None
                }
            }
        } else {
            None
        };

        let inner = match created {
            Some(v) => v,
            None => {
                self.expected_aria2.store(false, Ordering::Relaxed);
                let rqbit = crate::bt_engine::BtEngine::new(&self.data_dir, &settings).await?;
                Arc::new(BtBackendInner::Rqbit(Arc::new(rqbit)))
            }
        };

        *self.inner.write().unwrap_or_else(|e| e.into_inner()) = Some(inner.clone());
        Ok(inner)
    }

    pub async fn ensure_ready(&self) -> Result<()> {
        let _ = self.ensure_started().await?;
        Ok(())
    }

    /// Gracefully stops an idle BT backend (reclaiming aria2c/librqbit RAM while preserving aria2.session).
    /// Returns `true` if a running backend was hibernated.
    pub async fn suspend_if_idle(&self) -> bool {
        let _guard = self.init_lock.lock().await;
        let taken = self.inner.write().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(inner) = taken {
            match inner.as_ref() {
                BtBackendInner::Aria2 { aria2, .. } => {
                    info!("BT backend idle timeout reached; gracefully hibernating aria2c sidecar to reclaim RAM");
                    aria2.stop().await;
                }
                BtBackendInner::Rqbit(r) => {
                    info!("BT backend idle timeout reached; hibernating librqbit session to reclaim RAM");
                    r.stop().await;
                }
            }
            true
        } else {
            false
        }
    }

    pub fn engine_name(&self) -> &'static str {
        if let Some(inner) = self.current_inner() {
            match inner.as_ref() {
                BtBackendInner::Aria2 { .. } => "aria2",
                BtBackendInner::Rqbit(_) => "librqbit",
            }
        } else if self.expected_aria2.load(Ordering::Relaxed) {
            "aria2"
        } else {
            "librqbit"
        }
    }

    pub async fn apply_limits(&self, download_bps: u64, upload_bps: u64) {
        if let Some(inner) = self.current_inner() {
            match inner.as_ref() {
                BtBackendInner::Aria2 { aria2, .. } => {
                    aria2.apply_limits(download_bps, upload_bps).await
                }
                BtBackendInner::Rqbit(r) => r.apply_limits(download_bps, upload_bps),
            }
        }
    }

    pub fn dht_status(&self) -> (bool, u32) {
        if let Some(inner) = self.current_inner() {
            match inner.as_ref() {
                BtBackendInner::Aria2 { aria2, .. } => aria2.dht_status(),
                BtBackendInner::Rqbit(r) => r.dht_status(),
            }
        } else {
            (self.dht_enabled.load(Ordering::Relaxed), 0)
        }
    }

    pub fn upnp_status(&self) -> (bool, String, u16) {
        if let Some(inner) = self.current_inner() {
            match inner.as_ref() {
                BtBackendInner::Aria2 { aria2, .. } => aria2.upnp_status(),
                BtBackendInner::Rqbit(_) => {
                    if self.upnp_enabled.load(Ordering::Relaxed) {
                        (false, "由内置 librqbit 自动托管".to_string(), 0)
                    } else {
                        (false, "已关闭".to_string(), 0)
                    }
                }
            }
        } else if self.upnp_enabled.load(Ordering::Relaxed) {
            (false, "待机（启动 BT 任务时自动映射）".to_string(), 0)
        } else {
            (false, "已关闭".to_string(), 0)
        }
    }

    pub async fn current_merged_trackers(&self, extra_trackers: &[String]) -> Vec<String> {
        if let Some(inner) = self.current_inner() {
            if let BtBackendInner::Aria2 { aria2, .. } = inner.as_ref() {
                return aria2.current_merged_trackers(extra_trackers).await;
            }
        }
        let cache_file = self.data_dir.join("auto_trackers.txt");
        let cached = load_initial_trackers(&cache_file).await;
        merge_and_dedup_trackers(extra_trackers, &cached, true, MAX_MERGED_TRACKERS)
    }

    pub async fn preview_torrent_bytes(
        &self,
        bytes: Vec<u8>,
        fallback_name: &str,
    ) -> Result<crate::model::TorrentPreviewResponse> {
        crate::bt_engine::parse_torrent_preview_bytes(&bytes, fallback_name)
    }

    /// Submits a magnet or HTTP `.torrent` URL directly to the local BT engine
    /// (with merged/deduped <= 32 public trackers) without invoking external public metadata caches.
    pub async fn add_magnet_direct(
        &self,
        task_id: &str,
        source: &str,
        save_dir: &str,
        paused: bool,
    ) -> Result<BtTaskSnapshot> {
        let inner = self.ensure_started().await?;
        match inner.as_ref() {
            BtBackendInner::Aria2 {
                aria2,
                custom_proxy,
            } => {
                if let Some((torrent_bytes, ih)) =
                    fetch_direct_torrent_url(source, custom_proxy.as_deref()).await
                {
                    match aria2
                        .add_torrent_bytes(
                            task_id,
                            torrent_bytes,
                            save_dir,
                            paused,
                            None,
                            Some(&ih),
                            &[],
                        )
                        .await
                    {
                        Ok(snap) => return Ok(snap),
                        Err(e) => {
                            warn!(task_id, err = %e, "addTorrent from direct .torrent URL failed; falling back to addUri");
                        }
                    }
                }
                aria2.add_magnet_or_url(task_id, source, save_dir, paused).await
            }
            BtBackendInner::Rqbit(r) => r.add_magnet_or_url(task_id, source, save_dir, paused).await,
        }
    }

    pub async fn add_magnet_or_url(
        &self,
        task_id: &str,
        source: &str,
        save_dir: &str,
        paused: bool,
    ) -> Result<BtTaskSnapshot> {
        let inner = self.ensure_started().await?;
        match inner.as_ref() {
            BtBackendInner::Aria2 {
                aria2,
                custom_proxy,
            } => {
                // Fast-path 1: direct HTTP(S) `.torrent` URLs (e.g. FOSS Torrents, Archive.org, RSS feeds)
                // fetched via reqwest (inheriting system/custom proxy) and handed straight to `aria2.addTorrent`!
                if let Some((torrent_bytes, ih)) =
                    fetch_direct_torrent_url(source, custom_proxy.as_deref()).await
                {
                    match aria2
                        .add_torrent_bytes(
                            task_id,
                            torrent_bytes,
                            save_dir,
                            paused,
                            None,
                            Some(&ih),
                            &[],
                        )
                        .await
                    {
                        Ok(snap) => return Ok(snap),
                        Err(e) => {
                            warn!(task_id, err = %e, "addTorrent from direct .torrent URL failed; falling back to addUri");
                        }
                    }
                }

                // Fast-path 2: race verified local/online `.torrent` metadata caches (<2.5s over system proxy)
                // so magnets resolve instantly with full file list instead of waiting on UDP DHT!
                if let Some(ih) = extract_magnet_info_hash(source) {
                    if let Some(torrent_bytes) = fetch_verified_torrent_from_caches(
                        &ih,
                        save_dir,
                        custom_proxy.as_deref(),
                    )
                    .await
                    {
                        let extra_tr = extract_magnet_trackers(source);
                        match aria2
                            .add_torrent_bytes(
                                task_id,
                                torrent_bytes,
                                save_dir,
                                paused,
                                None,
                                Some(&ih),
                                &extra_tr,
                            )
                            .await
                        {
                            Ok(snap) => return Ok(snap),
                            Err(e) => {
                                warn!(task_id, err = %e, "addTorrent from verified cache failed; falling back to addUri");
                            }
                        }
                    }
                }
                aria2.add_magnet_or_url(task_id, source, save_dir, paused).await
            }
            BtBackendInner::Rqbit(r) => r.add_magnet_or_url(task_id, source, save_dir, paused).await,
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
        self.add_torrent_bytes_with_trackers(task_id, bytes, save_dir, paused, only_files, None, &[])
            .await
    }

    pub async fn add_torrent_bytes_with_trackers(
        &self,
        task_id: &str,
        bytes: Vec<u8>,
        save_dir: &str,
        paused: bool,
        only_files: Option<Vec<usize>>,
        known_info_hash: Option<&str>,
        extra_trackers: &[String],
    ) -> Result<BtTaskSnapshot> {
        let inner = self.ensure_started().await?;
        match inner.as_ref() {
            BtBackendInner::Aria2 { aria2, .. } => {
                let parsed_ih = if known_info_hash.is_none() {
                    crate::bt_engine::parse_torrent_preview_bytes(&bytes, "upload.torrent")
                        .ok()
                        .map(|m| m.info_hash.to_ascii_lowercase())
                } else {
                    None
                };
                let effective_ih = known_info_hash.or(parsed_ih.as_deref());
                aria2
                    .add_torrent_bytes(
                        task_id,
                        bytes,
                        save_dir,
                        paused,
                        only_files,
                        effective_ih,
                        extra_trackers,
                    )
                    .await
            }
            BtBackendInner::Rqbit(r) => {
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
        let inner = self.ensure_started().await?;
        match inner.as_ref() {
            BtBackendInner::Aria2 { aria2, .. } => aria2.update_only_files(task_id, only_files).await,
            BtBackendInner::Rqbit(r) => r.update_only_files(task_id, only_files).await,
        }
    }

    pub async fn try_rebind_by_info_hash(&self, task_id: &str, info_hash: &str) -> bool {
        if let Some(inner) = self.current_inner() {
            match inner.as_ref() {
                BtBackendInner::Aria2 { aria2, .. } => {
                    aria2.try_rebind_by_info_hash(task_id, info_hash).await
                }
                BtBackendInner::Rqbit(r) => r.try_rebind_by_info_hash(task_id, info_hash).await,
            }
        } else {
            false
        }
    }

    pub async fn prune_orphan_gids(&self, known_info_hashes: &HashSet<String>) {
        if let Some(inner) = self.current_inner() {
            if let BtBackendInner::Aria2 { aria2, .. } = inner.as_ref() {
                aria2.prune_orphan_gids(known_info_hashes).await;
            }
        }
    }

    pub async fn get_snapshot(&self, task_id: &str) -> Option<BtTaskSnapshot> {
        let inner = self.current_inner()?;
        match inner.as_ref() {
            BtBackendInner::Aria2 { aria2, .. } => aria2.get_snapshot(task_id).await,
            BtBackendInner::Rqbit(r) => r.get_snapshot(task_id).await,
        }
    }

    pub async fn pause(&self, task_id: &str) -> Result<()> {
        let Some(inner) = self.current_inner() else {
            return Ok(());
        };
        match inner.as_ref() {
            BtBackendInner::Aria2 { aria2, .. } => aria2.pause(task_id).await,
            BtBackendInner::Rqbit(r) => r.pause(task_id).await,
        }
    }

    pub async fn resume(&self, task_id: &str) -> Result<bool> {
        let inner = self.ensure_started().await?;
        match inner.as_ref() {
            BtBackendInner::Aria2 { aria2, .. } => aria2.resume(task_id).await,
            BtBackendInner::Rqbit(r) => r.resume(task_id).await,
        }
    }

    pub async fn delete(&self, task_id: &str, delete_files: bool) -> Result<()> {
        self.delete_with_hash(task_id, None, delete_files).await
    }

    pub async fn delete_with_hash(
        &self,
        task_id: &str,
        info_hash: Option<&str>,
        delete_files: bool,
    ) -> Result<()> {
        let Some(inner) = self.current_inner() else {
            return Ok(());
        };
        match inner.as_ref() {
            BtBackendInner::Aria2 { aria2, .. } => {
                aria2.delete(task_id, info_hash, delete_files).await
            }
            BtBackendInner::Rqbit(r) => r.delete(task_id, delete_files).await,
        }
    }

    pub async fn stop(&self) {
        let _guard = self.init_lock.lock().await;
        let taken = {
            self.inner
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .take()
        };
        if let Some(inner) = taken {
            match inner.as_ref() {
                BtBackendInner::Aria2 { aria2, .. } => aria2.stop().await,
                BtBackendInner::Rqbit(r) => r.stop().await,
            }
        }
    }
}
