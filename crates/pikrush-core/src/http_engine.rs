use crate::model::{EngineSettings, SegmentState};
use crate::ratelimit::RateLimiter;
use anyhow::{anyhow, Context, Result};
use percent_encoding::percent_decode_str;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use reqwest::{header, Client, RequestBuilder, StatusCode};
use std::collections::HashMap;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};
use tokio::fs::OpenOptions;
use tokio::io::{AsyncSeekExt, AsyncWriteExt, BufReader, BufWriter, SeekFrom};
use tokio::sync::watch;
use tracing::{debug, info, warn};
use url::Url;

const MIN_CHUNK_BYTES: u64 = 128 * 1024; // 128 KiB minimum per thread
const MIN_STEAL_REMAINING_BYTES: u64 = 1024 * 1024; // 1 MiB minimum remaining to trigger dynamic work stealing
const SUB_SLICE_BYTES: usize = 64 * 1024; // 64 KiB write granularity -> mathematically race-free with >= 512 KiB steals
const PERIODIC_FLUSH_INTERVAL: Duration = Duration::from_secs(3);
const CHUNK_IDLE_TIMEOUT: Duration = Duration::from_secs(25);

#[derive(Debug, Clone)]
pub struct HttpProbeInfo {
    pub final_url: String,
    pub file_name: String,
    pub total_bytes: u64,
    pub supports_range: bool,
    /// Exact headers that succeeded during probe (may be stripped if server rejected Cookie/Origin with 403).
    pub effective_headers: HashMap<String, String>,
}

#[derive(Debug)]
pub enum HttpRunOutcome {
    Completed { file_path: PathBuf, total_bytes: u64 },
    Paused,
}

pub(crate) struct AtomicSegmentSlot {
    id: u32,
    start: u64,
    end: AtomicU64,
    downloaded: AtomicU64,
    completed: AtomicBool,
}

impl AtomicSegmentSlot {
    fn current_offset(&self) -> u64 {
        self.start.saturating_add(self.downloaded.load(Ordering::Acquire))
    }

    fn current_end(&self) -> u64 {
        self.end.load(Ordering::Acquire)
    }

    fn current_total_len(&self) -> u64 {
        let end = self.current_end();
        if end >= self.start {
            end - self.start + 1
        } else {
            0
        }
    }
}

/// Lock-free progress tracker with Dynamic Work Stealing across concurrent HTTP segment workers.
/// Hot-path writes touch only per-slot atomics (zero mutex contention on gigabit links).
pub struct LiveSegmentProgress {
    slots: RwLock<Vec<Arc<AtomicSegmentSlot>>>,
    steal_guard: Mutex<()>,
    pub downloaded_bytes: AtomicU64,
    pub total_bytes: AtomicU64,
    pub stolen_segments: AtomicU64,
}

impl LiveSegmentProgress {
    pub fn new(segments: Vec<SegmentState>, total_bytes: u64) -> Self {
        let downloaded: u64 = segments.iter().map(|s| s.downloaded).sum();
        let slots = segments
            .into_iter()
            .map(|s| {
                Arc::new(AtomicSegmentSlot {
                    id: s.id,
                    start: s.start,
                    end: AtomicU64::new(s.end),
                    downloaded: AtomicU64::new(s.downloaded),
                    completed: AtomicBool::new(s.completed),
                })
            })
            .collect();
        Self {
            slots: RwLock::new(slots),
            steal_guard: Mutex::new(()),
            downloaded_bytes: AtomicU64::new(downloaded),
            total_bytes: AtomicU64::new(total_bytes),
            stolen_segments: AtomicU64::new(0),
        }
    }

    pub fn snapshot_segments(&self) -> Vec<SegmentState> {
        let guard = self.slots.read().unwrap_or_else(|e| e.into_inner());
        guard
            .iter()
            .map(|s| SegmentState {
                id: s.id,
                start: s.start,
                end: s.end.load(Ordering::Acquire),
                downloaded: s.downloaded.load(Ordering::Acquire),
                completed: s.completed.load(Ordering::Acquire),
            })
            .collect()
    }

    pub(crate) fn initial_incomplete_slots(&self) -> Vec<Arc<AtomicSegmentSlot>> {
        let guard = self.slots.read().unwrap_or_else(|e| e.into_inner());
        guard
            .iter()
            .filter(|s| !s.completed.load(Ordering::Acquire) && s.current_offset() <= s.current_end())
            .cloned()
            .collect()
    }

    /// IDM-style Dynamic Work Stealing: when a worker finishes its assigned range early,
    /// find the slowest incomplete segment with >= 1 MiB remaining and bisect its unread tail.
    pub(crate) fn try_steal_segment(&self) -> Option<Arc<AtomicSegmentSlot>> {
        let _steal_lock = self.steal_guard.lock().unwrap_or_else(|e| e.into_inner());
        let mut slots = self.slots.write().unwrap_or_else(|e| e.into_inner());

        // Cap total dynamic splits at 128 so small slow connections never spin up excessive ranges
        if slots.len() >= 128 {
            return None;
        }

        let mut best_idx: Option<usize> = None;
        let mut best_remaining: u64 = 0;

        for (i, slot) in slots.iter().enumerate() {
            if slot.completed.load(Ordering::Acquire) {
                continue;
            }
            let cur_pos = slot.current_offset();
            let cur_end = slot.current_end();
            if cur_pos > cur_end {
                continue;
            }
            let remaining = (cur_end + 1).saturating_sub(cur_pos);
            if remaining >= MIN_STEAL_REMAINING_BYTES && remaining > best_remaining {
                best_remaining = remaining;
                best_idx = Some(i);
            }
        }

        let victim_idx = best_idx?;
        let victim = &slots[victim_idx];
        let victim_id = victim.id;
        let cur_pos = victim.current_offset();
        let old_end = victim.current_end();
        let remaining = (old_end + 1).saturating_sub(cur_pos);
        if remaining < MIN_STEAL_REMAINING_BYTES {
            return None;
        }

        // Split unread tail in half, aligned to 4 KiB page boundary for NVMe/NTFS efficiency
        let raw_mid = cur_pos + (remaining / 2);
        let aligned_mid = (raw_mid & !4095u64).max(cur_pos + (MIN_STEAL_REMAINING_BYTES / 2));
        if aligned_mid > old_end || aligned_mid <= cur_pos {
            return None;
        }

        // Atomically shrink victim's upper bound BEFORE returning the stolen upper half.
        // Because aligned_mid >= cur_pos + 512 KiB and workers write in <= 64 KiB sub-slices,
        // the victim can never cross aligned_mid.
        victim.end.store(aligned_mid - 1, Ordering::Release);

        let new_id = slots.len() as u32;
        let stolen = Arc::new(AtomicSegmentSlot {
            id: new_id,
            start: aligned_mid,
            end: AtomicU64::new(old_end),
            downloaded: AtomicU64::new(0),
            completed: AtomicBool::new(false),
        });
        slots.push(stolen.clone());
        self.stolen_segments.fetch_add(1, Ordering::Relaxed);
        debug!(
            victim_id = victim_id,
            new_id = new_id,
            stolen_start = aligned_mid,
            stolen_end = old_end,
            "Dynamic work stealing split slow segment"
        );
        Some(stolen)
    }
}

pub fn build_http_client(user_agent: &str) -> Result<Client> {
    let mut default_headers = HeaderMap::new();
    default_headers.insert(header::ACCEPT, HeaderValue::from_static("*/*"));
    default_headers.insert(
        header::ACCEPT_LANGUAGE,
        HeaderValue::from_static("zh-CN,zh;q=0.9,en-US;q=0.8,en;q=0.7"),
    );
    default_headers.insert(
        HeaderName::from_static("sec-ch-ua"),
        HeaderValue::from_static("\"Chromium\";v=\"134\", \"Not:A-Brand\";v=\"24\", \"Google Chrome\";v=\"134\""),
    );
    default_headers.insert(
        HeaderName::from_static("sec-ch-ua-mobile"),
        HeaderValue::from_static("?0"),
    );
    default_headers.insert(
        HeaderName::from_static("sec-ch-ua-platform"),
        HeaderValue::from_static("\"Windows\""),
    );

    Client::builder()
        .user_agent(user_agent)
        .default_headers(default_headers)
        .connect_timeout(Duration::from_secs(20))
        .tcp_keepalive(Duration::from_secs(30))
        .http2_adaptive_window(true)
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

/// Unwrap well-known CDN confirmation wrapper URLs into their real direct binary URL.
/// For example, NVIDIA driver pages link to:
///   `https://www.nvidia.cn/content/DriverDownloads/confirmation.php?url=/Windows/621.47/621.47-...exe&lang=cn`
/// which Akamai Bot Manager blocks with HTTP 403, whereas the underlying CDN file:
///   `https://cn.download.nvidia.com/Windows/621.47/621.47-...exe`
/// supports full 16-thread HTTP/2 Range 206 downloads cleanly!
pub fn normalize_special_download_url(raw_url: &str) -> String {
    let Ok(parsed) = Url::parse(raw_url.trim()) else {
        return raw_url.to_string();
    };
    let host = parsed.host_str().unwrap_or("").to_ascii_lowercase();
    let path_lower = parsed.path().to_ascii_lowercase();

    if (host.ends_with(".nvidia.cn") || host == "nvidia.cn" || host.ends_with(".nvidia.com") || host == "nvidia.com")
        && path_lower.contains("driverdownloads/confirmation.php")
    {
        let mut inner_path: Option<String> = None;
        let mut lang = String::new();
        for (k, v) in parsed.query_pairs() {
            if k.eq_ignore_ascii_case("url") && !v.trim().is_empty() {
                inner_path = Some(v.trim().to_string());
            } else if k.eq_ignore_ascii_case("lang") {
                lang = v.trim().to_ascii_lowercase();
            }
        }
        if let Some(p) = inner_path {
            if p.starts_with("http://") || p.starts_with("https://") {
                return p;
            }
            let clean_path = if p.starts_with('/') { p } else { format!("/{p}") };
            let cdn_host = if host.ends_with(".nvidia.cn") || lang == "cn" {
                "cn.download.nvidia.com"
            } else {
                "us.download.nvidia.com"
            };
            return format!("https://{cdn_host}{clean_path}");
        }
    }

    raw_url.to_string()
}

/// Return alternate NVIDIA Akamai CDN mirror when one regional PoP returns 403/404.
pub fn nvidia_mirror_fallback(url: &str) -> Option<String> {
    let mut parsed = Url::parse(url).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    let next_host = match host.as_str() {
        "cn.download.nvidia.com" => "us.download.nvidia.com",
        "us.download.nvidia.com" => "uk.download.nvidia.com",
        "international.download.nvidia.com" | "download.nvidia.com" => "us.download.nvidia.com",
        _ => return None,
    };
    parsed.set_host(Some(next_host)).ok()?;
    Some(parsed.to_string())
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
        "domains" => settings
            .cf_worker_domains
            .split(|c: char| c == ',' || c == ';' || c.is_whitespace())
            .map(|s| s.trim().trim_start_matches("*.").to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .any(|rule| target_host == rule || target_host.ends_with(&format!(".{rule}"))),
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

fn header_content_length(headers: &HeaderMap) -> Option<u64> {
    headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
        .filter(|&n| n > 0)
}

fn strip_sensitive_cross_origin_headers(headers: &HashMap<String, String>) -> HashMap<String, String> {
    let mut cleaned = HashMap::new();
    for (k, v) in headers {
        let low = k.to_ascii_lowercase();
        if matches!(low.as_str(), "cookie" | "origin" | "referer") {
            continue;
        }
        cleaned.insert(k.clone(), v.clone());
    }
    cleaned
}

pub async fn probe_http_target(
    client: &Client,
    url: &str,
    preferred_name: Option<&str>,
    custom_headers: &HashMap<String, String>,
) -> Result<HttpProbeInfo> {
    match probe_http_once(client, url, preferred_name, custom_headers).await {
        Ok(info) => Ok(info),
        Err(first_err) => {
            let err_text = first_err.to_string();
            let is_403 = err_text.contains("403");

            // Automatic Anti-403 Recovery #1: strip cross-origin Cookie/Origin/Referer if present
            if is_403 && !custom_headers.is_empty() {
                let stripped = strip_sensitive_cross_origin_headers(custom_headers);
                if stripped.len() < custom_headers.len() {
                    warn!(url = %url, "HTTP 403 with custom browser headers; retrying with clean headers");
                    if let Ok(info) = probe_http_once(client, url, preferred_name, &stripped).await {
                        return Ok(info);
                    }
                }
            }

            // Automatic Anti-403 Recovery #2: NVIDIA regional Akamai mirror failover
            if let Some(mirror_url) = nvidia_mirror_fallback(url) {
                warn!(origin = %url, mirror = %mirror_url, "Trying alternate NVIDIA CDN mirror");
                let clean = strip_sensitive_cross_origin_headers(custom_headers);
                if let Ok(info) = probe_http_once(client, &mirror_url, preferred_name, &clean).await {
                    info!(mirror = %mirror_url, "Recovered NVIDIA download via alternate CDN mirror");
                    return Ok(info);
                }
            }

            Err(first_err)
        }
    }
}

async fn probe_http_once(
    client: &Client,
    url: &str,
    preferred_name: Option<&str>,
    custom_headers: &HashMap<String, String>,
) -> Result<HttpProbeInfo> {
    let mut final_url = url.to_string();
    let mut total_bytes = 0u64;
    let mut supports_range = false;
    let mut cd_filename: Option<String> = None;

    // 1. Try HEAD first — explicitly read Content-Length header (reqwest's resp.content_length() returns Some(0) on HEAD!)
    if let Ok(resp) = apply_custom_headers(client.head(url), custom_headers)
        .send()
        .await
    {
        if resp.status().is_success() {
            final_url = resp.url().to_string();
            if let Some(len) = header_content_length(resp.headers()).or_else(|| resp.content_length().filter(|&n| n > 0)) {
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

    // 2. If HEAD didn't confirm both range & length, probe with GET Range: bytes=0-0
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
                if let Some(len) = header_content_length(resp.headers()).or_else(|| resp.content_length().filter(|&n| n > 0)) {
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
            if let Some(len) = header_content_length(plain.headers()).or_else(|| plain.content_length().filter(|&n| n > 0)) {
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
        effective_headers: custom_headers.clone(),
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

/// Resolve temporary `.pikrush.part` path, honoring custom `cache_dir` when configured.
/// Includes a short task ID suffix inside shared cache directories to prevent filename collisions.
pub fn resolve_part_path(target: &Path, task_id: &str, cache_dir: &str) -> PathBuf {
    let trimmed = cache_dir.trim();
    if trimmed.is_empty() {
        return part_path_for(target);
    }
    let fname = target
        .file_name()
        .and_then(|s| s.to_str())
        .map(sanitize_filename)
        .unwrap_or_else(|| "download.bin".to_string());
    let short_id: String = task_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(8)
        .collect();
    let suffix = if short_id.is_empty() {
        "part".to_string()
    } else {
        short_id
    };
    PathBuf::from(trimmed).join(format!("{fname}.{suffix}.pikrush.part"))
}

/// Atomically finalize a completed temp cache file into its final destination path.
/// Uses instant zero-copy `rename` on the same drive/filesystem, and automatically falls back
/// to high-speed buffered copy + atomic rename + cleanup across different drives (e.g. `C:\Cache -> D:\Downloads`).
pub async fn finalize_temp_file(src: &Path, dst: &Path) -> Result<()> {
    if let Some(parent) = dst.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .with_context(|| format!("failed to create save directory {}", parent.display()))?;
    }

    if src == dst {
        return Ok(());
    }

    if tokio::fs::rename(src, dst).await.is_ok() {
        return Ok(());
    }

    // Cross-device / cross-drive fallback: copy into hidden staging file in target dir, then atomic rename
    let mut staging_os = dst.as_os_str().to_os_string();
    staging_os.push(".pikrush.moving");
    let staging = PathBuf::from(staging_os);

    let copy_res: Result<()> = async {
        let src_file = tokio::fs::File::open(src)
            .await
            .with_context(|| format!("failed to open cache file {}", src.display()))?;
        let dst_file = OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .open(&staging)
            .await
            .with_context(|| format!("failed to create staging file {}", staging.display()))?;

        let mut reader = BufReader::with_capacity(1024 * 1024, src_file);
        let mut writer = BufWriter::with_capacity(1024 * 1024, dst_file);
        tokio::io::copy_buf(&mut reader, &mut writer)
            .await
            .with_context(|| {
                format!(
                    "failed to copy cache file {} -> {}",
                    src.display(),
                    dst.display()
                )
            })?;
        writer.flush().await?;
        Ok(())
    }
    .await;

    if let Err(err) = copy_res {
        let _ = tokio::fs::remove_file(&staging).await;
        return Err(err);
    }

    if let Err(err) = tokio::fs::rename(&staging, dst).await {
        let _ = tokio::fs::remove_file(&staging).await;
        return Err(err).with_context(|| {
            format!(
                "failed to finalize moved file {} -> {}",
                staging.display(),
                dst.display()
            )
        });
    }

    let _ = tokio::fs::remove_file(src).await;
    Ok(())
}

/// Compute per-worker in-memory write buffer size from the user's total `disk_cache_mb` budget.
/// Balances large sequential NTFS/SSD block writes against bounded RAM and low flush latency.
pub fn compute_worker_buffer_bytes(disk_cache_mb: u32, worker_count: usize) -> usize {
    let total_bytes = (disk_cache_mb.clamp(8, 512) as usize) * 1024 * 1024;
    (total_bytes / worker_count.max(1)).clamp(256 * 1024, 4 * 1024 * 1024)
}

pub fn ensure_unique_file_path(dir: &Path, file_name: &str) -> PathBuf {
    ensure_unique_file_path_avoiding(dir, file_name, &[])
}

pub fn ensure_unique_file_path_avoiding(dir: &Path, file_name: &str, reserved: &[String]) -> PathBuf {
    let is_taken = |p: &Path| -> bool {
        if p.exists() || part_path_for(p).exists() {
            return true;
        }
        let s = p.to_string_lossy();
        reserved.iter().any(|r| r.eq_ignore_ascii_case(&s))
    };

    let candidate = dir.join(file_name);
    if !is_taken(&candidate) {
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
        if !is_taken(&next) {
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
    part_path: PathBuf,
    total_bytes: u64,
    supports_range: bool,
    max_retries: u32,
    disk_cache_mb: u32,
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
    if let Some(parent) = part_path.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .with_context(|| format!("failed to create cache directory {}", parent.display()))?;
    }

    if supports_range && total_bytes > 0 {
        let all_slots = progress.snapshot_segments();
        if !all_slots.is_empty() {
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

            let target_workers = all_slots.len().clamp(1, 64);
            let mut initial_slots = progress.initial_incomplete_slots();
            // Even when resuming with only 1-2 unfinished tail segments, immediately re-split across workers
            while initial_slots.len() < target_workers {
                match progress.try_steal_segment() {
                    Some(stolen) => initial_slots.push(stolen),
                    None => break,
                }
            }

            let worker_buf_bytes = compute_worker_buffer_bytes(disk_cache_mb, initial_slots.len().max(1));
            let shared_headers = Arc::new(custom_headers.clone());
            let mut handles = Vec::with_capacity(initial_slots.len());

            for (idx, slot) in initial_slots.into_iter().enumerate() {
                let client = client.clone();
                let url = url.clone();
                let part_path = part_path.clone();
                let headers = shared_headers.clone();
                let progress = progress.clone();
                let rate_limiter = rate_limiter.clone();
                let cancel_rx = cancel_rx.clone();

                // Tiny 12ms connection stagger prevents Akamai/Cloudflare WAF 403/429 spikes
                // from 16 simultaneous TLS handshakes hitting the exact same millisecond.
                let stagger_ms = (idx as u64) * 12;

                handles.push(tokio::spawn(async move {
                    if stagger_ms > 0 {
                        tokio::time::sleep(Duration::from_millis(stagger_ms)).await;
                    }
                    download_worker_loop(
                        client,
                        url,
                        part_path,
                        slot,
                        total_bytes,
                        max_retries,
                        worker_buf_bytes,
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

            finalize_temp_file(&part_path, &target_path).await?;

            return Ok(HttpRunOutcome::Completed {
                file_path: target_path,
                total_bytes,
            });
        }
    }

    let single_buf = compute_worker_buffer_bytes(disk_cache_mb, 1);
    download_single_stream(
        client,
        url,
        part_path,
        target_path,
        max_retries,
        single_buf,
        custom_headers,
        progress,
        rate_limiter,
        cancel_rx,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn download_worker_loop(
    client: Client,
    url: String,
    part_path: PathBuf,
    initial_slot: Arc<AtomicSegmentSlot>,
    total_bytes: u64,
    max_retries: u32,
    worker_buf_bytes: usize,
    custom_headers: Arc<HashMap<String, String>>,
    progress: Arc<LiveSegmentProgress>,
    rate_limiter: Arc<RateLimiter>,
    cancel_rx: watch::Receiver<bool>,
) -> Result<bool> {
    let mut current = Some(initial_slot);
    while let Some(slot) = current {
        let ok = download_single_slot(
            &client,
            &url,
            &part_path,
            slot,
            total_bytes,
            max_retries,
            worker_buf_bytes,
            &custom_headers,
            &progress,
            &rate_limiter,
            cancel_rx.clone(),
        )
        .await?;
        if !ok || *cancel_rx.borrow() {
            return Ok(false);
        }
        current = progress.try_steal_segment();
    }
    Ok(true)
}

#[allow(clippy::too_many_arguments)]
async fn download_single_slot(
    client: &Client,
    url: &str,
    part_path: &Path,
    slot: Arc<AtomicSegmentSlot>,
    total_bytes: u64,
    max_retries: u32,
    worker_buf_bytes: usize,
    custom_headers: &HashMap<String, String>,
    progress: &LiveSegmentProgress,
    rate_limiter: &RateLimiter,
    mut cancel_rx: watch::Receiver<bool>,
) -> Result<bool> {
    let mut attempt = 0u32;

    loop {
        if *cancel_rx.borrow() {
            return Ok(false);
        }

        let start_pos = slot.current_offset();
        let req_end = slot.current_end();
        if start_pos > req_end {
            slot.downloaded.store(slot.current_total_len(), Ordering::Release);
            slot.completed.store(true, Ordering::Release);
            return Ok(true);
        }

        let range_header = format!("bytes={start_pos}-{req_end}");
        debug!("segment {} requesting {}", slot.id, range_header);

        let send_fut = apply_custom_headers(
            client.get(url).header(header::RANGE, range_header),
            custom_headers,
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
                        slot.id
                    ));
                }
                warn!("segment {} retry {}/{}: {}", slot.id, attempt, max_retries, e);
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
            || (status == StatusCode::OK && start_pos == 0 && req_end + 1 == total_bytes);

        if !valid_status {
            attempt += 1;
            if attempt > max_retries {
                return Err(anyhow!("segment {} unexpected HTTP status {}", slot.id, status));
            }
            let backoff = Duration::from_millis((600u64 * attempt as u64).min(10_000));
            tokio::select! {
                _ = cancel_rx.changed() => if *cancel_rx.borrow() { return Ok(false); },
                _ = tokio::time::sleep(backoff) => {}
            }
            continue;
        }

        let mut raw_file = OpenOptions::new()
            .write(true)
            .open(part_path)
            .await
            .with_context(|| format!("segment {} failed to open part file", slot.id))?;
        raw_file.seek(SeekFrom::Start(start_pos)).await?;
        let mut writer = BufWriter::with_capacity(worker_buf_bytes, raw_file);

        let mut write_pos = start_pos;
        let mut chunk_err: Option<anyhow::Error> = None;
        let mut buffered_since_flush = 0usize;
        let mut last_flush = Instant::now();

        while write_pos < slot.current_end() + 1 {
            if *cancel_rx.borrow() {
                writer.flush().await.ok();
                return Ok(false);
            }

            let next_chunk = tokio::select! {
                _ = cancel_rx.changed() => {
                    if *cancel_rx.borrow() {
                        writer.flush().await.ok();
                        return Ok(false);
                    }
                    continue;
                }
                c = tokio::time::timeout(CHUNK_IDLE_TIMEOUT, resp.chunk()) => c,
            };

            match next_chunk {
                Ok(Ok(Some(bytes))) => {
                    if bytes.is_empty() {
                        continue;
                    }
                    let mut offset = 0usize;
                    while offset < bytes.len() {
                        // Reload dynamic upper bound on every <= 64 KiB sub-slice so stolen tails are never overwritten
                        let seg_limit = slot.current_end() + 1;
                        if write_pos >= seg_limit {
                            break;
                        }
                        let remaining = (seg_limit - write_pos) as usize;
                        let take = (bytes.len() - offset).min(remaining).min(SUB_SLICE_BYTES);
                        let slice = &bytes[offset..offset + take];

                        rate_limiter.acquire(take as u64).await;
                        writer.write_all(slice).await?;

                        let written = take as u64;
                        write_pos += written;
                        offset += take;
                        buffered_since_flush += take;

                        let seg_dl = write_pos.saturating_sub(slot.start);
                        slot.downloaded.store(seg_dl, Ordering::Release);
                        progress.downloaded_bytes.fetch_add(written, Ordering::Relaxed);
                        attempt = 0;

                        if last_flush.elapsed() >= PERIODIC_FLUSH_INTERVAL && buffered_since_flush > 0 {
                            writer.flush().await?;
                            buffered_since_flush = 0;
                            last_flush = Instant::now();
                        }
                    }
                }
                Ok(Ok(None)) => {
                    let seg_limit = slot.current_end() + 1;
                    if write_pos < seg_limit {
                        chunk_err = Some(anyhow!(
                            "segment {} stream ended early at {}/{}",
                            slot.id,
                            write_pos,
                            seg_limit
                        ));
                    }
                    break;
                }
                Ok(Err(e)) => {
                    chunk_err = Some(anyhow!("segment {} read error: {e}", slot.id));
                    break;
                }
                Err(_) => {
                    chunk_err = Some(anyhow!("segment {} stalled >25s; reconnecting", slot.id));
                    break;
                }
            }
        }

        writer.flush().await?;

        if let Some(err) = chunk_err {
            attempt += 1;
            if attempt > max_retries {
                return Err(err);
            }
            warn!("segment {} retrying after error ({}/{}): {}", slot.id, attempt, max_retries, err);
            let backoff = Duration::from_millis((500u64 * (1u64 << attempt.min(5))).min(15_000));
            tokio::select! {
                _ = cancel_rx.changed() => if *cancel_rx.borrow() { return Ok(false); },
                _ = tokio::time::sleep(backoff) => {}
            }
            continue;
        }

        slot.downloaded.store(slot.current_total_len(), Ordering::Release);
        slot.completed.store(true, Ordering::Release);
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
    worker_buf_bytes: usize,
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

        if let Some(len) = header_content_length(resp.headers()).or_else(|| resp.content_length().filter(|&n| n > 0)) {
            progress.total_bytes.store(len, Ordering::Relaxed);
        }

        let raw_file = OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .open(&part_path)
            .await?;
        let mut writer = BufWriter::with_capacity(worker_buf_bytes, raw_file);

        let mut written_total = 0u64;
        let mut buffered_since_flush = 0usize;
        let mut last_flush = Instant::now();
        let mut stream_err: Option<anyhow::Error> = None;

        loop {
            if *cancel_rx.borrow() {
                writer.flush().await.ok();
                return Ok(HttpRunOutcome::Paused);
            }

            let next = tokio::select! {
                _ = cancel_rx.changed() => {
                    if *cancel_rx.borrow() {
                        writer.flush().await.ok();
                        return Ok(HttpRunOutcome::Paused);
                    }
                    continue;
                }
                c = tokio::time::timeout(CHUNK_IDLE_TIMEOUT, resp.chunk()) => c,
            };

            match next {
                Ok(Ok(Some(bytes))) => {
                    rate_limiter.acquire(bytes.len() as u64).await;
                    writer.write_all(&bytes).await?;
                    written_total += bytes.len() as u64;
                    buffered_since_flush += bytes.len();
                    progress.downloaded_bytes.store(written_total, Ordering::Relaxed);
                    if last_flush.elapsed() >= PERIODIC_FLUSH_INTERVAL && buffered_since_flush > 0 {
                        writer.flush().await?;
                        buffered_since_flush = 0;
                        last_flush = Instant::now();
                    }
                }
                Ok(Ok(None)) => break,
                Ok(Err(e)) => {
                    stream_err = Some(anyhow!("stream read failed: {e}"));
                    break;
                }
                Err(_) => {
                    stream_err = Some(anyhow!("stream stalled >25s; reconnecting"));
                    break;
                }
            }
        }

        writer.flush().await?;

        if let Some(err) = stream_err {
            attempt += 1;
            if attempt > max_retries {
                return Err(err);
            }
            tokio::time::sleep(Duration::from_millis(800 * attempt as u64)).await;
            continue;
        }

        progress.total_bytes.store(written_total, Ordering::Relaxed);
        finalize_temp_file(&part_path, &target_path).await?;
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
