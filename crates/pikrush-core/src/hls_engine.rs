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
use tokio::sync::watch;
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

const HLS_SEG_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(12);

enum HlsBufferedChunk {
    Ram(bytes::Bytes),
    Spilled(PathBuf),
}

/// Download all HLS segments concurrently using a bounded worker pool (up to 32 workers),
/// 12s per-segment stall timeout, and an in-order streaming RAM stitcher that writes segments
/// directly into a single sequential output file (eliminating hundreds of tiny temp `.seg` files
/// and final disk-to-disk copy passes!).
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

    let stem = base_name
        .trim_end_matches(".m3u8")
        .trim_end_matches(".mp4")
        .trim_end_matches(".ts");
    let raw_ext = if playlist.is_fmp4 { "mp4" } else { "ts" };
    let staged_stitched = temp_dir.join(format!("stitched.{raw_ext}"));

    let worker_count = (threads.clamp(1, 32) as usize).min(total_segs.max(1));
    let max_ram_bytes = (settings.disk_cache_mb.clamp(16, 512) as usize) * 1024 * 1024;
    // Tighter channel capacity + explicit RAM backpressure budget prevents 4K HLS segments from
    // piling up hundreds of MiB inside channel queues when a head-of-line segment stalls.
    let chan_cap = worker_count.clamp(4, 16);
    const RAM_UNIT_BYTES: usize = 64 * 1024;
    let total_ram_permits = (max_ram_bytes / RAM_UNIT_BYTES).max(64);
    let ram_budget = Arc::new(tokio::sync::Semaphore::new(total_ram_permits));
    let next_write_idx_shared = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (seg_tx, mut seg_rx) =
        tokio::sync::mpsc::channel::<(usize, bytes::Bytes, u32)>(chan_cap);

    // Dedicated in-order streaming stitcher: writes segments sequentially straight from RAM
    // into ONE output file as soon as `next_write_idx` arrives (spilling to disk only if
    // out-of-order reorder buffer exceeds `disk_cache_mb`).
    let stitched_for_writer = staged_stitched.clone();
    let spill_dir = temp_dir.clone();
    let ram_budget_writer = ram_budget.clone();
    let next_write_for_writer = next_write_idx_shared.clone();
    let writer_handle = tokio::spawn(async move {
        let out_file = tokio::fs::File::create(&stitched_for_writer).await?;
        let mut out = BufWriter::with_capacity(2 * 1024 * 1024, out_file);
        let mut pending: std::collections::BTreeMap<usize, (HlsBufferedChunk, u32)> =
            std::collections::BTreeMap::new();
        let mut buffered_ram = 0usize;
        let mut next_write_idx = 0usize;
        let mut total_written = 0u64;

        while let Some((idx, data, permits)) = seg_rx.recv().await {
            if idx == next_write_idx {
                out.write_all(&data).await?;
                total_written += data.len() as u64;
                drop(data);
                if permits > 0 {
                    ram_budget_writer.add_permits(permits as usize);
                }
                next_write_idx += 1;
                next_write_for_writer.store(next_write_idx, Ordering::Release);

                while let Some((chunk, p_held)) = pending.remove(&next_write_idx) {
                    match chunk {
                        HlsBufferedChunk::Ram(b) => {
                            buffered_ram = buffered_ram.saturating_sub(b.len());
                            out.write_all(&b).await?;
                            total_written += b.len() as u64;
                            drop(b);
                            if p_held > 0 {
                                ram_budget_writer.add_permits(p_held as usize);
                            }
                        }
                        HlsBufferedChunk::Spilled(p) => {
                            let spilled = tokio::fs::read(&p).await?;
                            out.write_all(&spilled).await?;
                            total_written += spilled.len() as u64;
                            let _ = tokio::fs::remove_file(&p).await;
                        }
                    }
                    next_write_idx += 1;
                    next_write_for_writer.store(next_write_idx, Ordering::Release);
                }
            } else if buffered_ram.saturating_add(data.len()) <= max_ram_bytes {
                buffered_ram += data.len();
                pending.insert(idx, (HlsBufferedChunk::Ram(data), permits));
            } else {
                let spill_path = spill_dir.join(format!("{idx:06}.seg"));
                tokio::fs::write(&spill_path, &data).await?;
                drop(data);
                if permits > 0 {
                    ram_budget_writer.add_permits(permits as usize);
                }
                pending.insert(idx, (HlsBufferedChunk::Spilled(spill_path), 0));
            }
        }

        // Drain any remaining ordered segments
        while let Some((chunk, p_held)) = pending.remove(&next_write_idx) {
            match chunk {
                HlsBufferedChunk::Ram(b) => {
                    out.write_all(&b).await?;
                    total_written += b.len() as u64;
                    drop(b);
                    if p_held > 0 {
                        ram_budget_writer.add_permits(p_held as usize);
                    }
                }
                HlsBufferedChunk::Spilled(p) => {
                    let spilled = tokio::fs::read(&p).await?;
                    out.write_all(&spilled).await?;
                    total_written += spilled.len() as u64;
                    let _ = tokio::fs::remove_file(&p).await;
                }
            }
            next_write_idx += 1;
            next_write_for_writer.store(next_write_idx, Ordering::Release);
        }

        out.flush().await?;
        Ok::<(usize, u64), anyhow::Error>((next_write_idx, total_written))
    });

    const HLS_HEDGE_DELAY: std::time::Duration = std::time::Duration::from_secs(5);
    let shared_urls = Arc::new(all_urls);
    let shared_headers = Arc::new(headers);
    let shared_settings = Arc::new(settings);
    let next_seg_idx = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let completed_segs = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let abort_flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut handles = Vec::with_capacity(worker_count);

    for _ in 0..worker_count {
        let client = client.clone();
        let urls = shared_urls.clone();
        let headers = shared_headers.clone();
        let settings = shared_settings.clone();
        let next_seg_idx = next_seg_idx.clone();
        let next_write_obs = next_write_idx_shared.clone();
        let completed_segs = completed_segs.clone();
        let abort_flag = abort_flag.clone();
        let seg_tx = seg_tx.clone();
        let ram_budget_w = ram_budget.clone();
        let progress = progress.clone();
        let rate_limiter = rate_limiter.clone();
        let mut cancel_rx = cancel_rx.clone();

        handles.push(tokio::spawn(async move {
            loop {
                if *cancel_rx.borrow() || abort_flag.load(Ordering::Acquire) {
                    return Ok(false);
                }
                let idx = next_seg_idx.fetch_add(1, Ordering::Relaxed);
                if idx >= total_segs {
                    return Ok(true);
                }

                let seg_url = &urls[idx];
                let mut seg_headers = (*headers).clone();
                let (eff_seg_url, _) =
                    resolve_accelerated_url(seg_url, &mut seg_headers, &settings);
                let mut attempt = 0u32;

                loop {
                    if *cancel_rx.borrow() || abort_flag.load(Ordering::Acquire) {
                        return Ok(false);
                    }

                    // Hedged request for head-of-line segments: if a critical front segment stalls
                    // past 5s on a congested CDN socket, launch a racing second request immediately.
                    let is_head_of_line =
                        idx <= next_write_obs.load(Ordering::Acquire).saturating_add(4);
                    let fetch_fut = async {
                        let primary = async {
                            let r = apply_custom_headers(client.get(&eff_seg_url), &seg_headers)
                                .send()
                                .await?;
                            if !r.status().is_success() {
                                return Err(anyhow!("HTTP {}", r.status()));
                            }
                            let b = r.bytes().await?;
                            Ok::<bytes::Bytes, anyhow::Error>(b)
                        };
                        if !is_head_of_line {
                            return primary.await;
                        }
                        tokio::pin!(primary);
                        tokio::select! {
                            r = &mut primary => r,
                            _ = tokio::time::sleep(HLS_HEDGE_DELAY) => {
                                let hedge = async {
                                    let r = apply_custom_headers(client.get(&eff_seg_url), &seg_headers)
                                        .send()
                                        .await?;
                                    if !r.status().is_success() {
                                        return Err(anyhow!("HTTP {}", r.status()));
                                    }
                                    let b = r.bytes().await?;
                                    Ok::<bytes::Bytes, anyhow::Error>(b)
                                };
                                tokio::pin!(hedge);
                                tokio::select! {
                                    r1 = &mut primary => match r1 {
                                        Ok(b) => Ok(b),
                                        Err(_) => hedge.await,
                                    },
                                    r2 = &mut hedge => match r2 {
                                        Ok(b) => Ok(b),
                                        Err(_) => primary.await,
                                    },
                                }
                            }
                        }
                    };

                    let res = tokio::select! {
                        _ = cancel_rx.changed() => {
                            if *cancel_rx.borrow() {
                                return Ok(false);
                            }
                            continue;
                        }
                        timed = tokio::time::timeout(HLS_SEG_TIMEOUT, fetch_fut) => timed,
                    };

                    match res {
                        Ok(Ok(bytes)) => {
                            let len = bytes.len() as u64;
                            rate_limiter.acquire(len).await;
                            let dl = progress
                                .downloaded_bytes
                                .fetch_add(len, Ordering::Relaxed)
                                + len;
                            let done = completed_segs.fetch_add(1, Ordering::Relaxed) + 1;
                            let est_total = (dl as f64 / done as f64 * total_segs as f64) as u64;
                            progress.total_bytes.store(est_total.max(dl), Ordering::Relaxed);

                            // Acquire RAM backpressure permits (never deadlock on head-of-line segment!)
                            let is_front_now =
                                idx <= next_write_obs.load(Ordering::Acquire).saturating_add(1);
                            let permits_needed = if is_front_now {
                                0u32
                            } else {
                                ((bytes.len() + RAM_UNIT_BYTES - 1) / RAM_UNIT_BYTES)
                                    .clamp(1, (total_ram_permits / 2).max(1)) as u32
                            };
                            if permits_needed > 0 {
                                match ram_budget_w.acquire_many(permits_needed).await {
                                    Ok(permit) => permit.forget(),
                                    Err(_) => return Err(anyhow!("HLS 内存背压通道已关闭")),
                                }
                            }

                            if seg_tx.send((idx, bytes, permits_needed)).await.is_err() {
                                if permits_needed > 0 {
                                    ram_budget_w.add_permits(permits_needed as usize);
                                }
                                return Err(anyhow!("HLS 写入通道已关闭"));
                            }
                            break;
                        }
                        Ok(Err(e)) => {
                            attempt += 1;
                            if attempt > max_retries {
                                abort_flag.store(true, Ordering::Release);
                                return Err(anyhow!("HLS 分片 #{idx} 下载失败: {e}"));
                            }
                            let backoff =
                                std::time::Duration::from_millis((250 * attempt as u64).min(3_000));
                            tokio::time::sleep(backoff).await;
                        }
                        Err(_) => {
                            attempt += 1;
                            if attempt > max_retries {
                                abort_flag.store(true, Ordering::Release);
                                return Err(anyhow!("HLS 分片 #{idx} 超时 (>12s)"));
                            }
                            let backoff =
                                std::time::Duration::from_millis((250 * attempt as u64).min(3_000));
                            tokio::time::sleep(backoff).await;
                        }
                    }
                }
            }
        }));
    }
    // Drop parent sender so the streaming stitcher exits cleanly once all workers finish
    drop(seg_tx);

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

    let writer_res = writer_handle.await;

    if *cancel_rx.borrow() || paused {
        let _ = tokio::fs::remove_dir_all(&temp_dir).await;
        return Ok(HttpRunOutcome::Paused);
    }
    if let Some(err) = first_err {
        let _ = tokio::fs::remove_dir_all(&temp_dir).await;
        return Err(err);
    }

    let (written_segs, total_written) = match writer_res {
        Ok(Ok(pair)) => pair,
        Ok(Err(e)) => {
            let _ = tokio::fs::remove_dir_all(&temp_dir).await;
            return Err(e);
        }
        Err(e) => {
            let _ = tokio::fs::remove_dir_all(&temp_dir).await;
            return Err(anyhow!("HLS 拼装任务异常退出: {e}"));
        }
    };
    if written_segs != total_segs {
        let _ = tokio::fs::remove_dir_all(&temp_dir).await;
        return Err(anyhow!(
            "HLS 分片不完整 ({written_segs}/{total_segs})"
        ));
    }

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
