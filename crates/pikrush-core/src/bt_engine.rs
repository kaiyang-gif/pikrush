use crate::model::{EngineSettings, TorrentFileInfo, TorrentPreviewResponse};
use anyhow::{anyhow, Context, Result};
use librqbit::api::TorrentIdOrHash;
use librqbit::dht::DhtPersistenceConfig;
use librqbit::limits::LimitsConfig;
use librqbit::{
    AddTorrent, AddTorrentOptions, AddTorrentResponse, ConnectionOptions, DhtSessionConfig,
    ListenerMode, ListenerOptions, ManagedTorrent, PeerConnectionOptions, Session, SessionOptions,
    SessionPersistenceConfig, TorrentStatsState,
};
use std::collections::{HashMap, HashSet};
use std::net::{Ipv6Addr, SocketAddr};
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::RwLock;
use tracing::{info, warn};
use url::Url;

/// Multi-region Mainline DHT bootstrap routers for fast cold-start routing table discovery.
const DHT_BOOTSTRAP_NODES: &[&str] = &[
    "router.bitcomet.com:6881",
    "router.bittorrent.com:6881",
    "router.utorrent.com:6881",
    "dht.transmissionbt.com:6881",
    "dht.libtorrent.org:25401",
    "dht.aelitis.com:6881",
    "router.silotis.us:6881",
    "router.nuh.dev:6881",
    "dht.anacrolix.link:42069",
];

/// Curated built-in fallback public trackers merged automatically in the background
/// so users NEVER have to manually hunt for or paste tracker lists.
const BUILTIN_PUBLIC_TRACKERS: &[&str] = &[
    "https://tracker.tamersunion.org:443/announce",
    "https://tracker.gbitt.info:443/announce",
    "https://tracker.loligirl.cn:443/announce",
    "https://tr.burnabyhighstar.com:443/announce",
    "https://tracker.renfei.net:443/announce",
    "http://tracker.bt4g.com:2095/announce",
    "http://tracker.dler.org:6969/announce",
    "http://tracker.files.fm:6969/announce",
    "http://tracker.mywaifu.best:6969/announce",
    "http://open.acgnxtracker.com:80/announce",
    "http://t.nyaatracker.com:80/announce",
    "udp://tracker.opentrackr.org:1337/announce",
    "udp://open.stealth.si:80/announce",
    "udp://tracker.torrent.eu.org:451/announce",
    "udp://open.demonii.com:1337/announce",
    "udp://exodus.desync.com:6969/announce",
    "udp://tracker.openbittorrent.com:6969/announce",
    "udp://explodie.org:6969/announce",
    "udp://tracker.tiny-vps.com:6969/announce",
    "udp://tracker.dler.org:6969/announce",
    "udp://tracker.moeking.me:6969/announce",
    "udp://tracker1.bt.moack.co.kr:80/announce",
    "udp://tracker.bittor.pw:1337/announce",
    "udp://opentracker.io:6969/announce",
    "udp://tracker.theoks.net:6969/announce",
    "udp://p4p.arenabg.com:1337/announce",
    "udp://tracker.tryhackx.org:6969/announce",
];

/// Mirrors of public live-checked tracker lists fetched silently in the background.
const AUTO_TRACKER_LIST_URLS: &[&str] = &[
    "https://cf.trackerslist.com/best.txt",
    "https://cdn.jsdelivr.net/gh/ngosang/trackerslist@master/trackers_best.txt",
    "https://fastly.jsdelivr.net/gh/XIU2/TrackersListCollection@master/best.txt",
];

#[derive(Debug, Clone)]
pub struct BtTaskSnapshot {
    pub name: Option<String>,
    pub info_hash: String,
    pub total_bytes: u64,
    pub downloaded_bytes: u64,
    pub uploaded_bytes: u64,
    pub download_speed: u64,
    pub upload_speed: u64,
    pub peers_live: u32,
    pub peers_seen: u32,
    pub finished: bool,
    pub paused: bool,
    pub initializing: bool,
    pub error: Option<String>,
    pub files: Vec<TorrentFileInfo>,
    pub output_folder: PathBuf,
}

pub struct BtEngine {
    session: Arc<Session>,
    /// Maps PikRush task_id -> librqbit TorrentId
    handles: RwLock<HashMap<String, usize>>,
    /// Latest auto-synced public tracker URLs merged invisibly into newly added tasks
    auto_trackers: Arc<RwLock<Vec<String>>>,
}

/// Pure in-memory `.torrent` bencode parser (zero Session, zero Tokio tasks, zero RAM overhead).
pub fn parse_torrent_preview_bytes(
    bytes: &[u8],
    fallback_name: &str,
) -> Result<TorrentPreviewResponse> {
    let meta = librqbit::torrent_from_bytes(bytes).context("解析 .torrent 种子文件失败")?;
    let info_hash = meta.info_hash.as_string();
    let name = meta
        .info
        .data
        .name
        .as_ref()
        .map(|b| String::from_utf8_lossy(b.as_ref()).trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| fallback_name.trim_end_matches(".torrent").to_string());

    let mut total_bytes = 0u64;
    let files: Vec<TorrentFileInfo> = if let Some(ref raw_files) = meta.info.data.files {
        raw_files
            .iter()
            .enumerate()
            .map(|(index, f)| {
                total_bytes = total_bytes.saturating_add(f.length);
                let rel_path = f
                    .path
                    .iter()
                    .map(|seg| String::from_utf8_lossy(seg.as_ref()).into_owned())
                    .collect::<Vec<_>>()
                    .join("/");
                TorrentFileInfo {
                    index,
                    name: if rel_path.is_empty() {
                        format!("file_{index}")
                    } else {
                        rel_path
                    },
                    length: f.length,
                    downloaded: 0,
                    included: true,
                }
            })
            .collect()
    } else {
        let len = meta.info.data.length.unwrap_or(0);
        total_bytes = len;
        vec![TorrentFileInfo {
            index: 0,
            name: name.clone(),
            length: len,
            downloaded: 0,
            included: true,
        }]
    };

    Ok(TorrentPreviewResponse {
        name,
        info_hash,
        total_bytes,
        files,
    })
}

impl BtEngine {
    pub async fn new(data_dir: &Path, settings: &EngineSettings) -> Result<Self> {
        let default_output = PathBuf::from(&settings.download_dir);
        tokio::fs::create_dir_all(&default_output).await.ok();

        let bt_state_dir = data_dir.join("bt_session");
        tokio::fs::create_dir_all(&bt_state_dir).await.ok();

        let dht = if settings.enable_dht {
            Some(DhtSessionConfig {
                bootstrap_addrs: Some(
                    DHT_BOOTSTRAP_NODES
                        .iter()
                        .map(|s| (*s).to_string())
                        .collect(),
                ),
                port: None,
                persistence: Some(DhtPersistenceConfig {
                    dump_interval: None,
                    config_filename: Some(data_dir.join("dht.json")),
                }),
            })
        } else {
            None
        };

        let limits = LimitsConfig {
            download_bps: bps_to_nonzero_u32(settings.max_download_speed_bps),
            upload_bps: bps_to_nonzero_u32(settings.max_upload_speed_bps),
        };

        let cache_file = data_dir.join("auto_trackers.txt");
        let initial_trackers_vec = if settings.auto_sync_trackers {
            load_initial_trackers(&cache_file).await
        } else {
            Vec::new()
        };
        let initial_trackers_set: HashSet<Url> = initial_trackers_vec
            .iter()
            .filter_map(|s| Url::parse(s).ok())
            .collect();

        let proxy_url = settings.bt_proxy_url.trim();
        let connect_opts = ConnectionOptions {
            enable_tcp: true,
            proxy_url: if proxy_url.is_empty() {
                None
            } else {
                Some(proxy_url.to_string())
            },
            peer_opts: Some(PeerConnectionOptions {
                connect_timeout: Some(Duration::from_secs(5)),
                read_write_timeout: Some(Duration::from_secs(15)),
                keep_alive_interval: Some(Duration::from_secs(60)),
                max_request_window: Some(256),
            }),
        };

        // Use dual-stack IPv6 unspecified `[::]:0` so both IPv4 AND public IPv6 peers
        // (crucial behind CGNAT in China) can connect cleanly on Windows/macOS/Linux.
        let opts = SessionOptions {
            dht,
            disable_trackers: false,
            fastresume: true,
            persistence: Some(SessionPersistenceConfig::Json {
                folder: Some(bt_state_dir),
            }),
            listen: Some(ListenerOptions {
                mode: ListenerMode::TcpAndUtp,
                listen_addr: SocketAddr::from((Ipv6Addr::UNSPECIFIED, 0)),
                enable_upnp_port_forwarding: settings.enable_upnp,
                ipv4_only: false,
                ..Default::default()
            }),
            connect: Some(connect_opts),
            ratelimits: limits,
            trackers: initial_trackers_set,
            peer_limit: Some(256),
            disable_local_service_discovery: false,
            ipv4_only: false,
            client_name_and_version: Some("PikRush 0.2.0".to_string()),
            ..Default::default()
        };

        let session = Session::new_with_opts(default_output, opts)
            .await
            .context("failed to start librqbit BitTorrent session")?;

        let auto_trackers = Arc::new(RwLock::new(initial_trackers_vec));

        if settings.auto_sync_trackers {
            let trackers_store = auto_trackers.clone();
            let cache_path = cache_file.clone();
            tokio::spawn(async move {
                refresh_public_trackers_bg(trackers_store, cache_path).await;
            });
        }

        info!(
            dht_enabled = settings.enable_dht,
            upnp = settings.enable_upnp,
            auto_trackers = settings.auto_sync_trackers,
            "BitTorrent dual-stack IPv6+DHT engine initialized"
        );

        Ok(Self {
            session,
            handles: RwLock::new(HashMap::new()),
            auto_trackers,
        })
    }

    /// Lightweight offline-only librqbit Session (zero listening ports, zero DHT, zero persistence)
    /// used purely for instant `.torrent` metadata parsing when aria2c is the active BT backend.
    pub async fn new_preview_only(data_dir: &Path, settings: &EngineSettings) -> Result<Self> {
        let default_output = PathBuf::from(&settings.download_dir);
        tokio::fs::create_dir_all(&default_output).await.ok();
        let _ = data_dir;

        let opts = SessionOptions {
            dht: None,
            disable_trackers: true,
            fastresume: false,
            persistence: None,
            listen: None,
            disable_local_service_discovery: true,
            ..Default::default()
        };

        let session = Session::new_with_opts(default_output, opts)
            .await
            .context("failed to start preview-only librqbit parser")?;

        Ok(Self {
            session,
            handles: RwLock::new(HashMap::new()),
            auto_trackers: Arc::new(RwLock::new(Vec::new())),
        })
    }

    pub fn apply_limits(&self, download_bps: u64, upload_bps: u64) {
        self.session
            .ratelimits
            .set_download_bps(bps_to_nonzero_u32(download_bps));
        self.session
            .ratelimits
            .set_upload_bps(bps_to_nonzero_u32(upload_bps));
    }

    pub fn dht_status(&self) -> (bool, u32) {
        match self.session.get_dht() {
            Some(dht) => {
                let s = dht.stats();
                (true, (s.routing_table_size + s.routing_table_size_v6) as u32)
            }
            None => (false, 0),
        }
    }

    /// Parse a `.torrent` file without adding it to the session so the user can pick specific files.
    pub async fn preview_torrent_bytes(
        &self,
        bytes: Vec<u8>,
        fallback_name: &str,
    ) -> Result<TorrentPreviewResponse> {
        parse_torrent_preview_bytes(&bytes, fallback_name)
    }

    pub async fn add_magnet_or_url(
        &self,
        task_id: &str,
        source: &str,
        save_dir: &str,
        paused: bool,
    ) -> Result<BtTaskSnapshot> {
        tokio::fs::create_dir_all(save_dir).await.ok();
        let extra_trackers = self.current_extra_trackers().await;
        let opts = AddTorrentOptions {
            paused,
            overwrite: true,
            output_folder: Some(save_dir.to_string()),
            trackers: extra_trackers,
            peer_limit: Some(256),
            ..Default::default()
        };

        let response = self
            .session
            .add_torrent(AddTorrent::from_url(source), Some(opts))
            .await
            .with_context(|| format!("failed to add torrent/magnet: {source}"))?;

        self.register_response(task_id, response).await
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
        let normalized_only_files = only_files.filter(|v| !v.is_empty());
        let extra_trackers = self.current_extra_trackers().await;
        let opts = AddTorrentOptions {
            paused,
            overwrite: true,
            output_folder: Some(save_dir.to_string()),
            only_files: normalized_only_files,
            trackers: extra_trackers,
            peer_limit: Some(256),
            ..Default::default()
        };

        let response = self
            .session
            .add_torrent(AddTorrent::from_bytes(bytes), Some(opts))
            .await
            .context("failed to add .torrent bytes")?;

        self.register_response(task_id, response).await
    }

    async fn current_extra_trackers(&self) -> Option<Vec<String>> {
        let list = self.auto_trackers.read().await;
        if list.is_empty() {
            None
        } else {
            Some(list.clone())
        }
    }

    /// Dynamically update which files are selected for download on a managed torrent.
    pub async fn update_only_files(
        &self,
        task_id: &str,
        only_files: &[usize],
    ) -> Result<BtTaskSnapshot> {
        if only_files.is_empty() {
            return Err(anyhow!("请至少勾选一个要下载的文件"));
        }
        let tid = self
            .handles
            .read()
            .await
            .get(task_id)
            .copied()
            .ok_or_else(|| anyhow!("该种子尚未完成元数据初始化，请稍后再试"))?;

        let handle = self
            .session
            .get(TorrentIdOrHash::Id(tid))
            .ok_or_else(|| anyhow!("找不到对应的 BT 任务句柄"))?;

        // Ensure initial disk/hash initialization finishes before mutating selected files
        tokio::time::timeout(std::time::Duration::from_secs(5), handle.wait_until_initialized())
            .await
            .map_err(|_| anyhow!("种子正在初始化校验，请稍候再试"))?
            .context("种子初始化失败")?;

        let set: HashSet<usize> = only_files.iter().copied().collect();
        self.session
            .update_only_files(&handle, &set)
            .await
            .context("更新勾选文件列表失败")?;

        Ok(snapshot_from_handle(&handle))
    }

    /// Re-bind an existing persisted torrent by its info_hash after app restart.
    pub async fn try_rebind_by_info_hash(&self, task_id: &str, info_hash: &str) -> bool {
        let found_id: Option<usize> = self.session.with_torrents(|iter| {
            for (tid, handle) in iter {
                if handle.info_hash().as_string().eq_ignore_ascii_case(info_hash) {
                    return Some(tid);
                }
            }
            None
        });

        if let Some(tid) = found_id {
            self.handles.write().await.insert(task_id.to_string(), tid);
            true
        } else {
            false
        }
    }

    async fn register_response(
        &self,
        task_id: &str,
        response: AddTorrentResponse,
    ) -> Result<BtTaskSnapshot> {
        let (tid, handle) = match response {
            AddTorrentResponse::Added(id, h) | AddTorrentResponse::AlreadyManaged(id, h) => (id, h),
            AddTorrentResponse::ListOnly(_) => {
                return Err(anyhow!("unexpected list_only response from librqbit"));
            }
        };

        self.handles.write().await.insert(task_id.to_string(), tid);
        Ok(snapshot_from_handle(&handle))
    }

    pub async fn get_snapshot(&self, task_id: &str) -> Option<BtTaskSnapshot> {
        let tid = *self.handles.read().await.get(task_id)?;
        let handle = self.session.get(TorrentIdOrHash::Id(tid))?;
        Some(snapshot_from_handle(&handle))
    }

    pub async fn pause(&self, task_id: &str) -> Result<()> {
        let tid = match self.handles.read().await.get(task_id).copied() {
            Some(id) => id,
            None => return Ok(()),
        };
        if let Some(handle) = self.session.get(TorrentIdOrHash::Id(tid)) {
            self.session.pause(&handle).await?;
        }
        Ok(())
    }

    pub async fn resume(&self, task_id: &str) -> Result<bool> {
        let tid = match self.handles.read().await.get(task_id).copied() {
            Some(id) => id,
            None => return Ok(false),
        };
        if let Some(handle) = self.session.get(TorrentIdOrHash::Id(tid)) {
            self.session.unpause(&handle).await?;
            return Ok(true);
        }
        Ok(false)
    }

    pub async fn delete(&self, task_id: &str, delete_files: bool) -> Result<()> {
        let tid = self.handles.write().await.remove(task_id);
        if let Some(id) = tid {
            if let Err(e) = self
                .session
                .delete(TorrentIdOrHash::Id(id), delete_files)
                .await
            {
                warn!("failed to delete torrent {id} from librqbit session: {e}");
            }
        }
        Ok(())
    }

    pub async fn stop(&self) {
        self.session.stop().await;
    }
}

pub async fn load_initial_trackers(cache_file: &Path) -> Vec<String> {
    let mut set = HashSet::new();
    let mut out = Vec::new();

    for &t in BUILTIN_PUBLIC_TRACKERS {
        if set.insert(t.to_string()) {
            out.push(t.to_string());
        }
    }

    if let Ok(content) = tokio::fs::read_to_string(cache_file).await {
        for line in content.lines() {
            let trimmed = line.trim();
            if is_valid_tracker_url(trimmed) && set.insert(trimmed.to_string()) {
                out.push(trimmed.to_string());
            }
        }
    }

    out
}

pub async fn refresh_public_trackers_to_cache(cache_file: &Path) -> Option<Vec<String>> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(8))
        .user_agent(crate::model::DEFAULT_BROWSER_USER_AGENT)
        .build()
        .ok()?;

    let mut fetched = Vec::new();
    let mut seen = HashSet::new();

    for &url in AUTO_TRACKER_LIST_URLS {
        match client.get(url).send().await {
            Ok(resp) if resp.status().is_success() => {
                if let Ok(text) = resp.text().await {
                    for line in text.lines() {
                        let trimmed = line.trim();
                        if is_valid_tracker_url(trimmed) && seen.insert(trimmed.to_string()) {
                            fetched.push(trimmed.to_string());
                        }
                    }
                    if fetched.len() >= 20 {
                        break;
                    }
                }
            }
            _ => continue,
        }
    }

    if fetched.is_empty() {
        return None;
    }

    // Merge with curated built-ins and cap at 60 best trackers
    for &t in BUILTIN_PUBLIC_TRACKERS {
        if seen.insert(t.to_string()) {
            fetched.push(t.to_string());
        }
    }
    fetched.truncate(60);

    let payload = fetched.join("\n");
    let _ = tokio::fs::write(cache_file, payload).await;
    info!(count = fetched.len(), "auto-synced public BT trackers in background");
    Some(fetched)
}

async fn refresh_public_trackers_bg(store: Arc<RwLock<Vec<String>>>, cache_file: PathBuf) {
    if let Some(fetched) = refresh_public_trackers_to_cache(&cache_file).await {
        *store.write().await = fetched;
    }
}

fn is_valid_tracker_url(s: &str) -> bool {
    if s.is_empty() || s.starts_with('#') {
        return false;
    }
    let Ok(u) = Url::parse(s) else {
        return false;
    };
    matches!(u.scheme(), "udp" | "http" | "https")
}

fn snapshot_from_handle(handle: &Arc<ManagedTorrent>) -> BtTaskSnapshot {
    let stats = handle.stats();
    let info_hash = handle.info_hash().as_string();
    let name = handle.name();
    let output_folder = PathBuf::new();

    let (download_speed, upload_speed, peers_live, peers_seen) = match &stats.live {
        Some(live) => (
            live.download_speed.as_bytes(),
            live.upload_speed.as_bytes(),
            live.snapshot.peer_stats.live,
            live.snapshot.peer_stats.seen,
        ),
        None => (0, 0, 0, 0),
    };

    let (paused, initializing) = match stats.state {
        TorrentStatsState::Paused => (true, false),
        TorrentStatsState::Initializing { paused } => (paused, true),
        TorrentStatsState::Live => (false, false),
        TorrentStatsState::Error => (false, false),
    };

    let only_files = handle.only_files();
    let files = handle
        .with_metadata(|meta| {
            meta.file_infos
                .iter()
                .enumerate()
                .map(|(idx, fi)| {
                    let downloaded = stats.file_progress.get(idx).copied().unwrap_or(0);
                    let included = only_files
                        .as_ref()
                        .map(|list| list.contains(&idx))
                        .unwrap_or(true);
                    TorrentFileInfo {
                        index: idx,
                        name: fi.relative_filename.to_string_lossy().to_string(),
                        length: fi.len,
                        downloaded,
                        included,
                    }
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();

    BtTaskSnapshot {
        name,
        info_hash,
        total_bytes: stats.total_bytes,
        downloaded_bytes: stats.progress_bytes,
        uploaded_bytes: stats.uploaded_bytes,
        download_speed,
        upload_speed,
        peers_live,
        peers_seen,
        finished: stats.finished,
        paused,
        initializing,
        error: stats.error,
        files,
        output_folder,
    }
}

fn bps_to_nonzero_u32(bps: u64) -> Option<NonZeroU32> {
    if bps == 0 {
        None
    } else {
        let clamped = bps.min(u32::MAX as u64) as u32;
        NonZeroU32::new(clamped)
    }
}
