use crate::model::{EngineSettings, TorrentFileInfo, TorrentPreviewResponse};
use anyhow::{anyhow, Context, Result};
use librqbit::api::TorrentIdOrHash;
use librqbit::dht::DhtPersistenceConfig;
use librqbit::limits::LimitsConfig;
use librqbit::{
    AddTorrent, AddTorrentOptions, AddTorrentResponse, DhtSessionConfig, ListenerMode,
    ListenerOptions, ManagedTorrent, Session, SessionOptions, SessionPersistenceConfig,
    TorrentStatsState,
};
use std::collections::{HashMap, HashSet};
use std::net::{Ipv4Addr, SocketAddr};
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::RwLock;
use tracing::{info, warn};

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
}

impl BtEngine {
    pub async fn new(data_dir: &Path, settings: &EngineSettings) -> Result<Self> {
        let default_output = PathBuf::from(&settings.download_dir);
        tokio::fs::create_dir_all(&default_output).await.ok();

        let bt_state_dir = data_dir.join("bt_session");
        tokio::fs::create_dir_all(&bt_state_dir).await.ok();

        let dht = if settings.enable_dht {
            Some(DhtSessionConfig {
                bootstrap_addrs: None, // Uses built-in Mainline DHT bootstrap routers automatically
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

        let opts = SessionOptions {
            dht,
            disable_trackers: false,
            fastresume: true,
            persistence: Some(SessionPersistenceConfig::Json {
                folder: Some(bt_state_dir),
            }),
            listen: Some(ListenerOptions {
                mode: ListenerMode::TcpAndUtp,
                listen_addr: SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0)),
                enable_upnp_port_forwarding: settings.enable_upnp,
                ..Default::default()
            }),
            ratelimits: limits,
            peer_limit: Some(128),
            disable_local_service_discovery: false,
            client_name_and_version: Some("PikRush 0.1.0".to_string()),
            ..Default::default()
        };

        let session = Session::new_with_opts(default_output, opts)
            .await
            .context("failed to start librqbit BitTorrent session")?;

        info!(
            dht_enabled = settings.enable_dht,
            upnp = settings.enable_upnp,
            "BitTorrent DHT engine initialized"
        );

        Ok(Self {
            session,
            handles: RwLock::new(HashMap::new()),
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
        let opts = AddTorrentOptions {
            list_only: true,
            ..Default::default()
        };

        let response = self
            .session
            .add_torrent(AddTorrent::from_bytes(bytes), Some(opts))
            .await
            .context("解析 .torrent 种子文件失败")?;

        let list = match response {
            AddTorrentResponse::ListOnly(l) => l,
            _ => return Err(anyhow!("unexpected non-list_only response while previewing torrent")),
        };

        let info_hash = list.info_hash.as_string();
        let name = list
            .info
            .name()
            .map(|n| n.into_owned())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| fallback_name.trim_end_matches(".torrent").to_string());

        let mut total_bytes = 0u64;
        let files: Vec<TorrentFileInfo> = list
            .info
            .iter_file_details()
            .enumerate()
            .map(|(index, fd)| {
                total_bytes = total_bytes.saturating_add(fd.len);
                TorrentFileInfo {
                    index,
                    name: fd.filename.to_pathbuf().to_string_lossy().to_string(),
                    length: fd.len,
                    downloaded: 0,
                    included: true,
                }
            })
            .collect();

        Ok(TorrentPreviewResponse {
            name,
            info_hash,
            total_bytes,
            files,
        })
    }

    pub async fn add_magnet_or_url(
        &self,
        task_id: &str,
        source: &str,
        save_dir: &str,
        paused: bool,
    ) -> Result<BtTaskSnapshot> {
        tokio::fs::create_dir_all(save_dir).await.ok();
        let opts = AddTorrentOptions {
            paused,
            overwrite: true,
            output_folder: Some(save_dir.to_string()),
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
        let opts = AddTorrentOptions {
            paused,
            overwrite: true,
            output_folder: Some(save_dir.to_string()),
            only_files: normalized_only_files,
            ..Default::default()
        };

        let response = self
            .session
            .add_torrent(AddTorrent::from_bytes(bytes), Some(opts))
            .await
            .context("failed to add .torrent bytes")?;

        self.register_response(task_id, response).await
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
