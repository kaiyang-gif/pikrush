pub mod aria2_engine;
pub mod bt_engine;
pub mod hls_engine;
pub mod http_engine;
pub mod manager;
pub mod model;
pub mod ratelimit;
pub mod storage;
pub mod sys_utils;
pub mod torrent_search;
pub mod tracker_scrape;
pub mod updater;
pub mod webdav;
pub mod ytdlp_engine;

pub use manager::{classify_source, extract_clipboard_download_links, DownloadManager};
pub use model::{
    AddTaskRequest, AddTorrentBytesRequest, CheckMagnetsHealthRequest, DownloadTask,
    DuplicatePolicy, DuplicateTaskMatch, EngineSettings, EngineSnapshot, ExtractArchiveResult,
    FileChecksumResult, GlobalStats, MagnetHealthItem, PlaylistEntry, PlaylistInspectResponse,
    RefreshTaskSourceRequest, SearchSourceKind, SearchSourceStat, SegmentState, TaskKind,
    TaskStatus, TorrentFileInfo, TorrentPreviewRequest, TorrentPreviewResponse,
    TorrentSearchRequest, TorrentSearchResponse, TorrentSearchResult, TorrentSearchSource,
    UpdateCheckResult, UpdateProgressEvent, UpdateTorrentFilesRequest, WebDavDownloadRequest,
    WebDavEntry, WebDavListRequest, WebDavListResponse, WebDavProfile,
};

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::extract::State;
    use axum::http::{header, HeaderMap, StatusCode};
    use axum::response::IntoResponse;
    use axum::routing::get;
    use axum::Router;
    use std::sync::Arc;
    use std::time::Duration;
    use tempfile::TempDir;
    use tokio::net::TcpListener;

    async fn serve_range_file(
        State(data): State<Arc<Vec<u8>>>,
        headers: HeaderMap,
    ) -> impl IntoResponse {
        let total = data.len();
        if let Some(range_val) = headers.get(header::RANGE).and_then(|v| v.to_str().ok()) {
            if let Some(spec) = range_val.strip_prefix("bytes=") {
                let mut parts = spec.split('-');
                let start: usize = parts.next().unwrap_or("0").parse().unwrap_or(0);
                let end: usize = parts
                    .next()
                    .filter(|s| !s.is_empty())
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(total - 1)
                    .min(total - 1);

                let slice = data[start..=end].to_vec();
                let mut resp_headers = HeaderMap::new();
                resp_headers.insert(header::ACCEPT_RANGES, "bytes".parse().unwrap());
                resp_headers.insert(
                    header::CONTENT_RANGE,
                    format!("bytes {start}-{end}/{total}").parse().unwrap(),
                );
                resp_headers.insert(
                    header::CONTENT_LENGTH,
                    slice.len().to_string().parse().unwrap(),
                );
                resp_headers.insert(
                    header::CONTENT_DISPOSITION,
                    "attachment; filename=\"test-video-4mb.bin\"".parse().unwrap(),
                );
                return (StatusCode::PARTIAL_CONTENT, resp_headers, Body::from(slice));
            }
        }

        let mut resp_headers = HeaderMap::new();
        resp_headers.insert(header::ACCEPT_RANGES, "bytes".parse().unwrap());
        resp_headers.insert(header::CONTENT_LENGTH, total.to_string().parse().unwrap());
        resp_headers.insert(
            header::CONTENT_DISPOSITION,
            "attachment; filename=\"test-video-4mb.bin\"".parse().unwrap(),
        );
        (StatusCode::OK, resp_headers, Body::from((*data).clone()))
    }

    #[test]
    fn test_classify_sources_and_thunder_link() {
        let (kind, url, name) =
            classify_source("https://example.com/files/ubuntu-24.04.iso").unwrap();
        assert_eq!(kind, TaskKind::Http);
        assert_eq!(url, "https://example.com/files/ubuntu-24.04.iso");
        assert_eq!(name, "ubuntu-24.04.iso");

        let (kind, _, name) = classify_source(
            "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567&dn=Big+Buck+Bunny",
        )
        .unwrap();
        assert_eq!(kind, TaskKind::Torrent);
        assert_eq!(name, "Big Buck Bunny");

        let (kind, mag, _) =
            classify_source("0123456789abcdef0123456789abcdef01234567").unwrap();
        assert_eq!(kind, TaskKind::Torrent);
        assert!(mag.starts_with("magnet:?xt=urn:btih:"));

        // thunder:// link decoding
        use base64::Engine as _;
        let encoded = base64::engine::general_purpose::STANDARD
            .encode("AAhttps://cdn.example.com/movie.mkvZZ");
        let (kind, decoded, name) = classify_source(&format!("thunder://{encoded}")).unwrap();
        assert_eq!(kind, TaskKind::Http);
        assert_eq!(decoded, "https://cdn.example.com/movie.mkv");
        assert_eq!(name, "movie.mkv");
    }

    #[tokio::test]
    async fn test_multithreaded_http_range_download_and_integrity() {
        // Build a deterministic 4 MiB test payload
        let payload_len = 4 * 1024 * 1024;
        let payload: Vec<u8> = (0..payload_len)
            .map(|i| ((i * 31 + 17) & 0xFF) as u8)
            .collect();
        let state = Arc::new(payload.clone());

        let app = Router::new()
            .route("/file.bin", get(serve_range_file))
            .with_state(state);

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        let tmp = TempDir::new().unwrap();
        let data_dir = tmp.path().join("data");
        let dl_dir = tmp.path().join("downloads");
        let mgr = DownloadManager::new(data_dir).await.unwrap();

        let mut settings = mgr.get_settings().await;
        settings.download_dir = dl_dir.to_string_lossy().to_string();
        settings.http_threads = 8;
        settings.max_download_speed_bps = 0; // Unlimited
        mgr.update_settings(settings).await.unwrap();

        let created = mgr
            .add_tasks(AddTaskRequest {
                source: format!("http://{addr}/file.bin"),
                save_dir: None,
                file_name: None,
                threads: Some(8),
                start_immediately: Some(true),
                headers: None,
                audio_url: None,
                quality: None,
                duplicate_policy: None,
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(created.len(), 1);
        let task_id = created[0].id.clone();

        // Wait up to 15s for multi-threaded download to finish
        let mut final_task = None;
        for _ in 0..150 {
            let tasks = mgr.list_tasks().await;
            let t = tasks.into_iter().find(|t| t.id == task_id).unwrap();
            if t.status == TaskStatus::Completed {
                final_task = Some(t);
                break;
            }
            if t.status == TaskStatus::Error {
                panic!("download failed: {:?}", t.error_message);
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }

        let task = final_task.expect("download did not complete in time");
        assert!(task.supports_range);
        assert!(task.segments.len() >= 8);
        assert_eq!(task.total_bytes, payload_len as u64);
        assert_eq!(task.downloaded_bytes, payload_len as u64);
        assert_eq!(task.name, "test-video-4mb.bin");

        let saved_bytes = tokio::fs::read(task.file_path.unwrap()).await.unwrap();
        assert_eq!(saved_bytes.len(), payload.len());
        assert_eq!(saved_bytes, payload, "downloaded bytes must match byte-for-byte");

        mgr.shutdown().await;
    }

    #[tokio::test]
    async fn test_torrent_file_preview_selective_download_and_dynamic_update() {
        use base64::Engine as _;

        let tmp = TempDir::new().unwrap();
        let src_dir = tmp.path().join("seed_src");
        tokio::fs::create_dir_all(&src_dir).await.unwrap();
        tokio::fs::write(src_dir.join("01_movie.mkv"), vec![b'M'; 64 * 1024])
            .await
            .unwrap();
        tokio::fs::write(src_dir.join("02_subtitle.srt"), vec![b'S'; 8 * 1024])
            .await
            .unwrap();
        tokio::fs::write(src_dir.join("03_bonus.txt"), vec![b'B'; 4 * 1024])
            .await
            .unwrap();

        let spawner = librqbit::spawn_utils::BlockingSpawner::new(1);
        let created_torrent = librqbit::create_torrent(
            &src_dir,
            librqbit::CreateTorrentOptions {
                name: Some("pikrush-multi-pack"),
                ..Default::default()
            },
            &spawner,
        )
        .await
        .unwrap();
        let torrent_bytes = created_torrent.as_bytes().unwrap();
        let content_base64 = base64::engine::general_purpose::STANDARD.encode(&torrent_bytes);

        let data_dir = tmp.path().join("data");
        let dl_dir = tmp.path().join("downloads");
        let mgr = DownloadManager::new(data_dir).await.unwrap();

        let snap = mgr.snapshot().await;
        assert!(snap.stats.dht_enabled, "Mainline DHT must be enabled by default");

        // 1. Preview files before adding
        let preview = mgr
            .preview_torrent_bytes(TorrentPreviewRequest {
                file_name: "pikrush-multi-pack.torrent".to_string(),
                content_base64: content_base64.clone(),
            })
            .await
            .unwrap();
        assert_eq!(preview.name, "pikrush-multi-pack");
        assert_eq!(preview.files.len(), 3);
        assert_eq!(preview.total_bytes, (64 + 8 + 4) * 1024);

        // 2. Add selecting only file 0 and file 1 (skip file 2)
        let task = mgr
            .add_torrent_bytes(AddTorrentBytesRequest {
                file_name: "pikrush-multi-pack.torrent".to_string(),
                content_base64,
                save_dir: Some(dl_dir.to_string_lossy().to_string()),
                start_immediately: Some(false),
                only_files: Some(vec![0, 1]),
            })
            .await
            .unwrap();

        assert_eq!(task.kind, TaskKind::Torrent);
        assert_eq!(task.name, "pikrush-multi-pack");
        assert!(task.info_hash.is_some());
        assert_eq!(task.files.len(), 3);
        assert!(task.files[0].included);
        assert!(task.files[1].included);
        assert!(!task.files[2].included);
        assert_eq!(task.status, TaskStatus::Paused);

        // 3. Dynamically toggle selection to file 0 and file 2
        let updated = mgr
            .update_torrent_files(&task.id, vec![0, 2])
            .await
            .unwrap();
        assert!(updated.files[0].included);
        assert!(!updated.files[1].included);
        assert!(updated.files[2].included);

        mgr.shutdown().await;
    }

    #[test]
    fn test_extract_clipboard_download_links() {
        let sample = r#"
            普通聊天文本，不应该触发
            https://www.google.com/search?q=rust
            资源磁力: magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567&dn=Demo
            abcdef0123456789abcdef0123456789abcdef01
            https://example.org/releases/debian.iso.torrent
            thunder://QUFodHRwczovL2V4YW1wbGUuY29tL2ZpbGUubWt2Wlo=
            https://www.nvidia.cn/content/DriverDownloads/confirmation.php?url=/Windows/621.47/621.47-whql.exe&lang=cn
            https://github.com/kaiyang-gif/pikrush/releases/download/v0.6.0/PikRush_0.6.0_x64-setup.exe
            https://cdn.example.com/archive/game-pack.7z
        "#;
        let links = extract_clipboard_download_links(sample);
        assert_eq!(links.len(), 7);
        assert!(links[0].starts_with("magnet:?xt=urn:btih:0123456789"));
        assert_eq!(
            links[1],
            "magnet:?xt=urn:btih:abcdef0123456789abcdef0123456789abcdef01"
        );
        assert_eq!(links[2], "https://example.org/releases/debian.iso.torrent");
        assert!(links[3].starts_with("thunder://"));
        assert!(links[4].contains("confirmation.php"));
        assert!(links[5].ends_with("-setup.exe"));
        assert!(links[6].ends_with("game-pack.7z"));

        // Plain webpage URLs should not trigger false popups
        assert!(extract_clipboard_download_links("https://github.com/tauri-apps/tauri").is_empty());
        assert!(extract_clipboard_download_links("https://www.bilibili.com/video/BV1xx411c7mD").is_empty());
    }

    #[tokio::test]
    async fn test_hls_master_highest_resolution_and_anti_403_headers() {
        let app = Router::new()
            .route(
                "/master.m3u8",
                get(|headers: HeaderMap| async move {
                    let ua = headers
                        .get(header::USER_AGENT)
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("");
                    let referer = headers
                        .get(header::REFERER)
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("");
                    if !ua.contains("Mozilla/5.0") || referer != "https://www.douyin.com/" {
                        return (StatusCode::FORBIDDEN, "403 Forbidden".to_string());
                    }
                    let master = "#EXTM3U\n\
                        #EXT-X-STREAM-INF:BANDWIDTH=800000,RESOLUTION=854x480\n\
                        low.m3u8\n\
                        #EXT-X-STREAM-INF:BANDWIDTH=8500000,RESOLUTION=3840x2160\n\
                        uhd4k.m3u8\n\
                        #EXT-X-STREAM-INF:BANDWIDTH=2800000,RESOLUTION=1920x1080\n\
                        hd1080.m3u8\n";
                    (StatusCode::OK, master.to_string())
                }),
            )
            .route(
                "/uhd4k.m3u8",
                get(|| async {
                    "#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXTINF:4.0,\nseg0.ts\n#EXTINF:4.0,\nseg1.ts\n#EXT-X-ENDLIST\n"
                }),
            )
            .route("/seg0.ts", get(|| async { vec![0x47u8; 4096] }))
            .route("/seg1.ts", get(|| async { vec![0x48u8; 4096] }));

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        let tmp = TempDir::new().unwrap();
        let mgr = DownloadManager::new(tmp.path().join("data")).await.unwrap();
        let mut settings = mgr.get_settings().await;
        settings.download_dir = tmp.path().join("dl").to_string_lossy().to_string();
        mgr.update_settings(settings).await.unwrap();

        let mut headers = std::collections::HashMap::new();
        headers.insert("Referer".to_string(), "https://www.douyin.com/".to_string());

        let tasks = mgr
            .add_tasks(AddTaskRequest {
                source: format!("http://{addr}/master.m3u8"),
                save_dir: None,
                file_name: Some("douyin_4k_demo.mp4".to_string()),
                threads: Some(4),
                start_immediately: Some(true),
                headers: Some(headers),
                audio_url: None,
                quality: None,
                duplicate_policy: None,
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(tasks[0].kind, TaskKind::Hls);
        let id = tasks[0].id.clone();

        let mut completed = None;
        for _ in 0..100 {
            let t = mgr
                .list_tasks()
                .await
                .into_iter()
                .find(|x| x.id == id)
                .unwrap();
            if t.status == TaskStatus::Completed {
                completed = Some(t);
                break;
            }
            if t.status == TaskStatus::Error {
                panic!("HLS task failed: {:?}", t.error_message);
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }

        let done = completed.expect("HLS task did not finish in time");
        let saved = tokio::fs::read(done.file_path.unwrap()).await.unwrap();
        assert_eq!(saved.len(), 8192);
        assert_eq!(&saved[..4096], &[0x47u8; 4096]);
        assert_eq!(&saved[4096..], &[0x48u8; 4096]);

        mgr.shutdown().await;
    }

    #[tokio::test]
    async fn test_aria2_encrypted_sidecar_is_active_when_installed() {
        let tmp = TempDir::new().unwrap();
        let mgr = DownloadManager::new(tmp.path().join("data")).await.unwrap();
        let snap_idle = mgr.snapshot().await;
        if crate::aria2_engine::find_aria2c_binary(None).is_some() {
            assert_eq!(
                snap_idle.stats.bt_engine_name, "aria2",
                "aria2c should be selected automatically when binary is present"
            );
            assert!(snap_idle.stats.dht_enabled);
            // Lazy startup: zero child process / zero peers until first BT task or explicit ensure_bt_ready()
            mgr.ensure_bt_ready().await.unwrap();
            let snap_ready = mgr.snapshot().await;
            assert!(
                snap_ready.stats.dht_peers > 0,
                "auto-synced trackers should be loaded once BT engine activates"
            );
        }
        mgr.shutdown().await;
    }

    #[tokio::test]
    async fn test_cf_worker_url_rewrite_and_end_to_end_accelerated_download() {
        use crate::http_engine::resolve_accelerated_url;
        use axum::extract::Query;
        use std::collections::HashMap;
        use std::sync::atomic::{AtomicUsize, Ordering};

        // 1. Rule & security unit checks
        let mut s = EngineSettings::default();
        s.cf_worker_url = "https://pikrush-boost.example.workers.dev/".to_string();
        s.cf_worker_token = "tok123".to_string();
        s.cf_worker_mode = "domains".to_string();

        let mut h = HashMap::new();
        let (eff, accel) = resolve_accelerated_url(
            "https://objects.githubusercontent.com/org/repo/app.exe",
            &mut h,
            &s,
        );
        assert!(accel);
        assert!(eff.starts_with("https://pikrush-boost.example.workers.dev/?url="));
        assert_eq!(h.get("X-PikRush-Token").map(String::as_str), Some("tok123"));

        let mut h2 = HashMap::new();
        let (eff2, accel2) =
            resolve_accelerated_url("https://dl.domestic.cn/file.zip", &mut h2, &s);
        assert!(!accel2);
        assert_eq!(eff2, "https://dl.domestic.cn/file.zip");
        assert!(!h2.contains_key("X-PikRush-Token"));

        // Mode "all" accelerates public hosts but skips localhost/private IPs
        s.cf_worker_mode = "all".to_string();
        let mut h3 = HashMap::new();
        let (_, accel_local) =
            resolve_accelerated_url("http://127.0.0.1:8080/local.bin", &mut h3, &s);
        assert!(!accel_local);
        let (_, accel_pub) =
            resolve_accelerated_url("https://cdn.overseas.io/model.gguf", &mut h3, &s);
        assert!(accel_pub);

        // 2. End-to-end 4-thread Range 206 download through a mock Cloudflare Worker
        let payload_len = 1024 * 1024;
        let payload: Vec<u8> = (0..payload_len)
            .map(|i| ((i * 19 + 7) & 0xFF) as u8)
            .collect();

        // Origin server (no Content-Disposition, so filename must be unwrapped from ?url=)
        let origin_data = Arc::new(payload.clone());
        let origin_app = Router::new()
            .route(
                "/downloads/release-v0.5.0.bin",
                get(|State(data): State<Arc<Vec<u8>>>, headers: HeaderMap| async move {
                    let total = data.len();
                    if let Some(rv) = headers.get(header::RANGE).and_then(|v| v.to_str().ok()) {
                        if let Some(spec) = rv.strip_prefix("bytes=") {
                            let mut parts = spec.split('-');
                            let start: usize = parts.next().unwrap_or("0").parse().unwrap_or(0);
                            let end: usize = parts
                                .next()
                                .filter(|s| !s.is_empty())
                                .and_then(|s| s.parse().ok())
                                .unwrap_or(total - 1)
                                .min(total - 1);
                            let slice = data[start..=end].to_vec();
                            let mut rh = HeaderMap::new();
                            rh.insert(header::ACCEPT_RANGES, "bytes".parse().unwrap());
                            rh.insert(
                                header::CONTENT_RANGE,
                                format!("bytes {start}-{end}/{total}").parse().unwrap(),
                            );
                            rh.insert(
                                header::CONTENT_LENGTH,
                                slice.len().to_string().parse().unwrap(),
                            );
                            return (StatusCode::PARTIAL_CONTENT, rh, Body::from(slice));
                        }
                    }
                    let mut rh = HeaderMap::new();
                    rh.insert(header::ACCEPT_RANGES, "bytes".parse().unwrap());
                    rh.insert(header::CONTENT_LENGTH, total.to_string().parse().unwrap());
                    (StatusCode::OK, rh, Body::from((*data).clone()))
                }),
            )
            .with_state(origin_data);

        let origin_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin_addr = origin_listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(origin_listener, origin_app).await.unwrap();
        });

        // Mock Cloudflare Worker enforcing X-PikRush-Token and streaming upstream Range responses
        let worker_hits = Arc::new(AtomicUsize::new(0));
        let worker_hits_state = worker_hits.clone();
        let worker_client = reqwest::Client::new();
        let worker_app = Router::new().route(
            "/",
            get(
                move |Query(q): Query<HashMap<String, String>>, headers: HeaderMap| {
                    let hits = worker_hits_state.clone();
                    let client = worker_client.clone();
                    async move {
                        let tok = headers
                            .get("x-pikrush-token")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("");
                        if tok != "supersecret" {
                            return (StatusCode::FORBIDDEN, HeaderMap::new(), Body::from("bad token"));
                        }
                        let Some(target) = q.get("url") else {
                            return (StatusCode::BAD_REQUEST, HeaderMap::new(), Body::from("no url"));
                        };
                        hits.fetch_add(1, Ordering::SeqCst);
                        let mut req = client.get(target);
                        if let Some(rng) = headers.get(header::RANGE) {
                            req = req.header(header::RANGE, rng.clone());
                        }
                        let upstream = req.send().await.unwrap();
                        let status = StatusCode::from_u16(upstream.status().as_u16()).unwrap();
                        let mut rh = HeaderMap::new();
                        for name in [
                            header::CONTENT_LENGTH,
                            header::CONTENT_RANGE,
                            header::ACCEPT_RANGES,
                        ] {
                            if let Some(val) = upstream.headers().get(&name) {
                                rh.insert(name, val.clone());
                            }
                        }
                        let bytes = upstream.bytes().await.unwrap();
                        (status, rh, Body::from(bytes))
                    }
                },
            ),
        );

        let worker_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let worker_addr = worker_listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(worker_listener, worker_app).await.unwrap();
        });

        let tmp = TempDir::new().unwrap();
        let mgr = DownloadManager::new(tmp.path().join("data")).await.unwrap();
        let mut settings = mgr.get_settings().await;
        settings.download_dir = tmp.path().join("dl").to_string_lossy().to_string();
        settings.cf_worker_url = format!("http://{worker_addr}");
        settings.cf_worker_token = "supersecret".to_string();
        settings.cf_worker_mode = "domains".to_string();
        settings.cf_worker_domains = "127.0.0.1".to_string();
        settings.http_threads = 4;
        mgr.update_settings(settings).await.unwrap();

        let snap = mgr.snapshot().await;
        assert!(snap.stats.cf_worker_active);

        let origin_url = format!("http://{origin_addr}/downloads/release-v0.5.0.bin");
        let created = mgr
            .add_tasks(AddTaskRequest {
                source: origin_url.clone(),
                save_dir: None,
                file_name: None,
                threads: Some(4),
                start_immediately: Some(true),
                headers: None,
                audio_url: None,
                quality: None,
                duplicate_policy: None,
                ..Default::default()
            })
            .await
            .unwrap();
        let task_id = created[0].id.clone();

        let mut completed = None;
        for _ in 0..100 {
            let t = mgr
                .list_tasks()
                .await
                .into_iter()
                .find(|x| x.id == task_id)
                .unwrap();
            if t.status == TaskStatus::Completed {
                completed = Some(t);
                break;
            }
            if t.status == TaskStatus::Error {
                panic!("CF accelerated task failed: {:?}", t.error_message);
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }

        let done = completed.expect("CF accelerated download did not finish");
        assert!(
            worker_hits.load(Ordering::SeqCst) >= 4,
            "expected >= 4 worker hits across 4 threads"
        );
        assert_eq!(done.name, "release-v0.5.0.bin");
        assert_eq!(
            done.source, origin_url,
            "original source URL must be preserved cleanly in UI/DB"
        );
        let saved = tokio::fs::read(done.file_path.unwrap()).await.unwrap();
        assert_eq!(saved, payload);

        mgr.shutdown().await;
    }

    #[tokio::test]
    async fn test_nvidia_unwrap_anti_403_recovery_and_updater_semver() {
        use crate::http_engine::{normalize_special_download_url, nvidia_mirror_fallback};
        use crate::updater::is_newer_version;
        use std::collections::HashMap;

        // 1. NVIDIA confirmation.php unwrapper & regional mirror fallback
        let wrapped = "https://www.nvidia.cn/content/DriverDownloads/confirmation.php?url=/Windows/621.47/621.47-desktop-win10-win11-64bit-international-nsd-dch-whql.exe&lang=cn&type=geforce";
        let unwrapped = normalize_special_download_url(wrapped);
        assert_eq!(
            unwrapped,
            "https://cn.download.nvidia.com/Windows/621.47/621.47-desktop-win10-win11-64bit-international-nsd-dch-whql.exe"
        );
        assert_eq!(
            nvidia_mirror_fallback(&unwrapped).as_deref(),
            Some("https://us.download.nvidia.com/Windows/621.47/621.47-desktop-win10-win11-64bit-international-nsd-dch-whql.exe")
        );

        // 2. Updater semver logic
        assert!(is_newer_version("0.6.0", "v0.6.1"));
        assert!(is_newer_version("0.6.0", "1.0.0"));
        assert!(!is_newer_version("0.6.0", "v0.6.0"));
        assert!(!is_newer_version("0.6.0", "0.5.9"));

        // 3. Anti-403 header-strip recovery + CF Worker 403 auto-bypass
        let payload: Vec<u8> = (0..512 * 1024).map(|i| ((i * 13 + 3) & 0xFF) as u8).collect();
        let data_state = Arc::new(payload.clone());

        // Strict origin returns 403 whenever cross-origin Cookie or Origin header is present!
        let origin_app = Router::new()
            .route(
                "/driver.exe",
                get(|State(data): State<Arc<Vec<u8>>>, headers: HeaderMap| async move {
                    if headers.contains_key(header::COOKIE) || headers.contains_key(header::ORIGIN) {
                        return (StatusCode::FORBIDDEN, HeaderMap::new(), Body::from("403 WAF"));
                    }
                    let total = data.len();
                    if let Some(rv) = headers.get(header::RANGE).and_then(|v| v.to_str().ok()) {
                        if let Some(spec) = rv.strip_prefix("bytes=") {
                            let mut parts = spec.split('-');
                            let start: usize = parts.next().unwrap_or("0").parse().unwrap_or(0);
                            let end: usize = parts
                                .next()
                                .filter(|s| !s.is_empty())
                                .and_then(|s| s.parse().ok())
                                .unwrap_or(total - 1)
                                .min(total - 1);
                            let slice = data[start..=end].to_vec();
                            let mut rh = HeaderMap::new();
                            rh.insert(header::ACCEPT_RANGES, "bytes".parse().unwrap());
                            rh.insert(
                                header::CONTENT_RANGE,
                                format!("bytes {start}-{end}/{total}").parse().unwrap(),
                            );
                            rh.insert(
                                header::CONTENT_LENGTH,
                                slice.len().to_string().parse().unwrap(),
                            );
                            return (StatusCode::PARTIAL_CONTENT, rh, Body::from(slice));
                        }
                    }
                    let mut rh = HeaderMap::new();
                    rh.insert(header::ACCEPT_RANGES, "bytes".parse().unwrap());
                    rh.insert(header::CONTENT_LENGTH, total.to_string().parse().unwrap());
                    (StatusCode::OK, rh, Body::from((*data).clone()))
                }),
            )
            .with_state(data_state);

        let origin_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin_addr = origin_listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(origin_listener, origin_app).await.unwrap();
        });

        // Broken CF Worker returning 403 to verify auto-bypass!
        let bad_worker_app = Router::new().route(
            "/",
            get(|| async { (StatusCode::FORBIDDEN, "worker 403") }),
        );
        let worker_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let worker_addr = worker_listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(worker_listener, bad_worker_app).await.unwrap();
        });

        let tmp = TempDir::new().unwrap();
        let mgr = DownloadManager::new(tmp.path().join("data")).await.unwrap();
        let mut settings = mgr.get_settings().await;
        settings.download_dir = tmp.path().join("dl").to_string_lossy().to_string();
        settings.cf_worker_url = format!("http://{worker_addr}");
        settings.cf_worker_mode = "domains".to_string();
        settings.cf_worker_domains = "127.0.0.1".to_string();
        mgr.update_settings(settings).await.unwrap();

        let mut toxic_headers = HashMap::new();
        toxic_headers.insert("Cookie".to_string(), "akamai_abck=bad_cross_origin".to_string());
        toxic_headers.insert("Origin".to_string(), "https://www.nvidia.cn".to_string());

        let created = mgr
            .add_tasks(AddTaskRequest {
                source: format!("http://{origin_addr}/driver.exe"),
                save_dir: None,
                file_name: None,
                threads: Some(4),
                start_immediately: Some(true),
                headers: Some(toxic_headers),
                audio_url: None,
                quality: None,
                duplicate_policy: None,
                ..Default::default()
            })
            .await
            .unwrap();
        let task_id = created[0].id.clone();

        let mut done = None;
        for _ in 0..100 {
            let t = mgr
                .list_tasks()
                .await
                .into_iter()
                .find(|x| x.id == task_id)
                .unwrap();
            if t.status == TaskStatus::Completed {
                done = Some(t);
                break;
            }
            if t.status == TaskStatus::Error {
                panic!("Anti-403 recovery failed: {:?}", t.error_message);
            }
            tokio::time::sleep(Duration::from_millis(80)).await;
        }

        let task = done.expect("download should auto-recover from CF 403 and toxic Cookie/Origin");
        let saved = tokio::fs::read(task.file_path.unwrap()).await.unwrap();
        assert_eq!(saved, payload);
        mgr.shutdown().await;
    }

    #[tokio::test]
    async fn test_dynamic_work_stealing_and_custom_cache_dir_resume() {
        use bytes::Bytes;
        use futures_util::stream;

        let payload_len = 6 * 1024 * 1024; // 6 MiB -> 1.5 MiB per initial segment on 4 threads
        let payload: Vec<u8> = (0..payload_len)
            .map(|i| ((i * 37 + 11) & 0xFF) as u8)
            .collect();
        let state = Arc::new(payload.clone());

        let app = Router::new()
            .route(
                "/steal.bin",
                get(|State(data): State<Arc<Vec<u8>>>, headers: HeaderMap| async move {
                    let total = data.len();
                    if let Some(rv) = headers.get(header::RANGE).and_then(|v| v.to_str().ok()) {
                        if let Some(spec) = rv.strip_prefix("bytes=") {
                            let mut parts = spec.split('-');
                            let start: usize = parts.next().unwrap_or("0").parse().unwrap_or(0);
                            let end: usize = parts
                                .next()
                                .filter(|s| !s.is_empty())
                                .and_then(|s| s.parse().ok())
                                .unwrap_or(total - 1)
                                .min(total - 1);
                            let slice = data[start..=end].to_vec();
                            let mut rh = HeaderMap::new();
                            rh.insert(header::ACCEPT_RANGES, "bytes".parse().unwrap());
                            rh.insert(
                                header::CONTENT_RANGE,
                                format!("bytes {start}-{end}/{total}").parse().unwrap(),
                            );
                            rh.insert(
                                header::CONTENT_LENGTH,
                                slice.len().to_string().parse().unwrap(),
                            );
                            // Throttle ONLY segment 0 (start == 0 and len > 1) so other 3 workers finish early and steal!
                            if start == 0 && slice.len() > 1 {
                                let slow_stream = stream::unfold((slice, 0usize), |(buf, pos)| async move {
                                    if pos >= buf.len() {
                                        return None;
                                    }
                                    tokio::time::sleep(Duration::from_millis(25)).await;
                                    let next = (pos + 64 * 1024).min(buf.len());
                                    let chunk = Bytes::copy_from_slice(&buf[pos..next]);
                                    Some((Ok::<Bytes, std::io::Error>(chunk), (buf, next)))
                                });
                                return (
                                    StatusCode::PARTIAL_CONTENT,
                                    rh,
                                    Body::from_stream(slow_stream),
                                );
                            }
                            return (StatusCode::PARTIAL_CONTENT, rh, Body::from(slice));
                        }
                    }
                    let mut rh = HeaderMap::new();
                    rh.insert(header::ACCEPT_RANGES, "bytes".parse().unwrap());
                    rh.insert(header::CONTENT_LENGTH, total.to_string().parse().unwrap());
                    (StatusCode::OK, rh, Body::from((*data).clone()))
                }),
            )
            .route(
                "/resumable.bin",
                get(|State(data): State<Arc<Vec<u8>>>, headers: HeaderMap| async move {
                    let total = data.len();
                    if let Some(rv) = headers.get(header::RANGE).and_then(|v| v.to_str().ok()) {
                        if let Some(spec) = rv.strip_prefix("bytes=") {
                            let mut parts = spec.split('-');
                            let start: usize = parts.next().unwrap_or("0").parse().unwrap_or(0);
                            let end: usize = parts
                                .next()
                                .filter(|s| !s.is_empty())
                                .and_then(|s| s.parse().ok())
                                .unwrap_or(total - 1)
                                .min(total - 1);
                            let slice = data[start..=end].to_vec();
                            let mut rh = HeaderMap::new();
                            rh.insert(header::ACCEPT_RANGES, "bytes".parse().unwrap());
                            rh.insert(
                                header::CONTENT_RANGE,
                                format!("bytes {start}-{end}/{total}").parse().unwrap(),
                            );
                            rh.insert(
                                header::CONTENT_LENGTH,
                                slice.len().to_string().parse().unwrap(),
                            );
                            if slice.len() > 1 {
                                let paced = stream::unfold((slice, 0usize), |(buf, pos)| async move {
                                    if pos >= buf.len() {
                                        return None;
                                    }
                                    tokio::time::sleep(Duration::from_millis(35)).await;
                                    let next = (pos + 64 * 1024).min(buf.len());
                                    let chunk = Bytes::copy_from_slice(&buf[pos..next]);
                                    Some((Ok::<Bytes, std::io::Error>(chunk), (buf, next)))
                                });
                                return (StatusCode::PARTIAL_CONTENT, rh, Body::from_stream(paced));
                            }
                            return (StatusCode::PARTIAL_CONTENT, rh, Body::from(slice));
                        }
                    }
                    let mut rh = HeaderMap::new();
                    rh.insert(header::ACCEPT_RANGES, "bytes".parse().unwrap());
                    rh.insert(header::CONTENT_LENGTH, total.to_string().parse().unwrap());
                    (StatusCode::OK, rh, Body::from((*data).clone()))
                }),
            )
            .with_state(state);

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        let tmp = TempDir::new().unwrap();
        let dl_dir = tmp.path().join("final_downloads");
        let cache_dir = tmp.path().join("custom_ssd_cache");
        let mgr = DownloadManager::new(tmp.path().join("data")).await.unwrap();
        let mut settings = mgr.get_settings().await;
        settings.download_dir = dl_dir.to_string_lossy().to_string();
        settings.cache_dir = cache_dir.to_string_lossy().to_string();
        settings.disk_cache_mb = 32;
        settings.http_threads = 4;
        mgr.update_settings(settings).await.unwrap();

        // Part A: Dynamic Work Stealing splits slow segment #0 across finished workers & moves from cache_dir -> dl_dir
        let created = mgr
            .add_tasks(AddTaskRequest {
                source: format!("http://{addr}/steal.bin"),
                save_dir: None,
                file_name: None,
                threads: Some(4),
                start_immediately: Some(true),
                headers: None,
                audio_url: None,
                quality: None,
                duplicate_policy: None,
                ..Default::default()
            })
            .await
            .unwrap();
        let steal_id = created[0].id.clone();

        let mut steal_done = None;
        for _ in 0..150 {
            let t = mgr
                .list_tasks()
                .await
                .into_iter()
                .find(|x| x.id == steal_id)
                .unwrap();
            if t.status == TaskStatus::Completed {
                steal_done = Some(t);
                break;
            }
            if t.status == TaskStatus::Error {
                panic!("work stealing task failed: {:?}", t.error_message);
            }
            tokio::time::sleep(Duration::from_millis(80)).await;
        }
        let steal_task = steal_done.expect("work stealing task did not complete");
        assert!(
            steal_task.segments.len() > 4,
            "expected dynamic work stealing to split slow segment 0 (> 4 segments, got {})",
            steal_task.segments.len()
        );
        assert!(steal_task.temp_path.is_none());
        let final_path = std::path::PathBuf::from(steal_task.file_path.unwrap());
        assert!(final_path.starts_with(&dl_dir));
        assert_eq!(tokio::fs::read(&final_path).await.unwrap(), payload);

        // Part B: Mid-flight Pause -> verify .pikrush.part lives in custom cache_dir -> Resume -> byte-exact completion
        let created2 = mgr
            .add_tasks(AddTaskRequest {
                source: format!("http://{addr}/resumable.bin"),
                save_dir: None,
                file_name: None,
                threads: Some(4),
                start_immediately: Some(true),
                headers: None,
                audio_url: None,
                quality: None,
                duplicate_policy: None,
                ..Default::default()
            })
            .await
            .unwrap();
        let resume_id = created2[0].id.clone();

        // Wait until some bytes have been downloaded into custom cache_dir, then pause
        let mut saw_progress = false;
        for _ in 0..100 {
            let t = mgr
                .list_tasks()
                .await
                .into_iter()
                .find(|x| x.id == resume_id)
                .unwrap();
            if t.status == TaskStatus::Downloading && t.downloaded_bytes >= 256 * 1024 {
                saw_progress = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
        assert!(saw_progress, "resumable task should make progress before pause");

        mgr.pause_task(&resume_id).await.unwrap();
        let mut paused_task = None;
        for _ in 0..80 {
            let t = mgr
                .list_tasks()
                .await
                .into_iter()
                .find(|x| x.id == resume_id)
                .unwrap();
            if t.status == TaskStatus::Paused && t.downloaded_bytes > 0 && t.temp_path.is_some() {
                paused_task = Some(t);
                break;
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
        let pt = paused_task.expect("task should enter paused state with saved temp_path");
        let part_in_cache = std::path::PathBuf::from(pt.temp_path.as_ref().unwrap());
        assert!(
            part_in_cache.starts_with(&cache_dir),
            "temp .pikrush.part must reside in custom cache_dir"
        );
        assert!(part_in_cache.exists(), "temp .pikrush.part must exist while paused");
        assert!(
            !dl_dir.join("resumable.bin.pikrush.part").exists(),
            "save_dir must not hold .pikrush.part when cache_dir is configured"
        );

        // Resume from exact byte checkpoint and verify byte-for-byte integrity!
        mgr.resume_task(&resume_id).await.unwrap();
        let mut resumed_done = None;
        for _ in 0..150 {
            let t = mgr
                .list_tasks()
                .await
                .into_iter()
                .find(|x| x.id == resume_id)
                .unwrap();
            if t.status == TaskStatus::Completed {
                resumed_done = Some(t);
                break;
            }
            if t.status == TaskStatus::Error {
                panic!("resumed task failed: {:?}", t.error_message);
            }
            tokio::time::sleep(Duration::from_millis(80)).await;
        }
        let rt = resumed_done.expect("resumed task did not complete");
        assert!(rt.temp_path.is_none());
        assert!(!part_in_cache.exists(), "cache file must be moved/cleaned after completion");
        let resumed_bytes = tokio::fs::read(rt.file_path.unwrap()).await.unwrap();
        assert_eq!(resumed_bytes, payload, "resumed file must match byte-for-byte");

        mgr.shutdown().await;
    }

    #[tokio::test]
    async fn test_duplicate_link_detection_and_policies() {
        use base64::Engine as _;
        use tokio::sync::RwLock;

        let v1 = vec![0xAAu8; 256 * 1024];
        let v2 = vec![0x55u8; 256 * 1024];
        let payload_store = Arc::new(RwLock::new(v1.clone()));

        let app = Router::new()
            .route(
                "/pkg.zip",
                get(|State(store): State<Arc<RwLock<Vec<u8>>>>, headers: HeaderMap| async move {
                    let data = store.read().await.clone();
                    let total = data.len();
                    if let Some(rv) = headers.get(header::RANGE).and_then(|v| v.to_str().ok()) {
                        if let Some(spec) = rv.strip_prefix("bytes=") {
                            let mut parts = spec.split('-');
                            let start: usize = parts.next().unwrap_or("0").parse().unwrap_or(0);
                            let end: usize = parts
                                .next()
                                .filter(|s| !s.is_empty())
                                .and_then(|s| s.parse().ok())
                                .unwrap_or(total - 1)
                                .min(total - 1);
                            let slice = data[start..=end].to_vec();
                            let mut rh = HeaderMap::new();
                            rh.insert(header::ACCEPT_RANGES, "bytes".parse().unwrap());
                            rh.insert(
                                header::CONTENT_RANGE,
                                format!("bytes {start}-{end}/{total}").parse().unwrap(),
                            );
                            rh.insert(
                                header::CONTENT_LENGTH,
                                slice.len().to_string().parse().unwrap(),
                            );
                            return (StatusCode::PARTIAL_CONTENT, rh, Body::from(slice));
                        }
                    }
                    let mut rh = HeaderMap::new();
                    rh.insert(header::ACCEPT_RANGES, "bytes".parse().unwrap());
                    rh.insert(header::CONTENT_LENGTH, total.to_string().parse().unwrap());
                    (StatusCode::OK, rh, Body::from(data))
                }),
            )
            .with_state(payload_store.clone());

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        let tmp = TempDir::new().unwrap();
        let dl_dir = tmp.path().join("dl");
        let mgr = DownloadManager::new(tmp.path().join("data")).await.unwrap();
        let mut settings = mgr.get_settings().await;
        settings.download_dir = dl_dir.to_string_lossy().to_string();
        mgr.update_settings(settings).await.unwrap();

        let url = format!("http://{addr}/pkg.zip");
        let first = mgr
            .add_tasks(AddTaskRequest {
                source: url.clone(),
                save_dir: None,
                file_name: None,
                threads: Some(2),
                start_immediately: Some(true),
                headers: None,
                audio_url: None,
                quality: None,
                duplicate_policy: None,
                ..Default::default()
            })
            .await
            .unwrap();
        let first_id = first[0].id.clone();

        for _ in 0..100 {
            let t = mgr
                .list_tasks()
                .await
                .into_iter()
                .find(|x| x.id == first_id)
                .unwrap();
            if t.status == TaskStatus::Completed {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(tokio::fs::read(dl_dir.join("pkg.zip")).await.unwrap(), v1);

        // 1. Direct & thunder:// duplicate detection
        let dups = mgr.find_duplicates(&url).await;
        assert_eq!(dups.len(), 1);
        assert_eq!(dups[0].existing_task_id, first_id);
        assert_eq!(dups[0].existing_status, TaskStatus::Completed);

        let thunder = format!(
            "thunder://{}",
            base64::engine::general_purpose::STANDARD.encode(format!("AA{url}ZZ"))
        );
        assert_eq!(mgr.find_duplicates(&thunder).await.len(), 1);

        // 2. Skip policy creates 0 tasks
        let skipped = mgr
            .add_tasks(AddTaskRequest {
                source: url.clone(),
                save_dir: None,
                file_name: None,
                threads: Some(2),
                start_immediately: Some(true),
                headers: None,
                audio_url: None,
                quality: None,
                duplicate_policy: Some(DuplicatePolicy::Skip),
                ..Default::default()
            })
            .await
            .unwrap();
        assert!(skipped.is_empty());
        assert_eq!(mgr.list_tasks().await.len(), 1);

        // 3. Overwrite policy removes old task & file and re-downloads updated v2 into pkg.zip
        *payload_store.write().await = v2.clone();
        let overwritten = mgr
            .add_tasks(AddTaskRequest {
                source: url.clone(),
                save_dir: None,
                file_name: None,
                threads: Some(2),
                start_immediately: Some(true),
                headers: None,
                audio_url: None,
                quality: None,
                duplicate_policy: Some(DuplicatePolicy::Overwrite),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(overwritten.len(), 1);
        let ow_id = overwritten[0].id.clone();
        for _ in 0..100 {
            let t = mgr
                .list_tasks()
                .await
                .into_iter()
                .find(|x| x.id == ow_id)
                .unwrap();
            if t.status == TaskStatus::Completed {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(mgr.list_tasks().await.len(), 1);
        assert_eq!(tokio::fs::read(dl_dir.join("pkg.zip")).await.unwrap(), v2);

        // 4. Rename policy saves a separate copy pkg (1).zip
        let renamed = mgr
            .add_tasks(AddTaskRequest {
                source: url.clone(),
                save_dir: None,
                file_name: None,
                threads: Some(2),
                start_immediately: Some(true),
                headers: None,
                audio_url: None,
                quality: None,
                duplicate_policy: Some(DuplicatePolicy::Rename),
                ..Default::default()
            })
            .await
            .unwrap();
        let ren_id = renamed[0].id.clone();
        for _ in 0..100 {
            let t = mgr
                .list_tasks()
                .await
                .into_iter()
                .find(|x| x.id == ren_id)
                .unwrap();
            if t.status == TaskStatus::Completed {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(mgr.list_tasks().await.len(), 2);
        assert!(dl_dir.join("pkg (1).zip").exists());

        // 5. Magnet info_hash duplicate match across bare uppercase 40-char hash
        let mag_created = mgr
            .add_tasks(AddTaskRequest {
                source: "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567&dn=Demo"
                    .to_string(),
                save_dir: None,
                file_name: None,
                threads: None,
                start_immediately: Some(false),
                headers: None,
                audio_url: None,
                quality: None,
                duplicate_policy: None,
                ..Default::default()
            })
            .await
            .unwrap();
        let mag_dups = mgr
            .find_duplicates("0123456789ABCDEF0123456789ABCDEF01234567")
            .await;
        assert_eq!(mag_dups.len(), 1);
        assert_eq!(mag_dups[0].existing_task_id, mag_created[0].id);

        // 6. ResumeExisting wakes paused task instead of duplicating
        let paused_url = format!("http://{addr}/pkg.zip?case=resume");
        let paused_task = mgr
            .add_tasks(AddTaskRequest {
                source: paused_url.clone(),
                save_dir: None,
                file_name: Some("paused_resume.zip".to_string()),
                threads: Some(2),
                start_immediately: Some(false),
                headers: None,
                audio_url: None,
                quality: None,
                duplicate_policy: None,
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(paused_task[0].status, TaskStatus::Paused);
        let resumed_list = mgr
            .add_tasks(AddTaskRequest {
                source: paused_url,
                save_dir: None,
                file_name: None,
                threads: Some(2),
                start_immediately: Some(true),
                headers: None,
                audio_url: None,
                quality: None,
                duplicate_policy: Some(DuplicatePolicy::ResumeExisting),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(resumed_list.len(), 1);
        assert_eq!(resumed_list[0].id, paused_task[0].id);
        for _ in 0..100 {
            let t = mgr
                .list_tasks()
                .await
                .into_iter()
                .find(|x| x.id == paused_task[0].id)
                .unwrap();
            if t.status == TaskStatus::Completed {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(dl_dir.join("paused_resume.zip").exists());

        mgr.shutdown().await;
    }

    #[tokio::test]
    async fn test_cross_origin_301_preserves_custom_referer_for_nvidia_cdn() {
        use std::collections::HashMap;

        // Simulate NVIDIA China CDN behavior:
        // Host A (cn.download.nvidia.com) -> 301 Moved Permanently -> Host B (cn.download.nvidia.cn, Zen/6.1)
        // Host B returns 403 unless Referer is EXACTLY "https://www.nvidia.cn/"
        // (fails if reqwest auto-referer overwrote Referer to Host A's URL!).
        let payload: Vec<u8> = (0..512 * 1024).map(|i| ((i * 23 + 9) & 0xFF) as u8).collect();
        let data_state = Arc::new(payload.clone());

        let host_b_app = Router::new()
            .route(
                "/Windows/621.47/driver.exe",
                get(|State(data): State<Arc<Vec<u8>>>, headers: HeaderMap| async move {
                    let ref_val = headers
                        .get(header::REFERER)
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("");
                    if ref_val != "https://www.nvidia.cn/" {
                        return (
                            StatusCode::FORBIDDEN,
                            HeaderMap::new(),
                            Body::from(format!("403 Zen/6.1 bad referer: {ref_val}")),
                        );
                    }
                    let total = data.len();
                    if let Some(rv) = headers.get(header::RANGE).and_then(|v| v.to_str().ok()) {
                        if let Some(spec) = rv.strip_prefix("bytes=") {
                            let mut parts = spec.split('-');
                            let start: usize = parts.next().unwrap_or("0").parse().unwrap_or(0);
                            let end: usize = parts
                                .next()
                                .filter(|s| !s.is_empty())
                                .and_then(|s| s.parse().ok())
                                .unwrap_or(total - 1)
                                .min(total - 1);
                            let slice = data[start..=end].to_vec();
                            let mut rh = HeaderMap::new();
                            rh.insert(header::ACCEPT_RANGES, "bytes".parse().unwrap());
                            rh.insert(
                                header::CONTENT_RANGE,
                                format!("bytes {start}-{end}/{total}").parse().unwrap(),
                            );
                            rh.insert(
                                header::CONTENT_LENGTH,
                                slice.len().to_string().parse().unwrap(),
                            );
                            return (StatusCode::PARTIAL_CONTENT, rh, Body::from(slice));
                        }
                    }
                    let mut rh = HeaderMap::new();
                    rh.insert(header::ACCEPT_RANGES, "bytes".parse().unwrap());
                    rh.insert(header::CONTENT_LENGTH, total.to_string().parse().unwrap());
                    (StatusCode::OK, rh, Body::from((*data).clone()))
                }),
            )
            .with_state(data_state);

        let listener_b = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr_b = listener_b.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener_b, host_b_app).await.unwrap();
        });

        let redirect_target = format!("http://{addr_b}/Windows/621.47/driver.exe");
        let host_a_app = Router::new().route(
            "/Windows/621.47/driver.exe",
            get(move || {
                let loc = redirect_target.clone();
                async move {
                    let mut rh = HeaderMap::new();
                    rh.insert(header::LOCATION, loc.parse().unwrap());
                    (StatusCode::MOVED_PERMANENTLY, rh, Body::empty())
                }
            }),
        );

        let listener_a = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr_a = listener_a.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener_a, host_a_app).await.unwrap();
        });

        let tmp = TempDir::new().unwrap();
        let dl_dir = tmp.path().join("dl");
        let mgr = DownloadManager::new(tmp.path().join("data")).await.unwrap();
        let mut settings = mgr.get_settings().await;
        settings.download_dir = dl_dir.to_string_lossy().to_string();
        mgr.update_settings(settings).await.unwrap();

        let mut hdrs = HashMap::new();
        hdrs.insert("Referer".to_string(), "https://www.nvidia.cn/".to_string());

        let created = mgr
            .add_tasks(AddTaskRequest {
                source: format!("http://{addr_a}/Windows/621.47/driver.exe"),
                save_dir: None,
                file_name: None,
                threads: Some(4),
                start_immediately: Some(true),
                headers: Some(hdrs),
                audio_url: None,
                quality: None,
                duplicate_policy: None,
                ..Default::default()
            })
            .await
            .unwrap();
        let task_id = created[0].id.clone();

        let mut done = None;
        for _ in 0..100 {
            let t = mgr
                .list_tasks()
                .await
                .into_iter()
                .find(|x| x.id == task_id)
                .unwrap();
            if t.status == TaskStatus::Completed {
                done = Some(t);
                break;
            }
            if t.status == TaskStatus::Error {
                panic!("301 Referer test failed: {:?}", t.error_message);
            }
            tokio::time::sleep(Duration::from_millis(60)).await;
        }

        let task = done.expect("cross-origin 301 redirect must keep Referer: https://www.nvidia.cn/");
        assert!(task.supports_range);
        let saved = tokio::fs::read(task.file_path.unwrap()).await.unwrap();
        assert_eq!(saved, payload);

        // Also verify mirror failover chain prioritizes cn.download.nvidia.cn before overseas mirrors
        let mirrors = crate::http_engine::nvidia_mirror_candidates(
            "https://cn.download.nvidia.com/Windows/621.47/621.47-desktop-win10-win11-64bit-international-nsd-dch-whql.exe",
        );
        assert_eq!(mirrors.len(), 3);
        assert!(mirrors[0].starts_with("https://cn.download.nvidia.cn/"));
        assert!(mirrors[1].starts_with("https://us.download.nvidia.com/"));
        assert!(mirrors[2].starts_with("https://uk.download.nvidia.com/"));

        mgr.shutdown().await;
    }

    #[test]
    fn test_ytdlp_url_classification_and_clipboard_detection() {
        let (kind, url, name) =
            classify_source("https://www.youtube.com/watch?v=EzkGu3vecdk&t=42s").unwrap();
        assert_eq!(kind, TaskKind::YtDlp);
        assert_eq!(url, "https://www.youtube.com/watch?v=EzkGu3vecdk");
        assert_eq!(name, "YouTube_EzkGu3vecdk.mp4");

        let (kind, url, _) = classify_source("https://youtu.be/EzkGu3vecdk?si=abc123").unwrap();
        assert_eq!(kind, TaskKind::YtDlp);
        assert_eq!(url, "https://www.youtube.com/watch?v=EzkGu3vecdk");

        let (kind, url, _) =
            classify_source("https://www.youtube.com/shorts/dQw4w9WgXcQ?feature=share").unwrap();
        assert_eq!(kind, TaskKind::YtDlp);
        assert_eq!(url, "https://www.youtube.com/watch?v=dQw4w9WgXcQ");

        let (kind, url, _) = classify_source("https://m.youtube.com/live/liveStream11").unwrap();
        assert_eq!(kind, TaskKind::YtDlp);
        assert_eq!(url, "https://www.youtube.com/watch?v=liveStream11");

        // Regular YouTube homepage / search pages must NOT be treated as downloadable videos
        assert!(!crate::ytdlp_engine::is_ytdlp_url("https://www.youtube.com/"));
        assert!(!crate::ytdlp_engine::is_ytdlp_url(
            "https://www.youtube.com/results?search_query=rust"
        ));

        let clip = extract_clipboard_download_links(
            "https://www.youtube.com/\nhttps://www.youtube.com/watch?v=EzkGu3vecdk\nhttps://youtu.be/dQw4w9WgXcQ",
        );
        assert_eq!(clip.len(), 2);
        assert!(clip[0].contains("EzkGu3vecdk"));
        assert!(clip[1].contains("dQw4w9WgXcQ"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn test_ytdlp_engine_mock_download_progress_quality_and_cache_dir() {
        use std::collections::HashMap;
        use std::os::unix::fs::PermissionsExt;

        let tmp = TempDir::new().unwrap();
        let data_dir = tmp.path().join("data");
        let bin_dir = data_dir.join("bin");
        let dl_dir = tmp.path().join("downloads");
        let cache_dir = tmp.path().join("ssd-cache");
        let args_log = tmp.path().join("ytdlp_args.txt");
        tokio::fs::create_dir_all(&bin_dir).await.unwrap();

        // Provide mock ffmpeg so yt-dlp engine exercises 1080p muxing + --ffmpeg-location path
        let mock_ffmpeg = bin_dir.join("ffmpeg");
        tokio::fs::write(&mock_ffmpeg, "#!/bin/sh\nexit 0\n").await.unwrap();
        std::fs::set_permissions(&mock_ffmpeg, std::fs::Permissions::from_mode(0o755)).unwrap();

        // Provide mock yt-dlp executable that logs args, streams PIKRUSH_PROG, writes output .mp4, and prints PIKRUSH_FINAL
        let mock_ytdlp = bin_dir.join("yt-dlp");
        let script = format!(
            r#"#!/bin/sh
printf '%s\n' "$@" > "{args_log}"
HOME_DIR=""
PREV=""
for arg in "$@"; do
  if [ "$PREV" = "-P" ]; then
    case "$arg" in
      home:*) HOME_DIR="${{arg#home:}}" ;;
    esac
  fi
  PREV="$arg"
done
mkdir -p "$HOME_DIR"
OUT="$HOME_DIR/Test YouTube Video [EzkGu3vecdk].mp4"
echo "PIKRUSH_PROG|524288|1048576|1048576|4194304|1"
sleep 0.1
printf 'MOCK_YOUTUBE_MP4_PAYLOAD_1080P' > "$OUT"
echo "PIKRUSH_PROG|1048576|1048576|1048576|4194304|0"
echo "[Merger] Merging formats into \"$OUT\""
echo "PIKRUSH_FINAL|$OUT"
exit 0
"#,
            args_log = args_log.display()
        );
        tokio::fs::write(&mock_ytdlp, script).await.unwrap();
        std::fs::set_permissions(&mock_ytdlp, std::fs::Permissions::from_mode(0o755)).unwrap();

        let mgr = DownloadManager::new(data_dir).await.unwrap();
        let mut settings = mgr.get_settings().await;
        settings.download_dir = dl_dir.to_string_lossy().to_string();
        settings.cache_dir = cache_dir.to_string_lossy().to_string();
        mgr.update_settings(settings).await.unwrap();

        let mut hdrs = HashMap::new();
        hdrs.insert(
            "Cookie".to_string(),
            "__Secure-1PSID=mock_1psid_value; HSID=mock_hsid; SSID=mock_ssid; SAPISID=mock_sapi_value".to_string(),
        );

        let created = mgr
            .add_tasks(AddTaskRequest {
                source: "https://www.youtube.com/watch?v=EzkGu3vecdk&t=10s".to_string(),
                save_dir: None,
                file_name: Some("Test YouTube Video.mp4".to_string()),
                threads: None,
                start_immediately: Some(true),
                headers: Some(hdrs),
                audio_url: None,
                quality: Some("1080p".to_string()),
                duplicate_policy: None,
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(created.len(), 1);
        assert_eq!(created[0].kind, TaskKind::YtDlp);
        assert_eq!(created[0].quality.as_deref(), Some("1080p"));
        let task_id = created[0].id.clone();

        let mut completed = None;
        for _ in 0..100 {
            let t = mgr
                .list_tasks()
                .await
                .into_iter()
                .find(|x| x.id == task_id)
                .unwrap();
            if t.status == TaskStatus::Completed {
                completed = Some(t);
                break;
            }
            if t.status == TaskStatus::Error {
                panic!("yt-dlp mock task failed: {:?}", t.error_message);
            }
            tokio::time::sleep(Duration::from_millis(60)).await;
        }

        let done = completed.expect("mock yt-dlp task should complete");
        assert_eq!(done.progress, 100.0);
        let fp = done.file_path.expect("completed task must have file_path");
        let content = tokio::fs::read(&fp).await.unwrap();
        assert_eq!(content, b"MOCK_YOUTUBE_MP4_PAYLOAD_1080P");

        // Verify CLI flags passed to yt-dlp
        let logged = tokio::fs::read_to_string(&args_log).await.unwrap();
        assert!(logged.contains("--continue"));
        assert!(logged.contains("height<=1080"));
        assert!(logged.contains("--merge-output-format"));
        assert!(logged.contains(&format!("home:{}", dl_dir.display())));
        assert!(logged.contains(&format!("temp:{}", cache_dir.display())));
        assert!(logged.contains("--ffmpeg-location"));
        assert!(logged.contains("--cookies"));
        assert!(logged.contains("https://www.youtube.com/watch?v=EzkGu3vecdk"));

        // Verify temporary cookies file was securely cleaned up on drop
        let cookie_line = logged
            .lines()
            .skip_while(|l| *l != "--cookies")
            .nth(1)
            .unwrap();
        assert!(
            !std::path::Path::new(cookie_line).exists(),
            "temporary YouTube cookies file must be removed after yt-dlp exits"
        );

        // Verify short youtu.be URL is detected as duplicate of canonical watch URL
        let dups = mgr.find_duplicates("https://youtu.be/EzkGu3vecdk?si=xyz").await;
        assert_eq!(dups.len(), 1);
        assert_eq!(dups[0].existing_task_id, task_id);

        mgr.shutdown().await;
    }

    #[tokio::test]
    async fn test_parallel_http1_opens_multiple_independent_tcp_sockets() {
        use axum::extract::ConnectInfo;
        use std::collections::HashSet;
        use std::net::SocketAddr;
        use std::sync::Mutex;

        // 4 MiB deterministic payload with tiny per-request delay so all 8 workers overlap on distinct TCP ports
        let payload_len = 4 * 1024 * 1024;
        let payload: Vec<u8> = (0..payload_len).map(|i| ((i * 19 + 5) & 0xFF) as u8).collect();
        let seen_peer_ports: Arc<Mutex<HashSet<u16>>> = Arc::new(Mutex::new(HashSet::new()));
        let seen_http_versions: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));

        let state_data = Arc::new(payload.clone());
        let ports_clone = seen_peer_ports.clone();
        let vers_clone = seen_http_versions.clone();

        let app = Router::new().route(
            "/fusion-test.zip",
            get(move |ConnectInfo(peer): ConnectInfo<SocketAddr>, version: axum::http::Version, headers: HeaderMap| {
                let data = state_data.clone();
                let ports = ports_clone.clone();
                let vers = vers_clone.clone();
                async move {
                    ports.lock().unwrap().insert(peer.port());
                    vers.lock().unwrap().push(format!("{version:?}"));

                    // Brief 80ms pacing on range requests so concurrent TCP sockets genuinely overlap
                    if headers.contains_key(header::RANGE) {
                        tokio::time::sleep(Duration::from_millis(80)).await;
                    }
                    serve_range_file(State(data), headers).await
                }
            }),
        );

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
            .unwrap();
        });

        let tmp = TempDir::new().unwrap();
        let dl_dir = tmp.path().join("dl");
        let mgr = DownloadManager::new(tmp.path().join("data")).await.unwrap();
        let mut settings = mgr.get_settings().await;
        settings.download_dir = dl_dir.to_string_lossy().to_string();
        mgr.update_settings(settings).await.unwrap();

        let created = mgr
            .add_tasks(AddTaskRequest {
                source: format!("http://{addr}/fusion-test.zip"),
                save_dir: None,
                file_name: None,
                threads: Some(8),
                start_immediately: Some(true),
                headers: None,
                audio_url: None,
                quality: None,
                duplicate_policy: None,
                ..Default::default()
            })
            .await
            .unwrap();
        let task_id = created[0].id.clone();

        let mut completed = None;
        for _ in 0..100 {
            let t = mgr
                .list_tasks()
                .await
                .into_iter()
                .find(|x| x.id == task_id)
                .unwrap();
            if t.status == TaskStatus::Completed {
                completed = Some(t);
                break;
            }
            if t.status == TaskStatus::Error {
                panic!("parallel HTTP/1.1 test failed: {:?}", t.error_message);
            }
            tokio::time::sleep(Duration::from_millis(60)).await;
        }

        let done = completed.expect("parallel HTTP/1.1 download should complete");
        let saved = tokio::fs::read(done.file_path.unwrap()).await.unwrap();
        assert_eq!(saved, payload);

        // Must have opened multiple independent TCP sockets (NOT collapsed onto 1 HTTP/2 socket!)
        let unique_sockets = seen_peer_ports.lock().unwrap().len();
        assert!(
            unique_sockets >= 4,
            "expected >= 4 independent parallel TCP sockets for 8 threads, got only {unique_sockets}"
        );
        let versions = seen_http_versions.lock().unwrap();
        assert!(
            versions.iter().all(|v| v == "HTTP/1.1"),
            "parallel range download must use HTTP/1.1 independent sockets, got: {versions:?}"
        );

        mgr.shutdown().await;
    }

    #[tokio::test]
    async fn test_lanzou_fn_filename_and_single_rtt_probe() {
        use crate::http_engine::{build_parallel_download_client, filename_from_url, probe_http_target};
        use crate::manager::extract_clipboard_download_links;
        use axum::routing::head;
        use std::collections::HashMap;
        use std::sync::atomic::{AtomicUsize, Ordering};

        // 1. Lanzou ?fn= query filename extraction (real Chinese URL-encoded filename)
        let lanzou_cdn = "https://exe2.webgetstore.com/dl/d8e7a804f28f32fe03d9a1c22ba0ad62.exe?fn=%E5%BE%AE%E8%BD%AF%E5%B8%B8%E7%94%A8%E8%BF%90%E8%A1%8C%E5%BA%93%E5%90%88%E9%9B%86%202026.11.10.exe&t=12345";
        assert_eq!(
            filename_from_url(lanzou_cdn).as_deref(),
            Some("微软常用运行库合集 2026.11.10.exe")
        );

        // 2. Clipboard matcher ignores HTML redirect gateway (developer4.lanrar.com/file/?...)
        //    and DOES detect the real binary CDN URL (exe2.webgetstore.com/...exe?fn=...)!
        assert!(
            extract_clipboard_download_links("https://developer4.lanrar.com/file/?AGZSE123456")
                .is_empty(),
            "Lanzou HTML redirect gateway must NOT be treated as a direct binary download"
        );
        let links = extract_clipboard_download_links(lanzou_cdn);
        assert_eq!(links, vec![lanzou_cdn]);

        // 3. Single-RTT HTTP probe: MUST issue ZERO HEAD requests and complete in exactly 1 GET Range=0-0!
        //    AND /fake-jump must be REJECTED when server returns 2.65 KB text/html for an .exe file!
        let head_hits = Arc::new(AtomicUsize::new(0));
        let get_hits = Arc::new(AtomicUsize::new(0));
        let payload = Arc::new(vec![0x5Au8; 64 * 1024]);

        let hh = head_hits.clone();
        let gh = get_hits.clone();
        let data = payload.clone();
        let app = Router::new()
            .route(
                "/runtime.exe",
                head(move || {
                    let hh = hh.clone();
                    async move {
                        hh.fetch_add(1, Ordering::SeqCst);
                        StatusCode::METHOD_NOT_ALLOWED
                    }
                })
                .get(move |headers: HeaderMap| {
                    let gh = gh.clone();
                    let data = data.clone();
                    async move {
                        gh.fetch_add(1, Ordering::SeqCst);
                        let total = data.len();
                        if let Some(rv) = headers.get(header::RANGE).and_then(|v| v.to_str().ok()) {
                            if let Some(spec) = rv.strip_prefix("bytes=") {
                                let mut parts = spec.split('-');
                                let start: usize = parts.next().unwrap_or("0").parse().unwrap_or(0);
                                let end: usize = parts
                                    .next()
                                    .filter(|s| !s.is_empty())
                                    .and_then(|s| s.parse().ok())
                                    .unwrap_or(total - 1)
                                    .min(total - 1);
                                let slice = data[start..=end].to_vec();
                                let mut rh = HeaderMap::new();
                                rh.insert(header::ACCEPT_RANGES, "bytes".parse().unwrap());
                                rh.insert(
                                    header::CONTENT_RANGE,
                                    format!("bytes {start}-{end}/{total}").parse().unwrap(),
                                );
                                rh.insert(
                                    header::CONTENT_LENGTH,
                                    slice.len().to_string().parse().unwrap(),
                                );
                                return (StatusCode::PARTIAL_CONTENT, rh, Body::from(slice));
                            }
                        }
                        let mut rh = HeaderMap::new();
                        rh.insert(header::ACCEPT_RANGES, "bytes".parse().unwrap());
                        rh.insert(header::CONTENT_LENGTH, total.to_string().parse().unwrap());
                        (StatusCode::OK, rh, Body::from((*data).clone()))
                    }
                }),
            )
            .route(
                "/file/",
                get(|| async {
                    let mut rh = HeaderMap::new();
                    rh.insert(header::CONTENT_TYPE, "text/html; charset=utf-8".parse().unwrap());
                    let html = "<html><body>acw js jump</body></html>".repeat(70);
                    (StatusCode::OK, rh, Body::from(html))
                }),
            );

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        let client = build_parallel_download_client("PikRush-Test/0.6.5", None).unwrap();
        let url = format!(
            "http://{addr}/runtime.exe?fn=%E5%BE%AE%E8%BD%AF%E5%B8%B8%E7%94%A8%E8%BF%90%E8%A1%8C%E5%BA%93.exe"
        );
        let probe = probe_http_target(&client, &url, None, &HashMap::new())
            .await
            .expect("single-RTT probe should succeed");

        assert_eq!(head_hits.load(Ordering::SeqCst), 0, "probe must NOT waste an RTT on HEAD");
        assert_eq!(get_hits.load(Ordering::SeqCst), 1, "probe must complete in 1 single GET RTT");
        assert_eq!(probe.total_bytes, 64 * 1024);
        assert!(probe.supports_range);
        assert_eq!(probe.file_name, "微软常用运行库.exe");

        // 4. HTML-instead-of-binary guard: MUST reject text/html jump page when expecting .exe!
        let html_jump_url = format!("http://{addr}/file/?AGZSE123");
        let html_err = probe_http_target(
            &client,
            &html_jump_url,
            Some("微软常用运行库合集 2026.11.10.exe"),
            &HashMap::new(),
        )
        .await
        .expect_err("probe must refuse to save a text/html jump page as .exe");
        assert!(
            html_err.to_string().contains("非真实文件直链"),
            "unexpected html guard error: {html_err}"
        );
    }

    #[tokio::test]
    async fn test_ytdlp_cookie_hygiene_gbk_lossy_and_bot_gate_recovery() {
        use crate::http_engine::LiveSegmentProgress;
        use crate::ytdlp_engine::{
            friendly_ytdlp_error, has_complete_youtube_auth_cookies, run_ytdlp_download,
            YtDlpRunOutcome,
        };
        use std::collections::HashMap;
        use tokio::sync::watch;

        // 1. Cookie hygiene: reject partial non-HttpOnly document.cookie, accept full HttpOnly cookies
        assert!(
            !has_complete_youtube_auth_cookies("SAPISID=abc; SID=def; PREF=tz=Asia.Shanghai"),
            "partial Tampermonkey document.cookie must NOT be treated as complete YouTube auth"
        );
        assert!(has_complete_youtube_auth_cookies(
            "SAPISID=abc; __Secure-1PSID=xyz; HSID=111"
        ));
        assert!(has_complete_youtube_auth_cookies("HSID=111; SSID=222"));

        // 2. Friendly error handles curly apostrophe U+2019 and "No title found in player responses"
        let msg = friendly_ytdlp_error(
            &[
                "WARNING: [youtube] No title found in player responses; falling back to title from initial data.".into(),
                "ERROR: [youtube] EzkGu3vecdk: Sign in to confirm you\u{2019}re not a bot.".into(),
            ],
            Some(1),
        );
        assert!(msg.contains("人机验证"), "unexpected error message: {msg}");

        // 3. End-to-end mock yt-dlp:
        //    - Asserts partial Tampermonkey cookies are NEVER passed via --cookies
        //    - Attempt 1 emits raw GBK invalid-UTF-8 bytes (0xa1 0xaf for ’) on stderr and fails with code 1
        //    - Verifies lossy reader survives non-UTF-8 bytes AND auto-recovers on Stage 2 (android_vr/tv_simply/ios)!
        let tmp = TempDir::new().unwrap();
        let data_dir = tmp.path().join("data");
        let bin_dir = data_dir.join("bin");
        let save_dir = tmp.path().join("dl");
        std::fs::create_dir_all(&bin_dir).unwrap();
        std::fs::create_dir_all(&save_dir).unwrap();

        let mock_ytdlp = bin_dir.join("yt-dlp");
        let mock_deno = bin_dir.join("deno");
        let mock_ffmpeg = bin_dir.join("ffmpeg");
        std::fs::write(&mock_deno, "#!/bin/sh\nexit 0\n").unwrap();
        std::fs::write(&mock_ffmpeg, "#!/bin/sh\nexit 0\n").unwrap();

        let script = r#"#!/usr/bin/env python3
import os, sys

args = sys.argv[1:]
# Must NEVER receive --cookies from partial non-HttpOnly document.cookie
if "--cookies" in args:
    sys.stderr.write("ERROR: poisoned partial cookies were passed!\n")
    sys.exit(99)

# Must force UTF-8 env
assert os.environ.get("PYTHONUTF8") == "1", "PYTHONUTF8 must be 1"

has_fallback_clients = any("player_client=android_vr" in a for a in args)
if not has_fallback_clients:
    # Simulate Chinese Windows GBK invalid UTF-8 bytes (0xa1 0xaf for curly apostrophe ’)
    sys.stderr.buffer.write(
        b"WARNING: [youtube] No title found in player responses; falling back to title from initial data.\n"
        b"ERROR: [youtube] EzkGu3vecdk: Sign in to confirm you\xa1\xafre not a bot.\n"
    )
    sys.stderr.buffer.flush()
    sys.exit(1)

# Stage 2 succeeds and writes a real Chinese-named output file!
home_dir = "."
for i, a in enumerate(args):
    if a == "-P" and i + 1 < len(args) and args[i + 1].startswith("home:"):
        home_dir = args[i + 1][len("home:"):]

out_file = os.path.join(home_dir, "MiniMax H3 测试视频 [EzkGu3vecdk].mp4")
with open(out_file, "wb") as f:
    f.write(b"FAKE_MP4_DATA_OK" * 1024)

print("PIKRUSH_PROG|16384|16384|16384|1048576|0", flush=True)
print(f"PIKRUSH_FINAL|{out_file}", flush=True)
"#;
        std::fs::write(&mock_ytdlp, script).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for p in [&mock_ytdlp, &mock_deno, &mock_ffmpeg] {
                let mut perms = std::fs::metadata(p).unwrap().permissions();
                perms.set_mode(0o755);
                std::fs::set_permissions(p, perms).unwrap();
            }
        }

        let mut partial_headers = HashMap::new();
        partial_headers.insert(
            "Cookie".to_string(),
            "SAPISID=partial_js_only; SID=partial_js_only".to_string(),
        );
        let mut settings = EngineSettings::default();
        settings.download_dir = save_dir.to_string_lossy().to_string();
        settings.youtube_cookies_browser = "none".to_string();

        let progress = Arc::new(LiveSegmentProgress::new(Vec::new(), 0));
        let (_tx, rx) = watch::channel(false);
        let outcome = run_ytdlp_download(
            reqwest::Client::new(),
            "https://www.youtube.com/watch?v=EzkGu3vecdk".to_string(),
            save_dir.clone(),
            "MiniMax H3 测试视频.mp4".to_string(),
            Some("best".to_string()),
            partial_headers,
            settings,
            data_dir,
            None,
            progress,
            rx,
            |_| {},
        )
        .await
        .expect("Stage 2 automatic bot-gate recovery should succeed after GBK stderr");

        match outcome {
            YtDlpRunOutcome::Completed {
                file_path,
                total_bytes,
            } => {
                assert!(file_path.exists());
                assert_eq!(total_bytes, 16 * 1024);
            }
            YtDlpRunOutcome::Paused => panic!("expected Completed, got Paused"),
        }
    }

    #[tokio::test]
    async fn test_youtube_parallel_8mib_chunked_download_merge_and_prewarm_cache() {
        use crate::http_engine::{
            is_youtube_googlevideo_url, LiveSegmentProgress, YOUTUBE_MAX_RANGE_CHUNK_BYTES,
        };
        use crate::ytdlp_engine::{
            prewarm_youtube_stream, run_ytdlp_download, YtDlpRunOutcome,
        };
        use std::collections::HashMap;
        use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
        use tokio::sync::watch;

        assert!(is_youtube_googlevideo_url(
            "https://rr3---sn-ogueln7z.googlevideo.com/videoplayback?expire=1798300000&id=o-ABC"
        ));
        assert!(!is_youtube_googlevideo_url("https://example.com/file.mp4"));

        // 18 MiB video + 1 MiB audio so even with 4 parallel workers (4.5 MiB each) or 2 workers (9 MiB each)
        // we explicitly exercise the <= 8 MiB per-request Range chunk cap!
        let video_len: usize = 18 * 1024 * 1024;
        let audio_len: usize = 1024 * 1024;
        let video_data: Arc<Vec<u8>> = Arc::new(
            (0..video_len)
                .map(|i| ((i.wrapping_mul(31).wrapping_add(7)) & 0xFF) as u8)
                .collect(),
        );
        let audio_data: Arc<Vec<u8>> = Arc::new(
            (0..audio_len)
                .map(|i| ((i.wrapping_mul(17).wrapping_add(3)) & 0xFF) as u8)
                .collect(),
        );

        let max_seen_range_len = Arc::new(AtomicU64::new(0));
        let range_req_count = Arc::new(AtomicUsize::new(0));
        let seen_custom_ua = Arc::new(AtomicUsize::new(0));

        let v_for_route = video_data.clone();
        let a_for_route = audio_data.clone();
        let max_range_c = max_seen_range_len.clone();
        let req_count_c = range_req_count.clone();
        let ua_seen_c = seen_custom_ua.clone();

        let make_range_resp = |data: Arc<Vec<u8>>,
                               headers: HeaderMap,
                               max_range: Arc<AtomicU64>,
                               req_count: Arc<AtomicUsize>,
                               ua_seen: Arc<AtomicUsize>| {
            if headers
                .get(axum::http::header::USER_AGENT)
                .and_then(|v| v.to_str().ok())
                .map(|s| s.contains("PikRushMockYtClient"))
                .unwrap_or(false)
            {
                ua_seen.fetch_add(1, Ordering::Relaxed);
            }
            let total = data.len() as u64;
            let range_str = headers
                .get(axum::http::header::RANGE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            if let Some(spec) = range_str.strip_prefix("bytes=") {
                let mut parts = spec.split('-');
                let s = parts.next().and_then(|x| x.parse::<u64>().ok()).unwrap_or(0);
                let e = parts
                    .next()
                    .and_then(|x| x.parse::<u64>().ok())
                    .unwrap_or(total - 1)
                    .min(total - 1);
                let len = e - s + 1;
                if len > 1 {
                    req_count.fetch_add(1, Ordering::Relaxed);
                    max_range.fetch_max(len, Ordering::Relaxed);
                }
                let slice = data[s as usize..=e as usize].to_vec();
                return axum::http::Response::builder()
                    .status(axum::http::StatusCode::PARTIAL_CONTENT)
                    .header("accept-ranges", "bytes")
                    .header("content-type", "video/mp4")
                    .header("content-length", slice.len().to_string())
                    .header("content-range", format!("bytes {s}-{e}/{total}"))
                    .body(axum::body::Body::from(slice))
                    .unwrap();
            }
            axum::http::Response::builder()
                .status(axum::http::StatusCode::OK)
                .header("accept-ranges", "bytes")
                .header("content-type", "video/mp4")
                .header("content-length", total.to_string())
                .body(axum::body::Body::from((*data).clone()))
                .unwrap()
        };

        let app = Router::new()
            .route(
                "/videoplayback_v",
                get(move |headers: HeaderMap| {
                    let d = v_for_route.clone();
                    let mr = max_range_c.clone();
                    let rc = req_count_c.clone();
                    let ua = ua_seen_c.clone();
                    async move { make_range_resp(d, headers, mr, rc, ua) }
                }),
            )
            .route(
                "/videoplayback_a",
                get(move |headers: HeaderMap| {
                    let d = a_for_route.clone();
                    let mr = Arc::new(AtomicU64::new(0));
                    let rc = Arc::new(AtomicUsize::new(0));
                    let ua = Arc::new(AtomicUsize::new(0));
                    async move { make_range_resp(d, headers, mr, rc, ua) }
                }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        let tmp = TempDir::new().unwrap();
        let data_dir = tmp.path().join("data");
        let bin_dir = data_dir.join("bin");
        let save_dir = tmp.path().join("dl");
        let cache_dir = tmp.path().join("cache");
        let count_file = tmp.path().join("ytdlp_invocations.txt");
        std::fs::create_dir_all(&bin_dir).unwrap();
        std::fs::create_dir_all(&save_dir).unwrap();
        std::fs::create_dir_all(&cache_dir).unwrap();

        let mock_ytdlp = bin_dir.join("yt-dlp");
        let mock_deno = bin_dir.join("deno");
        let mock_ffmpeg = bin_dir.join("ffmpeg");
        std::fs::write(&mock_deno, "#!/bin/sh\nexit 0\n").unwrap();

        // Mock ffmpeg concatenates the two `-i` inputs into the final output path (last arg)
        let ffmpeg_script = r#"#!/usr/bin/env python3
import sys
args = sys.argv[1:]
inputs = []
i = 0
while i < len(args):
    if args[i] == "-i" and i + 1 < len(args):
        inputs.append(args[i + 1])
        i += 2
    else:
        i += 1
out_path = args[-1]
with open(out_path, "wb") as out:
    for inp in inputs:
        with open(inp, "rb") as f:
            while True:
                buf = f.read(1024 * 1024)
                if not buf:
                    break
                out.write(buf)
"#;
        std::fs::write(&mock_ffmpeg, ffmpeg_script).unwrap();

        // Mock yt-dlp records invocation count and outputs `-J` JSON with two direct HTTP streams
        let ytdlp_script = format!(
            r#"#!/usr/bin/env python3
import json, sys
args = sys.argv[1:]
assert "--force-ipv4" in args, "must pass --force-ipv4"
assert "--no-update" in args, "must pass --no-update"
assert "--ignore-config" in args, "must pass --ignore-config"
with open("{count_file}", "a") as f:
    f.write("call\n")
if "--dump-single-json" in args:
    payload = {{
        "id": "YTturbo9999",
        "title": "Kandinsky 1440p60 测试",
        "requested_formats": [
            {{
                "url": "http://{addr}/videoplayback_v",
                "ext": "mp4",
                "filesize": {video_len},
                "protocol": "https",
                "http_headers": {{"User-Agent": "PikRushMockYtClient/1.0"}}
            }},
            {{
                "url": "http://{addr}/videoplayback_a",
                "ext": "m4a",
                "filesize": {audio_len},
                "protocol": "https",
                "http_headers": {{"User-Agent": "PikRushMockYtClient/1.0"}}
            }}
        ]
    }}
    print(json.dumps(payload), flush=True)
    sys.exit(0)
sys.stderr.write("ERROR: fallback should not be needed when parallel Rust path succeeds\n")
sys.exit(2)
"#,
            count_file = count_file.display(),
        );
        std::fs::write(&mock_ytdlp, ytdlp_script).unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for p in [&mock_ytdlp, &mock_deno, &mock_ffmpeg] {
                let mut perms = std::fs::metadata(p).unwrap().permissions();
                perms.set_mode(0o755);
                std::fs::set_permissions(p, perms).unwrap();
            }
        }

        let mut settings = EngineSettings::default();
        settings.download_dir = save_dir.to_string_lossy().to_string();
        settings.cache_dir = cache_dir.to_string_lossy().to_string();
        // Use 2 threads on 18 MiB video -> each initial segment is 9 MiB (> 8 MiB cap),
        // guaranteeing our <= 8 MiB anti-throttle sub-chunking loop is exercised!
        settings.http_threads = 4;
        settings.youtube_cookies_browser = "none".to_string();

        // 1. Trigger Hover Pre-Warm FIRST!
        let warmed = prewarm_youtube_stream(
            "https://www.youtube.com/watch?v=YTturbo9999".to_string(),
            Some("best".to_string()),
            HashMap::new(),
            settings.clone(),
            data_dir.clone(),
            None,
        )
        .await;
        assert!(warmed, "hover prewarm should resolve and cache YouTube stream URLs");

        // 2. Now run actual download -> must HIT cache (0 extra yt-dlp calls!) and download via Rust parallel engine!
        let progress = Arc::new(LiveSegmentProgress::new(Vec::new(), 0));
        let (_tx, rx) = watch::channel(false);
        let outcome = run_ytdlp_download(
            reqwest::Client::new(),
            "https://www.youtube.com/watch?v=YTturbo9999".to_string(),
            save_dir.clone(),
            "YouTube_YTturbo9999.mp4".to_string(),
            Some("best".to_string()),
            HashMap::new(),
            settings,
            data_dir,
            None,
            progress.clone(),
            rx,
            |_| {},
        )
        .await
        .expect("parallel Rust YouTube download should succeed");

        let invocations = std::fs::read_to_string(&count_file)
            .unwrap_or_default()
            .lines()
            .count();
        assert_eq!(
            invocations, 1,
            "yt-dlp must be invoked ONLY ONCE across prewarm + download (cache hit!)"
        );

        assert!(
            max_seen_range_len.load(Ordering::Relaxed) <= YOUTUBE_MAX_RANGE_CHUNK_BYTES,
            "every YouTube Range request must be <= 8 MiB, saw {}",
            max_seen_range_len.load(Ordering::Relaxed)
        );
        assert!(
            range_req_count.load(Ordering::Relaxed) >= 4,
            "video stream must be fetched in parallel Range segments"
        );
        assert!(
            seen_custom_ua.load(Ordering::Relaxed) > 0,
            "resolved http_headers User-Agent must be forwarded to googlevideo.com"
        );
        assert!(
            progress.snapshot_segments().len() >= 4,
            "YouTube parallel download must expose multi-segment progress to the UI"
        );

        match outcome {
            YtDlpRunOutcome::Completed {
                file_path,
                total_bytes,
            } => {
                assert!(file_path.exists());
                assert_eq!(total_bytes, (video_len + audio_len) as u64);
                let merged = tokio::fs::read(&file_path).await.unwrap();
                assert_eq!(merged.len(), video_len + audio_len);
                assert_eq!(&merged[..video_len], &video_data[..]);
                assert_eq!(&merged[video_len..], &audio_data[..]);
            }
            YtDlpRunOutcome::Paused => panic!("expected Completed, got Paused"),
        }

        // Also directly test 8 MiB chunk cap on a single 18 MiB segment (forcing 3 sub-requests: 8 + 8 + 2 MiB!)
        let max_cap_seen = Arc::new(AtomicU64::new(0));
        let sub_req_count = Arc::new(AtomicUsize::new(0));
        let v_cap = video_data.clone();
        let max_cap_c = max_cap_seen.clone();
        let sub_req_c = sub_req_count.clone();
        let cap_app = Router::new().route(
            "/cap_test",
            get(move |headers: HeaderMap| {
                let d = v_cap.clone();
                let mr = max_cap_c.clone();
                let rc = sub_req_c.clone();
                let ua = Arc::new(AtomicUsize::new(0));
                async move { make_range_resp(d, headers, mr, rc, ua) }
            }),
        );
        let cap_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let cap_addr = cap_listener.local_addr().unwrap();
        let cap_server = tokio::spawn(async move {
            axum::serve(cap_listener, cap_app).await.unwrap();
        });

        let single_seg = crate::http_engine::build_segments(video_len as u64, 1, true);
        let cap_prog = Arc::new(LiveSegmentProgress::new(single_seg, video_len as u64));
        let cap_out = save_dir.join("cap_18mib.bin");
        let cap_part = save_dir.join("cap_18mib.bin.part");
        let (_ctx, crx) = watch::channel(false);
        let cap_res = crate::http_engine::run_http_download_with_chunk_cap(
            crate::http_engine::build_raw_parallel_client("PikRushTest/1.0", None).unwrap(),
            format!("http://{cap_addr}/cap_test"),
            cap_out.clone(),
            cap_part,
            video_len as u64,
            true,
            2,
            16,
            HashMap::new(),
            cap_prog,
            Arc::new(crate::ratelimit::RateLimiter::new(0)),
            crx,
            Some(YOUTUBE_MAX_RANGE_CHUNK_BYTES),
        )
        .await
        .unwrap();
        assert!(matches!(
            cap_res,
            crate::http_engine::HttpRunOutcome::Completed { .. }
        ));
        assert_eq!(
            max_cap_seen.load(Ordering::Relaxed),
            YOUTUBE_MAX_RANGE_CHUNK_BYTES,
            "18 MiB single segment must cap each Range request to exact 8 MiB"
        );
        assert_eq!(
            sub_req_count.load(Ordering::Relaxed),
            3,
            "18 MiB segment with 8 MiB cap must issue exactly 3 sub-requests (8 + 8 + 2 MiB)"
        );
        assert_eq!(tokio::fs::read(&cap_out).await.unwrap(), *video_data);

        server.abort();
        cap_server.abort();
    }

    #[tokio::test]
    async fn test_aria2_magnet_readd_no_already_registered_and_hash_extract() {
        use crate::aria2_engine::{
            extract_magnet_info_hash, extract_magnet_trackers, find_aria2c_binary, Aria2BtEngine,
        };
        use std::collections::HashSet;

        // 1. Hex, uppercase, URL-encoded, bare hash, and RFC-4648 Base32 btih extraction
        let target_hash = "9b01109ce5be72d0b53325e96ec3b415bc20f655";
        assert_eq!(
            extract_magnet_info_hash(&format!(
                "magnet:?xt=urn:btih:{target_hash}&dn=Sample&tr=udp%3A%2F%2Ftracker.opentrackr.org%3A1337%2Fannounce"
            ))
            .as_deref(),
            Some(target_hash)
        );
        assert_eq!(
            extract_magnet_info_hash(&format!(
                "magnet:?xt=urn%3Abtih%3A{}",
                target_hash.to_ascii_uppercase()
            ))
            .as_deref(),
            Some(target_hash)
        );
        assert_eq!(
            extract_magnet_info_hash(&target_hash.to_ascii_uppercase()).as_deref(),
            Some(target_hash)
        );
        assert_eq!(
            extract_magnet_info_hash("magnet:?xt=urn:btih:77777777777777777777777777777777")
                .as_deref(),
            Some("ffffffffffffffffffffffffffffffffffffffff")
        );
        assert_eq!(
            extract_magnet_info_hash("magnet:?xt=urn:btih:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA")
                .as_deref(),
            Some("0000000000000000000000000000000000000000")
        );
        let trs = extract_magnet_trackers(
            "magnet:?xt=urn:btih:9b01109ce5be72d0b53325e96ec3b415bc20f655&tr=udp%3A%2F%2Ftracker.opentrackr.org%3A1337%2Fannounce&tr=https%3A%2F%2Ftracker.tamersunion.org%3A443%2Fannounce",
        );
        assert_eq!(trs.len(), 2);
        assert_eq!(trs[0], "udp://tracker.opentrackr.org:1337/announce");
        assert_eq!(trs[1], "https://tracker.tamersunion.org:443/announce");

        // 2. End-to-end real aria2c RPC test reproducing & proving fix for
        //    `InfoHash 9b01109ce5be72d0b53325e96ec3b415bc20f655 is already registered.`
        if find_aria2c_binary(None).is_none() {
            return;
        }
        let tmp = TempDir::new().unwrap();
        let save_dir = tmp.path().join("downloads");
        std::fs::create_dir_all(&save_dir).unwrap();
        let mut settings = EngineSettings::default();
        settings.download_dir = save_dir.to_string_lossy().to_string();
        settings.auto_sync_trackers = false;

        let aria2 = Aria2BtEngine::try_start(tmp.path(), &settings, None)
            .await
            .expect("real aria2c sidecar should start");
        let magnet = format!("magnet:?xt=urn:btih:{target_hash}&dn=PikRushTest");
        let save_str = save_dir.to_string_lossy().to_string();

        // Add magnet under task-1
        let snap1 = aria2
            .add_magnet_or_url("task-1", &magnet, &save_str, false)
            .await
            .expect("first magnet add must succeed");
        assert!(
            snap1.error.is_none(),
            "first magnet add must not error, got {:?}",
            snap1.error
        );

        // Calling resume() on an ALREADY active GID must return Ok(true) (never trick caller into re-adding!)
        let resumed_active = aria2
            .resume("task-1")
            .await
            .expect("resume on active gid must not error");
        assert!(
            resumed_active,
            "resume() on already-active magnet GID must return true"
        );

        // Re-adding the EXACT same magnet under a different task ID while task-1 is still active
        // must cleanly purge the old GID and NEVER return `InfoHash ... is already registered.`!
        let snap2 = aria2
            .add_magnet_or_url("task-2", &magnet, &save_str, false)
            .await
            .expect("re-adding same InfoHash magnet must succeed without collision");
        assert!(
            snap2.error.is_none(),
            "re-adding same InfoHash must NOT fail with already registered, got {:?}",
            snap2.error
        );

        // Rebinding by InfoHash finds the live GID
        assert!(
            aria2.try_rebind_by_info_hash("task-rebound", target_hash).await,
            "try_rebind_by_info_hash should locate the active GID"
        );
        let rebound_snap = aria2
            .get_snapshot("task-rebound")
            .await
            .expect("rebound task snapshot must exist");
        assert!(rebound_snap.error.is_none());

        // Deleting via info_hash even with an unmapped task_id purges the GID completely
        aria2
            .delete("unmapped-task-id", Some(target_hash), false)
            .await
            .expect("delete by info_hash must succeed");
        assert!(
            !aria2.try_rebind_by_info_hash("after-delete", target_hash).await,
            "deleted InfoHash must no longer remain registered in aria2"
        );

        // Re-add, shut down aria2 (saving aria2.session), restart a fresh Aria2BtEngine on the same
        // data_dir, and verify startup orphan pruning purges reloaded zombie GIDs cleanly!
        let snap3 = aria2
            .add_magnet_or_url("task-3", &magnet, &save_str, false)
            .await
            .expect("re-add after delete must succeed");
        assert!(snap3.error.is_none());
        aria2.stop().await;

        let aria2_restarted = Aria2BtEngine::try_start(tmp.path(), &settings, None)
            .await
            .expect("restarted aria2c sidecar should load saved session");
        aria2_restarted.prune_orphan_gids(&HashSet::new()).await;
        assert!(
            !aria2_restarted
                .try_rebind_by_info_hash("after-prune", target_hash)
                .await,
            "prune_orphan_gids must remove orphaned GIDs reloaded from aria2.session"
        );

        let snap4 = aria2_restarted
            .add_magnet_or_url("task-4", &magnet, &save_str, false)
            .await
            .expect("adding magnet after session restart & prune must succeed");
        assert!(
            snap4.error.is_none(),
            "post-restart magnet add must not error, got {:?}",
            snap4.error
        );
        aria2_restarted.stop().await;
    }

    #[tokio::test]
    async fn test_keepalive_reuse_across_8mib_subranges_and_streaming_hls_reorder() {
        use crate::hls_engine::run_hls_download;
        use crate::http_engine::{
            build_raw_parallel_client, build_segments, run_http_download_with_chunk_cap,
            HttpRunOutcome, LiveSegmentProgress, YOUTUBE_MAX_RANGE_CHUNK_BYTES,
        };
        use axum::extract::Path as AxumPath;
        use std::collections::HashMap;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::sync::watch;

        // 1. Verify HTTP/1.1 Keep-Alive reuses ONE SINGLE TCP connection across 3 consecutive
        //    8 MiB sub-ranges (18 MiB total = 8 + 8 + 2 MiB) via a counting TCP forwarder!
        let payload_len = 18 * 1024 * 1024;
        let payload = Arc::new(
            (0..payload_len)
                .map(|i| ((i * 37 + 11) & 0xFF) as u8)
                .collect::<Vec<u8>>(),
        );
        let req_count = Arc::new(AtomicUsize::new(0));
        let p_clone = payload.clone();
        let rc_clone = req_count.clone();

        let app = Router::new()
            .route(
                "/stream18",
                get(move |headers: HeaderMap| {
                    let data = p_clone.clone();
                    let rc = rc_clone.clone();
                    async move {
                        rc.fetch_add(1, Ordering::Relaxed);
                        let total = data.len();
                        let rv = headers
                            .get(header::RANGE)
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("");
                        let spec = rv.strip_prefix("bytes=").unwrap_or("0-");
                        let mut parts = spec.split('-');
                        let start: usize = parts.next().unwrap_or("0").parse().unwrap_or(0);
                        let end: usize = parts
                            .next()
                            .filter(|s| !s.is_empty())
                            .and_then(|s| s.parse().ok())
                            .unwrap_or(total - 1)
                            .min(total - 1);
                        let slice = data[start..=end].to_vec();
                        let mut rh = HeaderMap::new();
                        rh.insert(header::ACCEPT_RANGES, "bytes".parse().unwrap());
                        rh.insert(
                            header::CONTENT_RANGE,
                            format!("bytes {start}-{end}/{total}").parse().unwrap(),
                        );
                        rh.insert(
                            header::CONTENT_LENGTH,
                            slice.len().to_string().parse().unwrap(),
                        );
                        (StatusCode::PARTIAL_CONTENT, rh, Body::from(slice))
                    }
                }),
            )
            .route(
                "/reorder.m3u8",
                get(|| async {
                    let mut m3u8 = String::from("#EXTM3U\n#EXT-X-TARGETDURATION:2\n");
                    for i in 0..8 {
                        m3u8.push_str(&format!("#EXTINF:2.0,\nchunk_{i}.m4s\n"));
                    }
                    m3u8.push_str("#EXT-X-ENDLIST\n");
                    m3u8
                }),
            )
            .route(
                "/chunk_{idx}",
                get(|AxumPath(name): AxumPath<String>| async move {
                    let idx: u8 = name
                        .trim_end_matches(".m4s")
                        .parse()
                        .unwrap_or(0);
                    // Deliberately delay earlier segments so workers finish OUT OF ORDER (7..0)
                    let delay_ms = (7u64.saturating_sub(idx as u64)) * 20;
                    if delay_ms > 0 {
                        tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                    }
                    vec![idx + 1; 4096]
                }),
            );

        let backend_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let backend_addr = backend_listener.local_addr().unwrap();
        let backend_srv = tokio::spawn(async move {
            axum::serve(backend_listener, app).await.unwrap();
        });

        // Transparent TCP proxy counting exact TCP socket handshakes
        let proxy_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_addr = proxy_listener.local_addr().unwrap();
        let tcp_accepts = Arc::new(AtomicUsize::new(0));
        let accepts_c = tcp_accepts.clone();
        let proxy_srv = tokio::spawn(async move {
            while let Ok((mut inbound, _)) = proxy_listener.accept().await {
                accepts_c.fetch_add(1, Ordering::Relaxed);
                tokio::spawn(async move {
                    if let Ok(mut outbound) = tokio::net::TcpStream::connect(backend_addr).await {
                        let _ = tokio::io::copy_bidirectional(&mut inbound, &mut outbound).await;
                    }
                });
            }
        });

        let tmp = TempDir::new().unwrap();
        let out_file = tmp.path().join("keepalive_18mib.bin");
        let part_file = tmp.path().join("keepalive_18mib.bin.part");
        let segs = build_segments(payload_len as u64, 1, true);
        let prog = Arc::new(LiveSegmentProgress::new(segs, payload_len as u64));
        let (_tx, rx) = watch::channel(false);

        let client = build_raw_parallel_client("PikRushKeepAliveTest/1.0", None).unwrap();
        let res = run_http_download_with_chunk_cap(
            client.clone(),
            format!("http://{proxy_addr}/stream18"),
            out_file.clone(),
            part_file,
            payload_len as u64,
            true,
            2,
            64,
            HashMap::new(),
            prog,
            Arc::new(crate::ratelimit::RateLimiter::new(0)),
            rx.clone(),
            Some(YOUTUBE_MAX_RANGE_CHUNK_BYTES),
        )
        .await
        .unwrap();
        assert!(matches!(res, HttpRunOutcome::Completed { .. }));
        assert_eq!(req_count.load(Ordering::Relaxed), 3);
        assert_eq!(
            tcp_accepts.load(Ordering::Relaxed),
            1,
            "all 3 consecutive 8 MiB sub-ranges MUST reuse ONE persistent HTTP/1.1 Keep-Alive TCP socket"
        );
        assert_eq!(tokio::fs::read(&out_file).await.unwrap(), *payload);

        // 2. Verify out-of-order streaming HLS RAM stitcher produces exact sequential bytes
        let hls_dir = tmp.path().join("hls_out");
        let hls_prog = Arc::new(LiveSegmentProgress::new(Vec::new(), 0));
        let mut settings = EngineSettings::default();
        settings.download_dir = hls_dir.to_string_lossy().to_string();
        let hls_res = run_hls_download(
            client,
            format!("http://{backend_addr}/reorder.m3u8"),
            hls_dir,
            "reordered.mp4".to_string(),
            8,
            2,
            HashMap::new(),
            settings,
            None,
            hls_prog,
            Arc::new(crate::ratelimit::RateLimiter::new(0)),
            rx,
        )
        .await
        .unwrap();
        match hls_res {
            HttpRunOutcome::Completed {
                file_path,
                total_bytes,
            } => {
                assert_eq!(total_bytes, 8 * 4096);
                let stitched = tokio::fs::read(&file_path).await.unwrap();
                assert_eq!(stitched.len(), 8 * 4096);
                for i in 0..8usize {
                    let expected = vec![(i as u8) + 1; 4096];
                    assert_eq!(
                        &stitched[i * 4096..(i + 1) * 4096],
                        &expected[..],
                        "HLS segment #{i} must be stitched in exact sequential order"
                    );
                }
            }
            HttpRunOutcome::Paused => panic!("expected HLS Completed"),
        }

        proxy_srv.abort();
        backend_srv.abort();
    }

    #[tokio::test]
    async fn test_torrent_search_bep15_udp_bep48_http_scrape_and_dead_filter() {
        use crate::model::{SearchSourceKind, TorrentSearchRequest, TorrentSearchSource};
        use crate::torrent_search::{check_magnets_health, search_torrents};
        use tokio::net::UdpSocket;

        let hash_hot_hex = "1111111111111111111111111111111111111111";
        let hash_alive_hex = "2222222222222222222222222222222222222222";
        let hash_dead_hex = "deaddeaddeaddeaddeaddeaddeaddeaddeaddead";

        let hash_hot_bytes = [0x11u8; 20];
        let hash_alive_bytes = [0x22u8; 20];
        let hash_dead_bytes = [0xde, 0xad, 0xde, 0xad, 0xde, 0xad, 0xde, 0xad, 0xde, 0xad, 0xde, 0xad, 0xde, 0xad, 0xde, 0xad, 0xde, 0xad, 0xde, 0xad];

        // 1. Real local BEP-15 UDP Tracker (reports HASH_HOT = 85 seeders, HASH_DEAD = 0 seeders)
        let udp_sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let udp_addr = udp_sock.local_addr().unwrap();
        let udp_srv = tokio::spawn(async move {
            let mut buf = [0u8; 2048];
            while let Ok((n, peer)) = udp_sock.recv_from(&mut buf).await {
                if n < 16 {
                    continue;
                }
                let action = u32::from_be_bytes(buf[8..12].try_into().unwrap());
                let tx = u32::from_be_bytes(buf[12..16].try_into().unwrap());
                if action == 0 {
                    let mut resp = [0u8; 16];
                    resp[0..4].copy_from_slice(&0u32.to_be_bytes());
                    resp[4..8].copy_from_slice(&tx.to_be_bytes());
                    resp[8..16].copy_from_slice(&0x1234_5678_9abc_def0u64.to_be_bytes());
                    let _ = udp_sock.send_to(&resp, peer).await;
                } else if action == 2 {
                    let count = (n - 16) / 20;
                    let mut resp = Vec::with_capacity(8 + count * 12);
                    resp.extend_from_slice(&2u32.to_be_bytes());
                    resp.extend_from_slice(&tx.to_be_bytes());
                    for i in 0..count {
                        let h = &buf[16 + i * 20..16 + (i + 1) * 20];
                        let (seeds, completed, leech) = if h == hash_hot_bytes {
                            (85u32, 900u32, 14u32)
                        } else {
                            (0u32, 0u32, 0u32)
                        };
                        resp.extend_from_slice(&seeds.to_be_bytes());
                        resp.extend_from_slice(&completed.to_be_bytes());
                        resp.extend_from_slice(&leech.to_be_bytes());
                    }
                    let _ = udp_sock.send_to(&resp, peer).await;
                }
            }
        });

        // 2. Real local BEP-48 HTTP `/scrape` + Torznab XML + Generic JSON + Archive.org JSON server
        let app = Router::new()
            .route(
                "/scrape",
                get(move || async move {
                    // Build valid bencode: d5:filesd20:<alive>d8:completei12e10:downloadedi45e10:incompletei3ee20:<dead>d8:completei0e10:downloadedi2e10:incompletei0eeee
                    let mut b = Vec::new();
                    b.extend_from_slice(b"d5:filesd");
                    b.extend_from_slice(b"20:");
                    b.extend_from_slice(&hash_alive_bytes);
                    b.extend_from_slice(b"d8:completei12e10:downloadedi45e10:incompletei3ee");
                    b.extend_from_slice(b"20:");
                    b.extend_from_slice(&hash_dead_bytes);
                    b.extend_from_slice(b"d8:completei0e10:downloadedi2e10:incompletei0ee");
                    b.extend_from_slice(b"ee");
                    (StatusCode::OK, Body::from(b))
                }),
            )
            .route(
                "/torznab",
                get(move || async move {
                    format!(
                        r#"<?xml version="1.0" encoding="UTF-8"?>
                        <rss version="2.0" xmlns:torznab="http://torznab.com/schemas/2015/feed">
                          <channel>
                            <item>
                              <title>Ubuntu 24.04.2 LTS Desktop amd64</title>
                              <pubDate>2026-12-20</pubDate>
                              <size>6291456000</size>
                              <torznab:attr name="infohash" value="{hash_hot_hex}"/>
                              <torznab:attr name="seeders" value="5"/>
                              <torznab:attr name="peers" value="7"/>
                            </item>
                            <item>
                              <title>Stale Dead Archive ISO</title>
                              <pubDate>2020-01-01</pubDate>
                              <size>104857600</size>
                              <torznab:attr name="infohash" value="{hash_dead_hex}"/>
                              <torznab:attr name="seeders" value="3"/>
                            </item>
                          </channel>
                        </rss>"#
                    )
                }),
            )
            .route(
                "/json",
                get(move || async move {
                    serde_json::json!({
                        "results": [
                            {
                                "title": "Ubuntu 24.04.2 LTS Desktop amd64 (Official Mirror)",
                                "info_hash": hash_hot_hex,
                                "size": "6.0 GB",
                                "seeders": 10
                            },
                            {
                                "title": "Blender Open Movie 4K Pack",
                                "info_hash": hash_alive_hex,
                                "size": "2.5 GB",
                                "seeders": 2
                            }
                        ]
                    })
                    .to_string()
                }),
            )
            .route(
                "/archive",
                get(|| async {
                    serde_json::json!({
                        "response": {
                            "docs": [
                                {
                                    "identifier": "blender-open-movie-demo",
                                    "title": "Big Buck Bunny 4K Open Movie",
                                    "item_size": 734003200u64,
                                    "downloads": 50000,
                                    "publicdate": "2025-05-01T00:00:00Z",
                                    "mediatype": "movies"
                                }
                            ]
                        }
                    })
                    .to_string()
                }),
            );

        let http_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let http_addr = http_listener.local_addr().unwrap();
        let http_srv = tokio::spawn(async move {
            axum::serve(http_listener, app).await.unwrap();
        });

        let sources = vec![
            TorrentSearchSource {
                id: "mock-torznab".into(),
                name: "Mock Torznab".into(),
                kind: SearchSourceKind::Torznab,
                url_template: format!("http://{http_addr}/torznab?q={{query}}"),
                api_key: "secret".into(),
                enabled: true,
                builtin: false,
            },
            TorrentSearchSource {
                id: "mock-json".into(),
                name: "Mock JSON".into(),
                kind: SearchSourceKind::Json,
                url_template: format!("http://{http_addr}/json?q={{query}}"),
                api_key: String::new(),
                enabled: true,
                builtin: false,
            },
            TorrentSearchSource {
                id: "mock-archive".into(),
                name: "Mock Archive".into(),
                kind: SearchSourceKind::ArchiveOrg,
                url_template: format!("http://{http_addr}/archive?q={{query}}"),
                api_key: String::new(),
                enabled: true,
                builtin: true,
            },
        ];

        let trackers = vec![
            format!("udp://{udp_addr}/announce"),
            format!("http://{http_addr}/announce"),
        ];
        let client = reqwest::Client::builder().no_proxy().build().unwrap();

        let res = search_torrents(
            &client,
            &sources,
            &TorrentSearchRequest {
                query: "ubuntu".into(),
                filter_dead: true,
                verify_live_trackers: true,
                min_seeders: 1,
                sort_by: "seeders".into(),
                source_ids: None,
            },
            &trackers,
        )
        .await
        .unwrap();

        assert_eq!(res.total_found, 4, "4 unique items across 3 sources after deduplicating HASH_HOT");
        assert_eq!(res.filtered_dead_count, 1, "HASH_DEAD verified 0 seeders must be auto-filtered");
        assert_eq!(res.results.len(), 3);
        assert!(
            !res.results.iter().any(|r| r.info_hash == hash_dead_hex),
            "dead torrent must NOT appear in filtered results"
        );

        let top = &res.results[0];
        assert_eq!(top.info_hash, hash_hot_hex);
        assert_eq!(top.seeders, 85, "live BEP-15 UDP scrape must override stale source seeders");
        assert_eq!(top.health, "hot");
        assert!(top.swarm_verified);
        assert!(top.source_name.contains("Mock Torznab") && top.source_name.contains("Mock JSON"));
        assert!(top.magnet.contains("127.0.0.1"), "live responding tracker must be injected into magnet");

        let alive = res
            .results
            .iter()
            .find(|r| r.info_hash == hash_alive_hex)
            .expect("HASH_ALIVE must be present");
        assert_eq!(alive.seeders, 12, "live BEP-48 HTTP bencode scrape must populate seeders=12");
        assert_eq!(alive.health, "alive");
        assert!(alive.size_bytes > 2 * 1024 * 1024 * 1024);

        // 3. Batch Magnet Health Check API
        let batch = check_magnets_health(
            &client,
            &format!("magnet:?xt=urn:btih:{hash_dead_hex}&dn=DeadOne\n{hash_hot_hex}\n"),
            &trackers,
        )
        .await
        .unwrap();
        assert_eq!(batch.len(), 2);
        assert_eq!(batch[0].info_hash, hash_hot_hex);
        assert_eq!(batch[0].health, "hot");
        assert_eq!(batch[0].seeders, 85);
        assert_eq!(batch[1].info_hash, hash_dead_hex);
        assert_eq!(batch[1].health, "dead");
        assert_eq!(batch[1].seeders, 0);
        assert!(batch[1].verified);

        udp_srv.abort();
        http_srv.abort();
    }

    #[tokio::test]
    async fn test_torrent_only_rss_enrichment_and_webseed_health() {
        use crate::model::{SearchSourceKind, TorrentSearchRequest, TorrentSearchSource};
        use crate::torrent_search::search_torrents;
        use tokio::net::UdpSocket;

        // Helper to build a valid minimal single-file bencoded `.torrent`
        fn make_torrent(name: &str, length: u64, announce: &str, webseed: Option<&str>) -> Vec<u8> {
            let piece_hash = [0xABu8; 20];
            let mut out = Vec::new();
            out.extend_from_slice(b"d");
            out.extend_from_slice(format!("8:announce{}:{}", announce.len(), announce).as_bytes());
            out.extend_from_slice(b"4:infod");
            out.extend_from_slice(format!("6:lengthi{}e", length).as_bytes());
            out.extend_from_slice(format!("4:name{}:{}", name.len(), name).as_bytes());
            out.extend_from_slice(b"12:piece lengthi262144e6:pieces20:");
            out.extend_from_slice(&piece_hash);
            out.extend_from_slice(b"e");
            if let Some(ws) = webseed {
                out.extend_from_slice(format!("8:url-listl{}:{}e", ws.len(), ws).as_bytes());
            }
            out.extend_from_slice(b"e");
            out
        }

        // Start a mock BEP-15 UDP tracker that is ONLY referenced inside the `.torrent` files (NOT in caller trackers!)
        let udp_sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let udp_addr = udp_sock.local_addr().unwrap();
        let announce_url = format!("udp://{udp_addr}/announce");

        let t_hot = make_torrent(
            "blender-5.2.6-windows-x64.msi",
            365_000_000,
            &announce_url,
            Some("https://mirror.example.org/blender.msi"),
        );
        let t_webseed_only = make_torrent(
            "blender-5.2.6-portable.zip",
            410_000_000,
            &announce_url,
            Some("https://mirror.example.org/blender.zip"),
        );
        let t_dead_no_webseed = make_torrent(
            "blender-1.0-dead.tar.gz",
            50_000_000,
            &announce_url,
            None,
        );

        let hash_hot_meta = librqbit::torrent_from_bytes(&t_hot).unwrap();
        let hash_hot_bytes = hash_hot_meta.info_hash.0;
        let hash_hot_hex = hash_hot_meta.info_hash.as_string().to_ascii_lowercase();

        let hash_ws_meta = librqbit::torrent_from_bytes(&t_webseed_only).unwrap();
        let hash_ws_bytes = hash_ws_meta.info_hash.0;
        let hash_ws_hex = hash_ws_meta.info_hash.as_string().to_ascii_lowercase();

        let hash_dead_meta = librqbit::torrent_from_bytes(&t_dead_no_webseed).unwrap();
        let hash_dead_bytes = hash_dead_meta.info_hash.0;
        let hash_dead_hex = hash_dead_meta.info_hash.as_string().to_ascii_lowercase();

        let udp_srv = tokio::spawn(async move {
            let mut buf = [0u8; 2048];
            let conn_id: u64 = 0xCAFE_BABE_1122_3344;
            for _ in 0..8 {
                let Ok((n, peer)) = udp_sock.recv_from(&mut buf).await else {
                    break;
                };
                if n < 16 {
                    continue;
                }
                let action = u32::from_be_bytes(buf[8..12].try_into().unwrap());
                let tx_id = u32::from_be_bytes(buf[12..16].try_into().unwrap());
                if action == 0 {
                    let mut resp = [0u8; 16];
                    resp[0..4].copy_from_slice(&0u32.to_be_bytes());
                    resp[4..8].copy_from_slice(&tx_id.to_be_bytes());
                    resp[8..16].copy_from_slice(&conn_id.to_be_bytes());
                    let _ = udp_sock.send_to(&resp, peer).await;
                } else if action == 2 {
                    let count = (n - 16) / 20;
                    let mut resp = Vec::with_capacity(8 + count * 12);
                    resp.extend_from_slice(&2u32.to_be_bytes());
                    resp.extend_from_slice(&tx_id.to_be_bytes());
                    for i in 0..count {
                        let h = &buf[16 + i * 20..16 + (i + 1) * 20];
                        let (s, c, l): (u32, u32, u32) = if h == hash_hot_bytes {
                            (42, 999, 6)
                        } else if h == hash_ws_bytes || h == hash_dead_bytes {
                            (0, 10, 0)
                        } else {
                            (0, 0, 0)
                        };
                        resp.extend_from_slice(&s.to_be_bytes());
                        resp.extend_from_slice(&c.to_be_bytes());
                        resp.extend_from_slice(&l.to_be_bytes());
                    }
                    let _ = udp_sock.send_to(&resp, peer).await;
                }
            }
        });

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let http_addr = listener.local_addr().unwrap();
        let t_hot_c = t_hot.clone();
        let t_ws_c = t_webseed_only.clone();
        let t_dead_c = t_dead_no_webseed.clone();

        let app = Router::new()
            .route(
                "/feed.xml",
                get(move || async move {
                    format!(
                        r#"<?xml version="1.0" encoding="UTF-8"?>
                        <rss version="2.0"><channel>
                          <item>
                            <title>Blender 5.2.6 - Windows (Installer - msi)</title>
                            <link>http://{http_addr}/hot.torrent</link>
                          </item>
                          <item>
                            <title>Blender 5.2.6 - Windows (Portable)</title>
                            <link>http://{http_addr}/webseed.torrent</link>
                          </item>
                          <item>
                            <title>Blender 1.0 - Dead Legacy Archive</title>
                            <link>http://{http_addr}/dead.torrent</link>
                          </item>
                        </channel></rss>"#
                    )
                }),
            )
            .route("/hot.torrent", get(move || async move { t_hot_c.clone() }))
            .route("/webseed.torrent", get(move || async move { t_ws_c.clone() }))
            .route("/dead.torrent", get(move || async move { t_dead_c.clone() }));

        let http_srv = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        let sources = vec![TorrentSearchSource {
            id: "mock-foss".into(),
            name: "Mock FOSS RSS".into(),
            kind: SearchSourceKind::Rss,
            url_template: format!("http://{http_addr}/feed.xml"),
            api_key: String::new(),
            enabled: true,
            builtin: true,
        }];

        // Pass an unused non-listening tracker in caller list so ONLY the tracker discovered inside `.torrent` responds!
        let caller_trackers = vec!["http://127.0.0.1:1/announce".to_string()];
        let client = reqwest::Client::builder().no_proxy().build().unwrap();

        let res = search_torrents(
            &client,
            &sources,
            &TorrentSearchRequest {
                query: "blender".into(),
                filter_dead: true,
                verify_live_trackers: true,
                min_seeders: 1,
                sort_by: "seeders".into(),
                source_ids: None,
            },
            &caller_trackers,
        )
        .await
        .unwrap();

        assert_eq!(res.total_found, 3);
        assert_eq!(res.filtered_dead_count, 1, "0-seeder torrent without WebSeed must be filtered out");
        assert_eq!(res.results.len(), 2);
        assert!(!res.results.iter().any(|r| r.info_hash == hash_dead_hex));

        // Top result: enriched from `.torrent` with exact info_hash, size, embedded tracker, and 42 live seeders!
        let hot = &res.results[0];
        assert_eq!(hot.info_hash, hash_hot_hex);
        assert_eq!(hot.size_bytes, 365_000_000);
        assert_eq!(hot.seeders, 42);
        assert_eq!(hot.health, "hot");
        assert!(hot.swarm_verified);
        assert!(hot.magnet.contains(&hash_hot_hex));
        assert!(hot.magnet.contains("127.0.0.1"));

        // Second result: 0 BT seeders, BUT confirmed BEP-19 `url-list` WebSeed keeps it alive & downloadable!
        let ws = &res.results[1];
        assert_eq!(ws.info_hash, hash_ws_hex);
        assert_eq!(ws.size_bytes, 410_000_000);
        assert_eq!(ws.seeders, 0);
        assert_eq!(ws.health, "alive");

        udp_srv.abort();
        http_srv.abort();
    }

    #[tokio::test]
    async fn test_expired_link_refresh_resume_checksum_zip_and_categorize() {
        use std::io::Write;
        use std::sync::atomic::{AtomicBool, Ordering};

        // Build a real in-memory ZIP payload (> 1.5 MiB so pause captures partial `.pikrush.part`)
        let raw_inner: Vec<u8> = (0..(1_800_000usize))
            .map(|i| ((i.wrapping_mul(31) ^ (i >> 7)) & 0xFF) as u8)
            .collect();
        let zip_bytes: Vec<u8> = {
            let mut cursor = std::io::Cursor::new(Vec::new());
            {
                let mut zw = zip::ZipWriter::new(&mut cursor);
                let opts = zip::write::SimpleFileOptions::default()
                    .compression_method(zip::CompressionMethod::Stored);
                zw.start_file("hello.bin", opts).unwrap();
                zw.write_all(&raw_inner).unwrap();
                zw.finish().unwrap();
            }
            cursor.into_inner()
        };
        let payload = Arc::new(zip_bytes);
        let expired_flag = Arc::new(AtomicBool::new(false));
        let wrong_size = Arc::new(vec![0x11u8; 4096]);

        let p_old = payload.clone();
        let exp_c = expired_flag.clone();
        let p_new = payload.clone();
        let p_wrong = wrong_size.clone();

        let app = Router::new()
            .route(
                "/old/bundle.zip",
                get(move |headers: HeaderMap| {
                    let data = p_old.clone();
                    let exp = exp_c.clone();
                    async move {
                        if exp.load(Ordering::Relaxed) {
                            return (StatusCode::FORBIDDEN, HeaderMap::new(), Body::from("expired"))
                                .into_response();
                        }
                        let total = data.len();
                        if let Some(rv) = headers.get(header::RANGE).and_then(|v| v.to_str().ok()) {
                            if let Some(spec) = rv.strip_prefix("bytes=") {
                                let mut parts = spec.split('-');
                                let start: usize = parts.next().unwrap_or("0").parse().unwrap_or(0);
                                let end: usize = parts
                                    .next()
                                    .filter(|s| !s.is_empty())
                                    .and_then(|s| s.parse().ok())
                                    .unwrap_or(total - 1)
                                    .min(total - 1);
                                // Throttle slightly so pause catches mid-flight bytes
                                tokio::time::sleep(Duration::from_millis(80)).await;
                                let slice = data[start..=end].to_vec();
                                let mut rh = HeaderMap::new();
                                rh.insert(header::ACCEPT_RANGES, "bytes".parse().unwrap());
                                rh.insert(
                                    header::CONTENT_RANGE,
                                    format!("bytes {start}-{end}/{total}").parse().unwrap(),
                                );
                                rh.insert(
                                    header::CONTENT_LENGTH,
                                    slice.len().to_string().parse().unwrap(),
                                );
                                return (StatusCode::PARTIAL_CONTENT, rh, Body::from(slice))
                                    .into_response();
                            }
                        }
                        let mut rh = HeaderMap::new();
                        rh.insert(header::ACCEPT_RANGES, "bytes".parse().unwrap());
                        rh.insert(header::CONTENT_LENGTH, total.to_string().parse().unwrap());
                        (StatusCode::OK, rh, Body::from((*data).clone())).into_response()
                    }
                }),
            )
            .route(
                "/fresh/bundle.zip",
                get(move |headers: HeaderMap| {
                    let data = p_new.clone();
                    async move { serve_range_file(State(data), headers).await }
                }),
            )
            .route(
                "/wrong/bundle.zip",
                get(move |headers: HeaderMap| {
                    let data = p_wrong.clone();
                    async move { serve_range_file(State(data), headers).await }
                }),
            );

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        let tmp = TempDir::new().unwrap();
        let dl_dir = tmp.path().join("dl");
        let mgr = DownloadManager::new(tmp.path().join("data")).await.unwrap();
        let mut settings = mgr.get_settings().await;
        settings.download_dir = dl_dir.to_string_lossy().to_string();
        settings.auto_categorize = true;
        settings.auto_extract_zip = false;
        settings.disk_space_check = true;
        mgr.update_settings(settings).await.unwrap();

        let created = mgr
            .add_tasks(AddTaskRequest {
                source: format!("http://{addr}/old/bundle.zip"),
                threads: Some(4),
                start_immediately: Some(true),
                ..Default::default()
            })
            .await
            .unwrap();
        let tid = created[0].id.clone();

        // Wait until `.pikrush.part` is created and at least one chunk is written, then pause
        for _ in 0..80 {
            let t = mgr.list_tasks().await.into_iter().find(|x| x.id == tid).unwrap();
            if t.status == TaskStatus::Downloading && t.temp_path.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        mgr.pause_task(&tid).await.unwrap();
        // Now expire the old URL!
        expired_flag.store(true, Ordering::Relaxed);

        // 1. Mismatched-size URL must be safely rejected
        let bad = mgr
            .refresh_task_source(RefreshTaskSourceRequest {
                task_id: tid.clone(),
                new_source: format!("http://{addr}/wrong/bundle.zip"),
                headers: None,
            })
            .await;
        assert!(bad.is_err(), "mismatched Content-Length refresh URL must be rejected");

        // 2. Refresh with fresh valid URL & resume to byte-exact completion!
        mgr.refresh_task_source(RefreshTaskSourceRequest {
            task_id: tid.clone(),
            new_source: format!("http://{addr}/fresh/bundle.zip"),
            headers: None,
        })
        .await
        .unwrap();

        let mut completed_task = None;
        for _ in 0..120 {
            let t = mgr.list_tasks().await.into_iter().find(|x| x.id == tid).unwrap();
            if t.status == TaskStatus::Completed {
                completed_task = Some(t);
                break;
            }
            if t.status == TaskStatus::Error {
                panic!("refreshed task failed: {:?}", t.error_message);
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let done = completed_task.expect("refreshed task did not complete");
        let fp = std::path::PathBuf::from(done.file_path.as_ref().unwrap());
        assert!(
            fp.parent().and_then(|p| p.file_name()).and_then(|s| s.to_str()) == Some("压缩包"),
            "auto_categorize must place .zip inside 压缩包/ subfolder (got {:?})",
            fp
        );
        assert_eq!(tokio::fs::read(&fp).await.unwrap(), *payload);

        // 3. Verify SHA-256 & MD5 checksum calculation + matching
        let csum = mgr.verify_task_checksum(&tid, None).await.unwrap();
        assert_eq!(csum.file_size, payload.len() as u64);
        assert_eq!(csum.sha256.len(), 64);
        assert_eq!(csum.md5.len(), 32);
        let verified = mgr
            .verify_task_checksum(&tid, Some(csum.sha256.to_uppercase()))
            .await
            .unwrap();
        assert_eq!(verified.matched, Some(true));
        assert_eq!(verified.matched_algorithm.as_deref(), Some("SHA-256"));

        // 4. Verify safe ZIP extraction
        let ex = mgr.extract_task_archive(&tid).await.unwrap();
        assert_eq!(ex.extracted_files, 1);
        let extracted_bin = std::path::PathBuf::from(&ex.output_dir).join("hello.bin");
        assert_eq!(tokio::fs::read(&extracted_bin).await.unwrap(), raw_inner);

        // 5. Verify disk_free_bytes is populated in snapshot
        let snap = mgr.snapshot().await;
        assert!(snap.stats.disk_free_bytes > 0);

        mgr.shutdown().await;
    }

    #[tokio::test]
    async fn test_webdav_propfind_listing_and_authenticated_download() {
        use axum::routing::any;
        use base64::Engine as _;

        let expected_auth = format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode("alice:secret123")
        );
        let dav_file_bytes = Arc::new(vec![0x42u8; 512 * 1024]);

        let auth_c1 = expected_auth.clone();
        let auth_c2 = expected_auth.clone();
        let file_c = dav_file_bytes.clone();

        let app = Router::new()
            .route(
                "/dav/",
                any(move |req: axum::http::Request<Body>| {
                    let auth = auth_c1.clone();
                    async move {
                        let got = req
                            .headers()
                            .get(header::AUTHORIZATION)
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("");
                        if got != auth {
                            return (StatusCode::UNAUTHORIZED, "auth required").into_response();
                        }
                        let xml = r#"<?xml version="1.0" encoding="utf-8"?>
                        <D:multistatus xmlns:D="DAV:">
                          <D:response>
                            <D:href>/dav/</D:href>
                            <D:propstat><D:prop><D:resourcetype><D:collection/></D:resourcetype></D:prop></D:propstat>
                          </D:response>
                          <D:response>
                            <D:href>/dav/Movies/</D:href>
                            <D:propstat><D:prop>
                              <D:displayname>Movies</D:displayname>
                              <D:resourcetype><D:collection/></D:resourcetype>
                            </D:prop></D:propstat>
                          </D:response>
                          <D:response>
                            <D:href>/dav/sample.bin</D:href>
                            <D:propstat><D:prop>
                              <D:displayname>sample.bin</D:displayname>
                              <D:resourcetype/>
                              <D:getcontentlength>524288</D:getcontentlength>
                              <D:getlastmodified>Sat, 26 Dec 2026 10:00:00 GMT</D:getlastmodified>
                            </D:prop></D:propstat>
                          </D:response>
                        </D:multistatus>"#;
                        (StatusCode::MULTI_STATUS, xml).into_response()
                    }
                }),
            )
            .route(
                "/dav/sample.bin",
                get(move |headers: HeaderMap| {
                    let auth = auth_c2.clone();
                    let data = file_c.clone();
                    async move {
                        let got = headers
                            .get(header::AUTHORIZATION)
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("");
                        if got != auth {
                            return (StatusCode::UNAUTHORIZED, HeaderMap::new(), Body::empty())
                                .into_response();
                        }
                        serve_range_file(State(data), headers).await.into_response()
                    }
                }),
            );

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        let tmp = TempDir::new().unwrap();
        let dl_dir = tmp.path().join("dl");
        let mgr = DownloadManager::new(tmp.path().join("data")).await.unwrap();
        let mut settings = mgr.get_settings().await;
        settings.download_dir = dl_dir.to_string_lossy().to_string();
        settings.webdav_profiles = vec![WebDavProfile {
            id: "nas-1".into(),
            name: "测试 Alist NAS".into(),
            base_url: format!("http://{addr}/dav"),
            username: "alice".into(),
            password: "secret123".into(),
            root_path: String::new(),
        }];
        mgr.update_settings(settings).await.unwrap();

        let listed = mgr
            .list_webdav(WebDavListRequest {
                profile_id: "nas-1".into(),
                path: "/".into(),
            })
            .await
            .unwrap();
        assert_eq!(listed.entries.len(), 2);
        assert!(listed.entries[0].is_dir && listed.entries[0].name == "Movies");
        assert!(!listed.entries[1].is_dir && listed.entries[1].name == "sample.bin");
        assert_eq!(listed.entries[1].size_bytes, 524_288);

        let tasks = mgr
            .download_webdav_files(WebDavDownloadRequest {
                profile_id: "nas-1".into(),
                paths: vec!["/sample.bin".into()],
                save_dir: None,
            })
            .await
            .unwrap();
        let tid = tasks[0].id.clone();

        let mut done_path = None;
        for _ in 0..100 {
            let t = mgr.list_tasks().await.into_iter().find(|x| x.id == tid).unwrap();
            if t.status == TaskStatus::Completed {
                done_path = t.file_path;
                break;
            }
            if t.status == TaskStatus::Error {
                panic!("webdav download failed: {:?}", t.error_message);
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
        let fp = done_path.expect("webdav download did not complete");
        assert_eq!(tokio::fs::read(fp).await.unwrap(), *dav_file_bytes);

        mgr.shutdown().await;
    }
}
