pub mod aria2_engine;
pub mod bt_engine;
pub mod hls_engine;
pub mod http_engine;
pub mod manager;
pub mod model;
pub mod ratelimit;
pub mod storage;

pub use manager::{classify_source, extract_clipboard_download_links, DownloadManager};
pub use model::{
    AddTaskRequest, AddTorrentBytesRequest, DownloadTask, EngineSettings, EngineSnapshot,
    GlobalStats, SegmentState, TaskKind, TaskStatus, TorrentFileInfo, TorrentPreviewRequest,
    TorrentPreviewResponse, UpdateTorrentFilesRequest,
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
        assert_eq!(task.segments.len(), 8);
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
        "#;
        let links = extract_clipboard_download_links(sample);
        assert_eq!(links.len(), 4);
        assert!(links[0].starts_with("magnet:?xt=urn:btih:0123456789"));
        assert_eq!(
            links[1],
            "magnet:?xt=urn:btih:abcdef0123456789abcdef0123456789abcdef01"
        );
        assert_eq!(links[2], "https://example.org/releases/debian.iso.torrent");
        assert!(links[3].starts_with("thunder://"));

        // Plain webpage URLs should not trigger false popups
        assert!(extract_clipboard_download_links("https://github.com/tauri-apps/tauri").is_empty());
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
        let snap = mgr.snapshot().await;
        if crate::aria2_engine::find_aria2c_binary(None).is_some() {
            assert_eq!(
                snap.stats.bt_engine_name, "aria2",
                "aria2c should be selected automatically when binary is present"
            );
            assert!(snap.stats.dht_enabled);
            assert!(snap.stats.dht_peers > 0, "auto-synced trackers should be loaded");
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
}
