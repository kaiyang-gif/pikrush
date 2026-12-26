use crate::http_engine::{
    apply_custom_headers, ensure_unique_file_path, finalize_temp_file, resolve_accelerated_url,
    HttpRunOutcome, LiveSegmentProgress,
};
use crate::model::EngineSettings;
use crate::ratelimit::RateLimiter;
use anyhow::{anyhow, Context, Result};
use reqwest::Client;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use tokio::io::{AsyncWriteExt, BufWriter};
use tokio::sync::{watch, Semaphore};
use tracing::{info, warn};
use url::Url;

#[derive(Debug, Clone)]
pub struct HlsPlaylist {
    pub init_segment_url: Option<String>,
    pub segment_urls: Vec<String>,
    pub is_fmp4: bool,
    pub resolution_label: Option<String>,
}

/// Fetch an HLS `.m3u8` URL; if it's a Master Playlist with multiple quality variants,
/// automatically select the HIGHEST resolution / bandwidth variant!
pub async fn resolve_highest_quality_hls(
    client: &Client,
    playlist_url: &str,
    headers: &HashMap<String, String>,
    settings: &EngineSettings,
) -> Result<HlsPlaylist> {
    let mut req_headers = headers.clone();
    let (eff_url, accelerated) = resolve_accelerated_url(playlist_url, &mut req_headers, settings);

    let resp = apply_custom_headers(client.get(&eff_url), &req_headers)
        .send()
        .await
        .with_context(|| format!("获取 m3u8 列表失败: {playlist_url}"))?;

    if !resp.status().is_success() {
        return Err(anyhow!("m3u8 返回异常状态码 {}", resp.status()));
    }

    // Keep original URL as base when proxied via Cloudflare Worker so relative URIs resolve properly
    let final_url = if accelerated {
        Url::parse(playlist_url).unwrap_or_else(|_| resp.url().clone())
    } else {
        resp.url().clone()
    };
    let body = resp.text().await.context("读取 m3u8 内容失败")?;

    // Check if this is a Master Playlist containing multiple `#EXT-X-STREAM-INF` variants
    if body.contains("#EXT-X-STREAM-INF") {
        let mut best_score: u128 = 0;
        let mut best_uri: Option<String> = None;
        let mut best_label: Option<String> = None;

        let lines: Vec<&str> = body.lines().collect();
        let mut i = 0;
        while i < lines.len() {
            let line = lines[i].trim();
            if let Some(attrs) = line.strip_prefix("#EXT-X-STREAM-INF:") {
                let bandwidth = parse_attr_u64(attrs, "BANDWIDTH").unwrap_or(0);
                let (w, h) = parse_resolution(attrs).unwrap_or((0, 0));
                // Prioritize pixel area first, then bandwidth
                let score = (w as u128 * h as u128) * 100_000_000u128 + bandwidth as u128;

                // Find next non-empty, non-comment URI line
                let mut j = i + 1;
                while j < lines.len() {
                    let next = lines[j].trim();
                    if !next.is_empty() && !next.starts_with('#') {
                        if score >= best_score || best_uri.is_none() {
                            best_score = score;
                            best_uri = Some(next.to_string());
                            best_label = if h > 0 {
                                Some(format!("{h}p"))
                            } else if bandwidth > 0 {
                                Some(format!("{}kbps", bandwidth / 1000))
                            } else {
                                None
                            };
                        }
                        break;
                    }
                    j += 1;
                }
                i = j;
            }
            i += 1;
        }

        if let Some(uri) = best_uri {
            let variant_url = final_url
                .join(&uri)
                .with_context(|| format!("解析清晰度子流地址失败: {uri}"))?;
            info!(variant = %variant_url, quality = ?best_label, "Selected highest-resolution HLS variant");
            let mut media =
                fetch_media_playlist(client, variant_url.as_str(), headers, settings).await?;
            media.resolution_label = best_label;
            return Ok(media);
        }
    }

    parse_media_playlist(&final_url, &body)
}

async fn fetch_media_playlist(
    client: &Client,
    url: &str,
    headers: &HashMap<String, String>,
    settings: &EngineSettings,
) -> Result<HlsPlaylist> {
    let mut req_headers = headers.clone();
    let (eff_url, accelerated) = resolve_accelerated_url(url, &mut req_headers, settings);

    let resp = apply_custom_headers(client.get(&eff_url), &req_headers)
        .send()
        .await
        .with_context(|| format!("获取 HLS 分片列表失败: {url}"))?;
    if !resp.status().is_success() {
        return Err(anyhow!("HLS 子流返回状态码 {}", resp.status()));
    }
    let base = if accelerated {
        Url::parse(url).unwrap_or_else(|_| resp.url().clone())
    } else {
        resp.url().clone()
    };
    let body = resp.text().await?;
    parse_media_playlist(&base, &body)
}

fn parse_media_playlist(base_url: &Url, body: &str) -> Result<HlsPlaylist> {
    let mut init_segment_url = None;
    let mut segment_urls = Vec::new();
    let mut is_fmp4 = false;

    for raw in body.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with("#EXT-X-MAP:") {
            if let Some(uri) = parse_quoted_attr(line, "URI") {
                if let Ok(resolved) = base_url.join(&uri) {
                    init_segment_url = Some(resolved.to_string());
                    is_fmp4 = true;
                }
            }
            continue;
        }
        if line.starts_with('#') {
            continue;
        }
        if let Ok(resolved) = base_url.join(line) {
            let s = resolved.to_string();
            if s.to_ascii_lowercase().contains(".m4s") || s.to_ascii_lowercase().contains(".mp4") {
                is_fmp4 = true;
            }
            segment_urls.push(s);
        }
    }

    if segment_urls.is_empty() {
        return Err(anyhow!("未在 m3u8 列表中找到可下载的视频分片"));
    }

    Ok(HlsPlaylist {
        init_segment_url,
        segment_urls,
        is_fmp4,
        resolution_label: None,
    })
}

/// Download all HLS segments concurrently and stitch them into a single playable video file.
#[allow(clippy::too_many_arguments)]
pub async fn run_hls_download(
    client: Client,
    playlist_url: String,
    save_dir: PathBuf,
    base_name: String,
    threads: u32,
    max_retries: u32,
    headers: HashMap<String, String>,
    settings: EngineSettings,
    ffmpeg_bin: Option<PathBuf>,
    progress: Arc<LiveSegmentProgress>,
    rate_limiter: Arc<RateLimiter>,
    cancel_rx: watch::Receiver<bool>,
) -> Result<HttpRunOutcome> {
    tokio::fs::create_dir_all(&save_dir).await?;
    let playlist = resolve_highest_quality_hls(&client, &playlist_url, &headers, &settings).await?;

    let mut all_urls = Vec::with_capacity(playlist.segment_urls.len() + 1);
    if let Some(init_u) = playlist.init_segment_url {
        all_urls.push(init_u);
    }
    all_urls.extend(playlist.segment_urls);

    let total_segs = all_urls.len();
    let cache_root = if !settings.cache_dir.trim().is_empty() {
        PathBuf::from(settings.cache_dir.trim())
    } else {
        save_dir.clone()
    };
    let temp_dir = cache_root.join(format!(
        ".pikrush_hls_{}",
        uuid::Uuid::new_v4().simple()
    ));
    tokio::fs::create_dir_all(&temp_dir).await?;

    let sem = Arc::new(Semaphore::new(threads.clamp(1, 24) as usize));
    let shared_headers = Arc::new(headers);
    let shared_settings = Arc::new(settings);
    let mut handles = Vec::with_capacity(total_segs);

    // Estimate total bytes dynamically as segments complete so UI progress bar moves smoothly
    let completed_segs = Arc::new(std::sync::atomic::AtomicU64::new(0));

    for (idx, seg_url) in all_urls.into_iter().enumerate() {
        let client = client.clone();
        let headers = shared_headers.clone();
        let settings = shared_settings.clone();
        let sem = sem.clone();
        let seg_path = temp_dir.join(format!("{idx:06}.seg"));
        let progress = progress.clone();
        let rate_limiter = rate_limiter.clone();
        let mut cancel_rx = cancel_rx.clone();
        let completed_segs = completed_segs.clone();

        handles.push(tokio::spawn(async move {
            let _permit = sem.acquire_owned().await.map_err(|e| anyhow!("{e}"))?;
            let mut attempt = 0u32;
            let mut seg_headers = (*headers).clone();
            let (eff_seg_url, _) = resolve_accelerated_url(&seg_url, &mut seg_headers, &settings);

            loop {
                if *cancel_rx.borrow() {
                    return Ok(false);
                }

                let send_fut = apply_custom_headers(client.get(&eff_seg_url), &seg_headers).send();
                let resp = tokio::select! {
                    _ = cancel_rx.changed() => if *cancel_rx.borrow() { return Ok(false); } else { continue; },
                    r = send_fut => r,
                };

                let bytes_res = match resp {
                    Ok(r) if r.status().is_success() => r.bytes().await,
                    Ok(r) => {
                        attempt += 1;
                        if attempt > max_retries {
                            return Err(anyhow!("HLS 分片 #{idx} 返回 {}", r.status()));
                        }
                        tokio::time::sleep(std::time::Duration::from_millis(500 * attempt as u64)).await;
                        continue;
                    }
                    Err(e) => {
                        attempt += 1;
                        if attempt > max_retries {
                            return Err(anyhow!("HLS 分片 #{idx} 下载失败: {e}"));
                        }
                        tokio::time::sleep(std::time::Duration::from_millis(500 * attempt as u64)).await;
                        continue;
                    }
                };

                match bytes_res {
                    Ok(bytes) => {
                        rate_limiter.acquire(bytes.len() as u64).await;
                        tokio::fs::write(&seg_path, &bytes).await?;
                        let dl = progress
                            .downloaded_bytes
                            .fetch_add(bytes.len() as u64, Ordering::Relaxed)
                            + bytes.len() as u64;
                        let done = completed_segs.fetch_add(1, Ordering::Relaxed) + 1;
                        let est_total = (dl as f64 / done as f64 * total_segs as f64) as u64;
                        progress.total_bytes.store(est_total.max(dl), Ordering::Relaxed);
                        return Ok(true);
                    }
                    Err(e) => {
                        attempt += 1;
                        if attempt > max_retries {
                            return Err(anyhow!("读取 HLS 分片 #{idx} 失败: {e}"));
                        }
                        tokio::time::sleep(std::time::Duration::from_millis(500 * attempt as u64)).await;
                    }
                }
            }
        }));
    }

    let mut first_err: Option<anyhow::Error> = None;
    let mut paused = false;

    for h in handles {
        match h.await {
            Ok(Ok(true)) => {}
            Ok(Ok(false)) => paused = true,
            Ok(Err(e)) => {
                if first_err.is_none() {
                    first_err = Some(e);
                }
            }
            Err(e) => {
                if first_err.is_none() {
                    first_err = Some(anyhow!("HLS worker panic: {e}"));
                }
            }
        }
    }

    if *cancel_rx.borrow() || paused {
        let _ = tokio::fs::remove_dir_all(&temp_dir).await;
        return Ok(HttpRunOutcome::Paused);
    }
    if let Some(err) = first_err {
        let _ = tokio::fs::remove_dir_all(&temp_dir).await;
        return Err(err);
    }

    // Stitch downloaded segments in exact order using a 1 MiB write buffer inside temp_dir
    let stem = base_name
        .trim_end_matches(".m3u8")
        .trim_end_matches(".mp4")
        .trim_end_matches(".ts");
    let raw_ext = if playlist.is_fmp4 { "mp4" } else { "ts" };
    let staged_stitched = temp_dir.join(format!("stitched.{raw_ext}"));

    let out_file = tokio::fs::File::create(&staged_stitched).await?;
    let mut out = BufWriter::with_capacity(1024 * 1024, out_file);
    let mut total_written = 0u64;
    for idx in 0..total_segs {
        let seg_path = temp_dir.join(format!("{idx:06}.seg"));
        let data = tokio::fs::read(&seg_path).await?;
        out.write_all(&data).await?;
        total_written += data.len() as u64;
    }
    out.flush().await?;
    drop(out);

    let stitched_path = ensure_unique_file_path(&save_dir, &format!("{stem}.{raw_ext}"));
    finalize_temp_file(&staged_stitched, &stitched_path).await?;
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;

    // If it's a .ts stream and `ffmpeg` is available (auto-provisioned or system PATH), remux losslessly to .mp4
    let final_path = if raw_ext == "ts" {
        let mp4_path = ensure_unique_file_path(&save_dir, &format!("{stem}.mp4"));
        if try_ffmpeg_remux(&stitched_path, &mp4_path, ffmpeg_bin.as_deref()).await {
            let _ = tokio::fs::remove_file(&stitched_path).await;
            mp4_path
        } else {
            stitched_path
        }
    } else {
        stitched_path
    };

    let final_len = tokio::fs::metadata(&final_path)
        .await
        .map(|m| m.len())
        .unwrap_or(total_written);
    progress.total_bytes.store(final_len, Ordering::Relaxed);
    progress.downloaded_bytes.store(final_len, Ordering::Relaxed);

    Ok(HttpRunOutcome::Completed {
        file_path: final_path,
        total_bytes: final_len,
    })
}

fn build_ffmpeg_cmd(ffmpeg_bin: Option<&Path>) -> tokio::process::Command {
    #[allow(unused_mut)]
    let mut cmd = match ffmpeg_bin {
        Some(path) => tokio::process::Command::new(path),
        None => tokio::process::Command::new("ffmpeg"),
    };
    #[cfg(target_os = "windows")]
    {
        cmd.creation_flags(0x0800_0000);
    }
    cmd
}

/// Try lossless ffmpeg remux (`-c copy`) for TS -> MP4 or DASH video + audio merge.
pub async fn try_ffmpeg_remux(input: &Path, output: &Path, ffmpeg_bin: Option<&Path>) -> bool {
    let status = build_ffmpeg_cmd(ffmpeg_bin)
        .args(["-y", "-v", "error", "-i"])
        .arg(input)
        .args(["-c", "copy", "-movflags", "+faststart"])
        .arg(output)
        .status()
        .await;

    matches!(status, Ok(s) if s.success())
}

pub async fn try_ffmpeg_merge_av(
    video: &Path,
    audio: &Path,
    output: &Path,
    ffmpeg_bin: Option<&Path>,
) -> bool {
    let status = build_ffmpeg_cmd(ffmpeg_bin)
        .args(["-y", "-v", "error", "-i"])
        .arg(video)
        .args(["-i"])
        .arg(audio)
        .args(["-c", "copy", "-movflags", "+faststart"])
        .arg(output)
        .status()
        .await;

    if matches!(status, Ok(s) if s.success()) {
        true
    } else {
        warn!("ffmpeg not found or merge failed; keeping downloaded video/audio files");
        false
    }
}

fn parse_attr_u64(attrs: &str, key: &str) -> Option<u64> {
    let prefix = format!("{key}=");
    for part in attrs.split(',') {
        let p = part.trim();
        if let Some(val) = p.strip_prefix(&prefix) {
            return val.trim_matches('"').parse::<u64>().ok();
        }
    }
    None
}

fn parse_resolution(attrs: &str) -> Option<(u64, u64)> {
    for part in attrs.split(',') {
        let p = part.trim();
        if let Some(val) = p.strip_prefix("RESOLUTION=") {
            let mut it = val.trim_matches('"').split('x');
            let w = it.next()?.parse::<u64>().ok()?;
            let h = it.next()?.parse::<u64>().ok()?;
            return Some((w, h));
        }
    }
    None
}

fn parse_quoted_attr(line: &str, key: &str) -> Option<String> {
    let needle = format!("{key}=\"");
    let pos = line.find(&needle)?;
    let rest = &line[pos + needle.len()..];
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}
