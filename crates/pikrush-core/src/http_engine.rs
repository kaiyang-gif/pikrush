use crate::model::{EngineSettings, SegmentState};
use crate::ratelimit::RateLimiter;
use anyhow::{anyhow, Context, Result};
use percent_encoding::percent_decode_str;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use reqwest::{header, Client, RequestBuilder, StatusCode};
use std::collections::HashMap;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::fs::OpenOptions;
use tokio::io::{AsyncSeekExt, AsyncWriteExt, SeekFrom};
use tokio::sync::{watch, Mutex};
use tracing::{debug, warn};
use url::Url;

const MIN_CHUNK_BYTES: u64 = 128 * 1024; // 128 KiB minimum per thread

#[derive(Debug, Clone)]
pub struct HttpProbeInfo {
    pub final_url: String,
    pub file_name: String,
    pub total_bytes: u64,
    pub supports_range: bool,
}

#[derive(Debug)]
pub enum HttpRunOutcome {
    Completed { file_path: PathBuf, total_bytes: u64 },
    Paused,
}

pub struct LiveSegmentProgress {
    pub segments: Mutex<Vec<SegmentState>>,
    pub downloaded_bytes: AtomicU64,
    pub total_bytes: AtomicU64,
}

impl LiveSegmentProgress {
    pub fn new(segments: Vec<SegmentState>, total_bytes: u64) -> Self {
        let downloaded: u64 = segments.iter().map(|s| s.downloaded).sum();
        Self {
            segments: Mutex::new(segments),
            downloaded_bytes: AtomicU64::new(downloaded),
            total_bytes: AtomicU64::new(total_bytes),
        }
    }
}

pub fn build_http_client(user_agent: &str) -> Result<Client> {
    let mut default_headers = HeaderMap::new();
    default_headers.insert(header::ACCEPT, HeaderValue::from_static("*/*"));
    default_headers.insert(
        header::ACCEPT_LANGUAGE,
        HeaderValue::from_static("zh-CN,zh;q=0.9,en-US;q=0.8,en;q=0.7"),
    );

    Client::builder()
        .user_agent(user_agent)
        .default_headers(default_headers)
        .connect_timeout(Duration::from_secs(20))
        .pool_max_idle_per_host(64)
        .tcp_nodelay(true)
        .redirect(reqwest::redirect::Policy::limited(12))
        .build()
        .context("failed to build reqwest HTTP client")
}

pub fn apply_custom_headers(
    mut req: RequestBuilder,
    custom: &HashMap<String, String>,
) -> RequestBuilder {
    for (k, v) in custom {
        let k_trim = k.trim();
        let v_trim = v.trim();
        if k_trim.is_empty() || v_trim.is_empty() {
            continue;
        }
        if let (Ok(name), Ok(val)) = (
            HeaderName::from_bytes(k_trim.as_bytes()),
            HeaderValue::from_str(v_trim),
        ) {
            req = req.header(name, val);
        }
    }
    req
}

fn is_local_or_private_host(host: &str) -> bool {
    let h = host.trim_matches(['[', ']']).to_ascii_lowercase();
    if h == "localhost" || h.ends_with(".localhost") || h.ends_with(".local") {
        return true;
    }
    if let Ok(ip) = h.parse::<IpAddr>() {
        return match ip {
            IpAddr::V4(v4) => {
                v4.is_loopback()
                    || v4.is_private()
                    || v4.is_link_local()
                    || v4.is_unspecified()
            }
            IpAddr::V6(v6) => v6.is_loopback() || v6.is_unspecified(),
        };
    }
    false
}

/// Transparently route matching overseas HTTP/HTTPS URLs through the user's free Cloudflare Worker.
/// Returns `(effective_request_url, was_accelerated)`.
pub fn resolve_accelerated_url(
    original_url: &str,
    headers: &mut HashMap<String, String>,
    settings: &EngineSettings,
) -> (String, bool) {
    let worker_raw = settings.cf_worker_url.trim().trim_end_matches('/');
    if worker_raw.is_empty() || settings.cf_worker_mode == "off" {
        return (original_url.to_string(), false);
    }

    let Ok(mut worker_url) = Url::parse(worker_raw) else {
        return (original_url.to_string(), false);
    };
    if !matches!(worker_url.scheme(), "http" | "https") {
        return (original_url.to_string(), false);
    }

    let Ok(target_url) = Url::parse(original_url) else {
        return (original_url.to_string(), false);
    };
    if !matches!(target_url.scheme(), "http" | "https") {
        return (original_url.to_string(), false);
    }

    let Some(target_host) = target_url.host_str().map(|s| s.to_ascii_lowercase()) else {
        return (original_url.to_string(), false);
    };

    // Never double-wrap requests already pointed at the worker host+port
    if worker_url
        .host_str()
        .map(|wh| wh.eq_ignore_ascii_case(&target_host))
        .unwrap_or(false)
        && worker_url.port_or_known_default() == target_url.port_or_known_default()
    {
        return (original_url.to_string(), false);
    }

    let matched = match settings.cf_worker_mode.as_str() {
        "all" => !is_local_or_private_host(&target_host),
        "domains" => {
            let allow_explicit_local = settings
                .cf_worker_domains
                .split(|c: char| c == ',' || c == ';' || c.is_whitespace())
                .map(|s| s.trim().trim_start_matches("*.").to_ascii_lowercase())
                .filter(|s| !s.is_empty())
                .any(|rule| target_host == rule || target_host.ends_with(&format!(".{rule}")));
            allow_explicit_local
        }
        _ => false,
    };

    if !matched {
        return (original_url.to_string(), false);
    }

    worker_url.query_pairs_mut().append_pair("url", original_url);
    let token = settings.cf_worker_token.trim();
    if !token.is_empty() {
        headers.insert("X-PikRush-Token".to_string(), token.to_string());
    }

    (worker_url.to_string(), true)
}

pub async fn probe_http_target(
    client: &Client,
    url: &str,
    preferred_name: Option<&str>,
    custom_headers: &HashMap<String, String>,
) -> Result<HttpProbeInfo> {
    let mut final_url = url.to_string();
    let mut total_bytes = 0u64;
    let mut supports_range = false;
    let mut cd_filename: Option<String> = None;

    // 1. Try HEAD first (many CDNs succeed immediately; some reject HEAD with 403/405)
    if let Ok(resp) = apply_custom_headers(client.head(url), custom_headers)
        .send()
        .await
    {
        if resp.status().is_success() {
            final_url = resp.url().to_string();
            if let Some(len) = resp.content_length() {
                total_bytes = len;
            }
            if let Some(ar) = resp.headers().get(header::ACCEPT_RANGES) {
                if let Ok(v) = ar.to_str() {
                    if v.eq_ignore_ascii_case("bytes") {
                        supports_range = true;
                    }
                }
            }
            if let Some(cd) = resp.headers().get(header::CONTENT_DISPOSITION) {
                if let Ok(v) = cd.to_str() {
                    cd_filename = parse_content_disposition_filename(v);
                }
            }
        }
    }

    // 2. If HEAD didn't confirm range or length, probe with GET Range: bytes=0-0
    if !supports_range || total_bytes == 0 {
        let resp = apply_custom_headers(
            client.get(&final_url).header(header::RANGE, "bytes=0-0"),
            custom_headers,
        )
        .send()
        .await
        .with_context(|| format!("failed to connect to {final_url}"))?;

        if resp.status().is_success() || resp.status() == StatusCode::PARTIAL_CONTENT {
            final_url = resp.url().to_string();

            if cd_filename.is_none() {
                if let Some(cd) = resp.headers().get(header::CONTENT_DISPOSITION) {
                    if let Ok(v) = cd.to_str() {
                        cd_filename = parse_content_disposition_filename(v);
                    }
                }
            }

            if resp.status() == StatusCode::PARTIAL_CONTENT {
                supports_range = true;
                if let Some(cr) = resp.headers().get(header::CONTENT_RANGE) {
                    if let Ok(v) = cr.to_str() {
                        if let Some(total) = parse_content_range_total(v) {
                            total_bytes = total;
                        }
                    }
                }
            } else if total_bytes == 0 {
                if let Some(len) = resp.content_length() {
                    total_bytes = len;
                }
                if let Some(ar) = resp.headers().get(header::ACCEPT_RANGES) {
                    if let Ok(v) = ar.to_str() {
                        if v.eq_ignore_ascii_case("bytes") {
                            supports_range = true;
                        }
                    }
                }
            }
        } else if matches!(
            resp.status(),
            StatusCode::RANGE_NOT_SATISFIABLE | StatusCode::FORBIDDEN | StatusCode::BAD_REQUEST
        ) {
            // Some strict video/file CDNs reject Range: bytes=0-0 probes; fall back to plain GET probe
            let plain = apply_custom_headers(client.get(&final_url), custom_headers)
                .send()
                .await
                .with_context(|| format!("failed to connect to {final_url}"))?;
            if !plain.status().is_success() {
                return Err(anyhow!("HTTP server returned status {}", plain.status()));
            }
            final_url = plain.url().to_string();
            if let Some(len) = plain.content_length() {
                total_bytes = len;
            }
            if let Some(ar) = plain.headers().get(header::ACCEPT_RANGES) {
                if let Ok(v) = ar.to_str() {
                    if v.eq_ignore_ascii_case("bytes") {
                        supports_range = true;
                    }
                }
            }
            if cd_filename.is_none() {
                if let Some(cd) = plain.headers().get(header::CONTENT_DISPOSITION) {
                    if let Ok(v) = cd.to_str() {
                        cd_filename = parse_content_disposition_filename(v);
                    }
                }
            }
        } else {
            return Err(anyhow!("HTTP server returned status {}", resp.status()));
        }
    }

    let raw_name = preferred_name
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.to_string())
        .or(cd_filename)
        .or_else(|| filename_from_url(&final_url))
        .unwrap_or_else(|| format!("download_{}.bin", chrono::Utc::now().timestamp()));

    let file_name = sanitize_filename(&raw_name);

    Ok(HttpProbeInfo {
        final_url,
        file_name,
        total_bytes,
        supports_range,
    })
}

pub fn build_segments(total_bytes: u64, requested_threads: u32, supports_range: bool) -> Vec<SegmentState> {
    if !supports_range || total_bytes == 0 {
        return Vec::new();
    }

    let max_by_size = (total_bytes / MIN_CHUNK_BYTES).max(1) as u32;
    let count = requested_threads.clamp(1, 64).min(max_by_size);

    let chunk_size = total_bytes / count as u64;
    let mut segments = Vec::with_capacity(count as usize);

    for i in 0..count {
        let start = i as u64 * chunk_size;
        let end = if i == count - 1 {
            total_bytes - 1
        } else {
            (i as u64 + 1) * chunk_size - 1
        };
        segments.push(SegmentState {
            id: i,
            start,
            end,
            downloaded: 0,
            completed: false,
        });
    }

    segments
}

pub fn part_path_for(target: &Path) -> PathBuf {
    let mut os = target.as_os_str().to_os_string();
    os.push(".pikrush.part");
    PathBuf::from(os)
}

pub fn ensure_unique_file_path(dir: &Path, file_name: &str) -> PathBuf {
    let candidate = dir.join(file_name);
    if !candidate.exists() && !part_path_for(&candidate).exists() {
        return candidate;
    }

    let path = Path::new(file_name);
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("download");
    let ext = path.extension().and_then(|s| s.to_str());

    for n in 1..10_000 {
        let name = match ext {
            Some(e) => format!("{stem} ({n}).{e}"),
            None => format!("{stem} ({n})"),
        };
        let next = dir.join(name);
        if !next.exists() && !part_path_for(&next).exists() {
            return next;
        }
    }

    dir.join(format!("{}_{}", chrono::Utc::now().timestamp_millis(), file_name))
}

#[allow(clippy::too_many_arguments)]
pub async fn run_http_download(
    client: Client,
    url: String,
    target_path: PathBuf,
    total_bytes: u64,
    supports_range: bool,
    max_retries: u32,
    custom_headers: HashMap<String, String>,
    progress: Arc<LiveSegmentProgress>,
    rate_limiter: Arc<RateLimiter>,
    cancel_rx: watch::Receiver<bool>,
) -> Result<HttpRunOutcome> {
    if let Some(parent) = target_path.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .with_context(|| format!("failed to create save directory {}", parent.display()))?;
    }

    let part_path = part_path_for(&target_path);

    if supports_range && total_bytes > 0 {
        let segments_snapshot = progress.segments.lock().await.clone();
        if !segments_snapshot.is_empty() {
            {
                let file = OpenOptions::new()
                    .create(true)
                    .read(true)
                    .write(true)
                    .open(&part_path)
                    .await
                    .with_context(|| format!("failed to open part file {}", part_path.display()))?;

                let meta = file.metadata().await?;
                if meta.len() != total_bytes {
                    file.set_len(total_bytes).await?;
                }
            }

            let shared_headers = Arc::new(custom_headers.clone());
            let mut handles = Vec::new();
            for (idx, seg) in segments_snapshot.into_iter().enumerate() {
                if seg.completed || seg.current_offset() > seg.end {
                    continue;
                }
                let client = client.clone();
                let url = url.clone();
                let part_path = part_path.clone();
                let headers = shared_headers.clone();
                let progress = progress.clone();
                let rate_limiter = rate_limiter.clone();
                let cancel_rx = cancel_rx.clone();

                handles.push(tokio::spawn(async move {
                    download_segment_worker(
                        client,
                        url,
                        part_path,
                        idx,
                        seg,
                        total_bytes,
                        max_retries,
                        headers,
                        progress,
                        rate_limiter,
                        cancel_rx,
                    )
                    .await
                }));
            }

            let mut first_err: Option<anyhow::Error> = None;
            let mut paused = false;

            for handle in handles {
                match handle.await {
                    Ok(Ok(true)) => {}
                    Ok(Ok(false)) => paused = true,
                    Ok(Err(e)) => {
                        if first_err.is_none() {
                            first_err = Some(e);
                        }
                    }
                    Err(join_err) => {
                        if first_err.is_none() {
                            first_err = Some(anyhow!("segment worker panicked: {join_err}"));
                        }
                    }
                }
            }

            if *cancel_rx.borrow() || paused {
                return Ok(HttpRunOutcome::Paused);
            }
            if let Some(err) = first_err {
                return Err(err);
            }

            tokio::fs::rename(&part_path, &target_path)
                .await
                .with_context(|| {
                    format!(
                        "failed to finalize {} -> {}",
                        part_path.display(),
                        target_path.display()
                    )
                })?;

            return Ok(HttpRunOutcome::Completed {
                file_path: target_path,
                total_bytes,
            });
        }
    }

    download_single_stream(
        client,
        url,
        part_path,
        target_path,
        max_retries,
        custom_headers,
        progress,
        rate_limiter,
        cancel_rx,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn download_segment_worker(
    client: Client,
    url: String,
    part_path: PathBuf,
    seg_idx: usize,
    mut seg: SegmentState,
    total_bytes: u64,
    max_retries: u32,
    custom_headers: Arc<HashMap<String, String>>,
    progress: Arc<LiveSegmentProgress>,
    rate_limiter: Arc<RateLimiter>,
    mut cancel_rx: watch::Receiver<bool>,
) -> Result<bool> {
    let mut attempt = 0u32;

    loop {
        if *cancel_rx.borrow() {
            return Ok(false);
        }

        let start_pos = seg.current_offset();
        if start_pos > seg.end {
            let mut lock = progress.segments.lock().await;
            if let Some(s) = lock.get_mut(seg_idx) {
                s.completed = true;
            }
            return Ok(true);
        }

        let range_header = format!("bytes={start_pos}-{}", seg.end);
        debug!("segment {} requesting {}", seg.id, range_header);

        let send_fut = apply_custom_headers(
            client.get(&url).header(header::RANGE, range_header),
            &custom_headers,
        )
        .send();
        let resp = tokio::select! {
            _ = cancel_rx.changed() => {
                if *cancel_rx.borrow() {
                    return Ok(false);
                }
                continue;
            }
            res = send_fut => res,
        };

        let mut resp = match resp {
            Ok(r) => r,
            Err(e) => {
                attempt += 1;
                if attempt > max_retries {
                    return Err(anyhow!(
                        "segment {} request failed after {max_retries} retries: {e}",
                        seg.id
                    ));
                }
                warn!("segment {} retry {}/{}: {}", seg.id, attempt, max_retries, e);
                let backoff = Duration::from_millis((500u64 * (1u64 << attempt.min(5))).min(15_000));
                tokio::select! {
                    _ = cancel_rx.changed() => if *cancel_rx.borrow() { return Ok(false); },
                    _ = tokio::time::sleep(backoff) => {}
                }
                continue;
            }
        };

        let status = resp.status();
        let valid_status = status == StatusCode::PARTIAL_CONTENT
            || (status == StatusCode::OK && start_pos == 0 && seg.end + 1 == total_bytes);

        if !valid_status {
            attempt += 1;
            if attempt > max_retries {
                return Err(anyhow!("segment {} unexpected HTTP status {}", seg.id, status));
            }
            let backoff = Duration::from_millis((600u64 * attempt as u64).min(10_000));
            tokio::select! {
                _ = cancel_rx.changed() => if *cancel_rx.borrow() { return Ok(false); },
                _ = tokio::time::sleep(backoff) => {}
            }
            continue;
        }

        let mut file = OpenOptions::new()
            .write(true)
            .open(&part_path)
            .await
            .with_context(|| format!("segment {} failed to open part file", seg.id))?;
        file.seek(SeekFrom::Start(start_pos)).await?;

        let mut write_pos = start_pos;
        let seg_limit = seg.end + 1;
        let mut chunk_err: Option<anyhow::Error> = None;

        while write_pos < seg_limit {
            if *cancel_rx.borrow() {
                file.flush().await.ok();
                return Ok(false);
            }

            let next_chunk = tokio::select! {
                _ = cancel_rx.changed() => {
                    if *cancel_rx.borrow() {
                        file.flush().await.ok();
                        return Ok(false);
                    }
                    continue;
                }
                c = resp.chunk() => c,
            };

            match next_chunk {
                Ok(Some(bytes)) => {
                    if bytes.is_empty() {
                        continue;
                    }
                    let remaining = (seg_limit - write_pos) as usize;
                    let slice = &bytes[..bytes.len().min(remaining)];
                    rate_limiter.acquire(slice.len() as u64).await;
                    file.write_all(slice).await?;

                    let written = slice.len() as u64;
                    write_pos += written;
                    seg.downloaded += written;
                    progress.downloaded_bytes.fetch_add(written, Ordering::Relaxed);

                    let mut lock = progress.segments.lock().await;
                    if let Some(s) = lock.get_mut(seg_idx) {
                        s.downloaded = seg.downloaded;
                    }
                    attempt = 0;
                }
                Ok(None) => {
                    if write_pos < seg_limit {
                        chunk_err = Some(anyhow!(
                            "segment {} stream ended early at {}/{}",
                            seg.id,
                            write_pos,
                            seg_limit
                        ));
                    }
                    break;
                }
                Err(e) => {
                    chunk_err = Some(anyhow!("segment {} read error: {e}", seg.id));
                    break;
                }
            }
        }

        file.flush().await?;

        if let Some(err) = chunk_err {
            attempt += 1;
            if attempt > max_retries {
                return Err(err);
            }
            warn!("segment {} retrying after error ({}/{}): {}", seg.id, attempt, max_retries, err);
            let backoff = Duration::from_millis((500u64 * (1u64 << attempt.min(5))).min(15_000));
            tokio::select! {
                _ = cancel_rx.changed() => if *cancel_rx.borrow() { return Ok(false); },
                _ = tokio::time::sleep(backoff) => {}
            }
            continue;
        }

        let mut lock = progress.segments.lock().await;
        if let Some(s) = lock.get_mut(seg_idx) {
            s.downloaded = seg.total_len();
            s.completed = true;
        }
        return Ok(true);
    }
}

#[allow(clippy::too_many_arguments)]
async fn download_single_stream(
    client: Client,
    url: String,
    part_path: PathBuf,
    target_path: PathBuf,
    max_retries: u32,
    custom_headers: HashMap<String, String>,
    progress: Arc<LiveSegmentProgress>,
    rate_limiter: Arc<RateLimiter>,
    mut cancel_rx: watch::Receiver<bool>,
) -> Result<HttpRunOutcome> {
    let mut attempt = 0u32;

    loop {
        if *cancel_rx.borrow() {
            return Ok(HttpRunOutcome::Paused);
        }

        progress.downloaded_bytes.store(0, Ordering::Relaxed);

        let resp = tokio::select! {
            _ = cancel_rx.changed() => {
                if *cancel_rx.borrow() {
                    return Ok(HttpRunOutcome::Paused);
                }
                continue;
            }
            r = apply_custom_headers(client.get(&url), &custom_headers).send() => r,
        };

        let mut resp = match resp {
            Ok(r) if r.status().is_success() => r,
            Ok(r) => {
                attempt += 1;
                if attempt > max_retries {
                    return Err(anyhow!("HTTP server returned {}", r.status()));
                }
                tokio::time::sleep(Duration::from_millis(800 * attempt as u64)).await;
                continue;
            }
            Err(e) => {
                attempt += 1;
                if attempt > max_retries {
                    return Err(anyhow!("HTTP request failed: {e}"));
                }
                tokio::time::sleep(Duration::from_millis(800 * attempt as u64)).await;
                continue;
            }
        };

        if let Some(len) = resp.content_length() {
            progress.total_bytes.store(len, Ordering::Relaxed);
        }

        let mut file = OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .open(&part_path)
            .await?;

        let mut written_total = 0u64;
        let mut stream_err: Option<anyhow::Error> = None;

        loop {
            if *cancel_rx.borrow() {
                file.flush().await.ok();
                return Ok(HttpRunOutcome::Paused);
            }

            let next = tokio::select! {
                _ = cancel_rx.changed() => {
                    if *cancel_rx.borrow() {
                        file.flush().await.ok();
                        return Ok(HttpRunOutcome::Paused);
                    }
                    continue;
                }
                c = resp.chunk() => c,
            };

            match next {
                Ok(Some(bytes)) => {
                    rate_limiter.acquire(bytes.len() as u64).await;
                    file.write_all(&bytes).await?;
                    written_total += bytes.len() as u64;
                    progress.downloaded_bytes.store(written_total, Ordering::Relaxed);
                }
                Ok(None) => break,
                Err(e) => {
                    stream_err = Some(anyhow!("stream read failed: {e}"));
                    break;
                }
            }
        }

        file.flush().await?;

        if let Some(err) = stream_err {
            attempt += 1;
            if attempt > max_retries {
                return Err(err);
            }
            tokio::time::sleep(Duration::from_millis(800 * attempt as u64)).await;
            continue;
        }

        progress.total_bytes.store(written_total, Ordering::Relaxed);
        tokio::fs::rename(&part_path, &target_path).await?;
        return Ok(HttpRunOutcome::Completed {
            file_path: target_path,
            total_bytes: written_total,
        });
    }
}

fn parse_content_range_total(header_val: &str) -> Option<u64> {
    let slash = header_val.rfind('/')?;
    let total_str = header_val[slash + 1..].trim();
    if total_str == "*" {
        return None;
    }
    total_str.parse::<u64>().ok()
}

fn parse_content_disposition_filename(header_val: &str) -> Option<String> {
    for part in header_val.split(';') {
        let trimmed = part.trim();
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("filename*=") {
            let val = trimmed[10..].trim().trim_matches('"');
            if let Some(idx) = val.find("''") {
                let encoded = &val[idx + 2..];
                if let Ok(decoded) = percent_decode_str(encoded).decode_utf8() {
                    let s = decoded.trim().to_string();
                    if !s.is_empty() {
                        return Some(s);
                    }
                }
            }
        }
    }
    for part in header_val.split(';') {
        let trimmed = part.trim();
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("filename=") {
            let val = trimmed[9..].trim().trim_matches('"').trim();
            if !val.is_empty() {
                return Some(val.to_string());
            }
        }
    }
    None
}

fn filename_from_url(url_str: &str) -> Option<String> {
    let parsed = Url::parse(url_str).ok()?;
    let seg = parsed.path_segments().and_then(|mut s| s.next_back()).unwrap_or("");
    let decoded = percent_decode_str(seg)
        .decode_utf8()
        .ok()
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    if !decoded.is_empty() && decoded != "/" {
        return Some(decoded);
    }
    // If proxied through a Cloudflare Worker (`https://worker.dev/?url=https%3A%2F%2F...`),
    // extract filename from the inner original URL.
    for (k, v) in parsed.query_pairs() {
        if k == "url" && !v.trim().is_empty() {
            if let Ok(inner) = Url::parse(v.trim()) {
                if let Some(inner_seg) = inner.path_segments().and_then(|mut s| s.next_back()) {
                    if let Ok(inner_dec) = percent_decode_str(inner_seg).decode_utf8() {
                        let clean = inner_dec.trim().to_string();
                        if !clean.is_empty() && clean != "/" {
                            return Some(clean);
                        }
                    }
                }
            }
        }
    }
    None
}

pub fn sanitize_filename(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '\0' => '_',
            _ => c,
        })
        .collect();
    let trimmed = cleaned.trim().trim_matches('.');
    if trimmed.is_empty() {
        format!("download_{}.bin", chrono::Utc::now().timestamp())
    } else {
        trimmed.to_string()
    }
}
