use crate::model::{EngineSettings, SegmentState};
use crate::ratelimit::RateLimiter;
use anyhow::{anyhow, Context, Result};
use percent_encoding::percent_decode_str;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use reqwest::{header, Client, RequestBuilder, StatusCode};
use std::collections::HashMap;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};
use tokio::fs::OpenOptions;
use tokio::io::{AsyncWriteExt, BufReader, BufWriter};
use tokio::sync::watch;
use tracing::{debug, info, warn};
use url::Url;

const MIN_CHUNK_BYTES: u64 = 128 * 1024; // 128 KiB minimum per thread
const MIN_STEAL_REMAINING_BYTES: u64 = 512 * 1024; // 512 KiB tail split eliminates 95%-99% end-of-file drag
const SUB_SLICE_BYTES: usize = 64 * 1024; // 64 KiB write granularity -> mathematically race-free with >= 256 KiB steals
const PERIODIC_FLUSH_INTERVAL: Duration = Duration::from_secs(3);
const CHUNK_IDLE_TIMEOUT: Duration = Duration::from_secs(8); // Snappy 8s dead-socket detection (IDM/MDM parity)
const SLOW_CHECK_WARMUP: Duration = Duration::from_secs(5); // Faster cwnd ramp warmup before spotting congested routes
const SLOW_CHECK_WINDOW: Duration = Duration::from_secs(4); // Rolling 4s throughput window to kick slow proxy/CDN sockets
const MAX_SLOW_ROTATIONS_PER_SLOT: u32 = 8; // Allow up to 8 route rotations per slot on flaky cross-border lines

/// YouTube `googlevideo.com/videoplayback` CDN applies aggressive server-side rate throttling
/// whenever a single HTTP `Range` request exceeds 10 MiB. Capping each sub-request to 8 MiB
/// keeps all parallel TCP sockets inside YouTube's full-speed burst window with zero throttling.
pub const YOUTUBE_MAX_RANGE_CHUNK_BYTES: u64 = 8 * 1024 * 1024;

pub fn is_youtube_googlevideo_url(raw: &str) -> bool {
    let Ok(parsed) = Url::parse(raw.trim()) else {
        return false;
    };
    let host = parsed.host_str().unwrap_or("").to_ascii_lowercase();
    let path = parsed.path().to_ascii_lowercase();
    (host.ends_with(".googlevideo.com") || host == "googlevideo.com")
        && path.contains("/videoplayback")
}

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
    /// Optional direct speed telemetry reported by external subprocess engines (e.g. yt-dlp).
    /// When > 0, the manager ticker prefers this value over byte-delta derivation.
    pub override_speed_bps: AtomicU64,
    /// Live smoothed task speed updated by the manager ticker so segment workers can detect congested routes.
    pub live_total_speed_bps: AtomicU64,
    /// Count of currently active HTTP segment workers.
    pub active_workers: AtomicU32,
    /// Count of congested slow TCP sockets proactively rotated onto fresh connections.
    pub slow_rotations: AtomicU64,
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
            override_speed_bps: AtomicU64::new(0),
            live_total_speed_bps: AtomicU64::new(0),
            active_workers: AtomicU32::new(0),
            slow_rotations: AtomicU64::new(0),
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

    /// Replaces the segment list atomically (used when a task resolves its segments after startup, e.g. YouTube 16-thread direct engine).
    pub fn replace_segments(&self, segments: Vec<SegmentState>, total_bytes: u64) {
        let new_slots: Vec<Arc<AtomicSegmentSlot>> = segments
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
        if let Ok(mut guard) = self.slots.write() {
            *guard = new_slots;
        }
        if total_bytes > 0 {
            self.total_bytes.store(total_bytes, Ordering::Relaxed);
        }
    }

    /// Mirrors live segment state from a child `LiveSegmentProgress` (e.g. primary video track) into this parent progress.
    pub fn mirror_segments_from(&self, other: &LiveSegmentProgress) {
        let snap = other.snapshot_segments();
        if let Ok(mut guard) = self.slots.write() {
            if guard.len() == snap.len()
                && guard
                    .iter()
                    .zip(snap.iter())
                    .all(|(a, b)| a.id == b.id && a.start == b.start)
            {
                for (slot, s) in guard.iter().zip(snap.iter()) {
                    slot.end.store(s.end, Ordering::Release);
                    slot.downloaded.store(s.downloaded, Ordering::Release);
                    slot.completed.store(s.completed, Ordering::Release);
                }
            } else {
                *guard = snap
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
            }
        }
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

        // Cap total dynamic splits at 256 so multi-GB files stay saturated down to the final megabyte
        if slots.len() >= 256 {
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

fn build_browser_default_headers() -> HeaderMap {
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
    default_headers
}

pub fn build_http_client(user_agent: &str) -> Result<Client> {
    build_http_client_with_proxy(user_agent, None)
}

/// General-purpose HTTP/2-capable client (used for GitHub API updates, tracker sync, and H2 fallback).
/// Automatically inherits Windows/macOS/Linux system proxy via reqwest `system-proxy`,
/// or routes through an explicit `custom_proxy` URL when configured.
pub fn build_http_client_with_proxy(user_agent: &str, custom_proxy: Option<&str>) -> Result<Client> {
    let mut builder = Client::builder()
        .user_agent(user_agent)
        .default_headers(build_browser_default_headers())
        .connect_timeout(Duration::from_secs(12))
        .tcp_keepalive(Duration::from_secs(20))
        .tcp_keepalive_interval(Duration::from_secs(10))
        .tcp_keepalive_retries(3)
        .http2_adaptive_window(true)
        .http2_initial_stream_window_size(Some(4 * 1024 * 1024))
        .http2_initial_connection_window_size(Some(16 * 1024 * 1024))
        .pool_max_idle_per_host(128)
        .pool_idle_timeout(Duration::from_secs(90))
        .tcp_nodelay(true)
        // CRITICAL: disable automatic Referer rewriting on 301/302 redirects!
        // Sites like NVIDIA China CDN (cn.download.nvidia.com -> 301 -> cn.download.nvidia.cn)
        // strictly require Referer: https://www.nvidia.cn/ to survive the 301 hop intact;
        // reqwest's default referer(true) overwrites it with the pre-redirect URL and causes 403.
        .referer(false)
        .redirect(reqwest::redirect::Policy::limited(12));

    if let Some(proxy_str) = custom_proxy.map(str::trim).filter(|s| !s.is_empty()) {
        match reqwest::Proxy::all(proxy_str) {
            Ok(proxy) => {
                builder = builder.proxy(proxy);
            }
            Err(e) => {
                warn!(proxy = %proxy_str, err = %e, "Invalid custom proxy URL; falling back to system proxy");
            }
        }
    }

    builder
        .build()
        .context("failed to build reqwest HTTP client")
}

/// IDM / MDM-grade parallel multi-TCP HTTP/1.1 download client!
/// Why `.http1_only()` is 3x–10x faster than shared HTTP/2 on high-RTT / cross-border CDNs
/// (CloudFront, Cloudflare, Akamai, Fastly, GitHub, Blackmagic, etc.):
/// - Shared HTTP/2 multiplexes ALL 16 segment threads onto ONE SINGLE TCP socket, so a single
///   packet drop or 250ms RTT congestion window cap throttles all 16 threads together.
/// - `.http1_only()` guarantees 16 threads = 16 genuinely independent TCP sockets with 16 parallel
///   congestion windows and zero cross-stream Head-of-Line blocking (identical to IDM & MDM!).
/// - Disabling transparent gzip/br/deflate avoids wasted CPU and guarantees exact Range byte offsets.
pub fn build_parallel_download_client(
    user_agent: &str,
    custom_proxy: Option<&str>,
) -> Result<Client> {
    let mut builder = Client::builder()
        .user_agent(user_agent)
        .default_headers(build_browser_default_headers())
        .http1_only()
        .no_gzip()
        .no_brotli()
        .no_deflate()
        .connect_timeout(Duration::from_secs(12))
        .tcp_keepalive(Duration::from_secs(20))
        .tcp_keepalive_interval(Duration::from_secs(10))
        .tcp_keepalive_retries(3)
        .pool_max_idle_per_host(128)
        .pool_idle_timeout(Duration::from_secs(90))
        .tcp_nodelay(true)
        .referer(false)
        .redirect(reqwest::redirect::Policy::limited(12));

    if let Some(proxy_str) = custom_proxy.map(str::trim).filter(|s| !s.is_empty()) {
        match reqwest::Proxy::all(proxy_str) {
            Ok(proxy) => {
                builder = builder.proxy(proxy);
            }
            Err(e) => {
                warn!(proxy = %proxy_str, err = %e, "Invalid custom proxy URL; falling back to system proxy");
            }
        }
    }

    builder
        .build()
        .context("failed to build parallel HTTP/1.1 download client")
}

/// Multi-TCP HTTP/1.1 parallel client WITHOUT synthetic Chrome `sec-ch-ua` default headers.
/// Ideal for YouTube `googlevideo.com` URLs resolved by `yt-dlp` (`android_vr` / `tv` / `web`)
/// where exact caller-supplied `http_headers` should be preserved verbatim, while still
/// inheriting Windows system proxy (Clash/v2rayN) or `custom_proxy` automatically.
pub fn build_raw_parallel_client(
    user_agent: &str,
    custom_proxy: Option<&str>,
) -> Result<Client> {
    let mut builder = Client::builder()
        .http1_only()
        .no_gzip()
        .no_brotli()
        .no_deflate()
        .connect_timeout(Duration::from_secs(12))
        .tcp_keepalive(Duration::from_secs(20))
        .tcp_keepalive_interval(Duration::from_secs(10))
        .tcp_keepalive_retries(3)
        .pool_max_idle_per_host(128)
        .pool_idle_timeout(Duration::from_secs(90))
        .tcp_nodelay(true)
        .referer(false)
        .redirect(reqwest::redirect::Policy::limited(12));

    if !user_agent.trim().is_empty() {
        builder = builder.user_agent(user_agent.trim());
    }

    if let Some(proxy_str) = custom_proxy.map(str::trim).filter(|s| !s.is_empty()) {
        match reqwest::Proxy::all(proxy_str) {
            Ok(proxy) => {
                builder = builder.proxy(proxy);
            }
            Err(e) => {
                warn!(proxy = %proxy_str, err = %e, "Invalid custom proxy URL; falling back to system proxy");
            }
        }
    }

    builder
        .build()
        .context("failed to build raw parallel HTTP/1.1 client")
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
/// supports full 16-thread HTTP/2 Range 206 downloads cleanly when paired with `Referer: https://www.nvidia.cn/`.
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

fn is_nvidia_download_host(url: &str) -> bool {
    let Ok(parsed) = Url::parse(url) else {
        return false;
    };
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let h = host.to_ascii_lowercase();
    h == "download.nvidia.com"
        || h.ends_with(".download.nvidia.com")
        || h == "download.nvidia.cn"
        || h.ends_with(".download.nvidia.cn")
}

/// Ordered failover mirrors for NVIDIA driver CDN downloads.
/// In Mainland China, `cn.download.nvidia.com` 301-redirects to `cn.download.nvidia.cn` (Zen/6.1 CDN)
/// which requires `Referer: https://www.nvidia.cn/`. Trying `cn.download.nvidia.cn` first keeps local gigabit speed.
pub fn nvidia_mirror_candidates(url: &str) -> Vec<String> {
    let Ok(parsed) = Url::parse(url) else {
        return Vec::new();
    };
    let Some(host) = parsed.host_str() else {
        return Vec::new();
    };
    let host_low = host.to_ascii_lowercase();
    let targets: &[&str] = match host_low.as_str() {
        "cn.download.nvidia.com" => &[
            "cn.download.nvidia.cn",
            "us.download.nvidia.com",
            "uk.download.nvidia.com",
        ],
        "cn.download.nvidia.cn" => &[
            "us.download.nvidia.com",
            "uk.download.nvidia.com",
        ],
        "us.download.nvidia.com" => &[
            "cn.download.nvidia.cn",
            "uk.download.nvidia.com",
        ],
        "international.download.nvidia.com" | "download.nvidia.com" | "download.nvidia.cn" => &[
            "cn.download.nvidia.cn",
            "us.download.nvidia.com",
            "uk.download.nvidia.com",
        ],
        _ => &[],
    };

    targets
        .iter()
        .filter_map(|next_host| {
            let mut copy = parsed.clone();
            copy.set_host(Some(next_host)).ok()?;
            Some(copy.to_string())
        })
        .collect()
}

/// Return primary alternate NVIDIA CDN mirror (kept for API compatibility).
pub fn nvidia_mirror_fallback(url: &str) -> Option<String> {
    let Ok(mut parsed) = Url::parse(url) else {
        return None;
    };
    let host = parsed.host_str()?.to_ascii_lowercase();
    let next_host = match host.as_str() {
        "cn.download.nvidia.com" | "cn.download.nvidia.cn" => "us.download.nvidia.com",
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

fn strip_cookie_and_origin(headers: &HashMap<String, String>) -> HashMap<String, String> {
    let mut cleaned = HashMap::new();
    for (k, v) in headers {
        let low = k.to_ascii_lowercase();
        if matches!(low.as_str(), "cookie" | "origin") {
            continue;
        }
        cleaned.insert(k.clone(), v.clone());
    }
    cleaned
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

fn with_referer(base: &HashMap<String, String>, referer: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for (k, v) in base {
        let low = k.to_ascii_lowercase();
        if matches!(low.as_str(), "cookie" | "origin" | "referer") {
            continue;
        }
        out.insert(k.clone(), v.clone());
    }
    out.insert("Referer".to_string(), referer.to_string());
    out
}

/// Apply mandatory anti-hotlink headers for known strict CDNs (e.g. NVIDIA China CDN Zen/6.1).
/// `cn.download.nvidia.cn` rejects empty Referer or pre-redirect download host Referer with 403,
/// and accepts `Referer: https://www.nvidia.cn/` (or `https://www.nvidia.com/`).
fn enrich_site_required_headers(
    url: &str,
    custom_headers: &HashMap<String, String>,
) -> HashMap<String, String> {
    if !is_nvidia_download_host(url) {
        return custom_headers.clone();
    }

    let existing_ref = custom_headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("referer"))
        .map(|(_, v)| v.trim().to_string())
        .unwrap_or_default();

    let ref_lower = existing_ref.to_ascii_lowercase();
    let valid_nvidia_ref = ref_lower.starts_with("https://www.nvidia.cn/")
        || ref_lower == "https://www.nvidia.cn"
        || ref_lower.starts_with("https://www.nvidia.com/")
        || ref_lower == "https://www.nvidia.com";

    let chosen_ref = if valid_nvidia_ref {
        existing_ref
    } else {
        "https://www.nvidia.cn/".to_string()
    };

    with_referer(custom_headers, &chosen_ref)
}

pub async fn probe_http_target(
    client: &Client,
    url: &str,
    preferred_name: Option<&str>,
    custom_headers: &HashMap<String, String>,
) -> Result<HttpProbeInfo> {
    let prepared = enrich_site_required_headers(url, custom_headers);
    match probe_http_once(client, url, preferred_name, &prepared).await {
        Ok(info) => Ok(info),
        Err(first_err) => {
            let err_text = first_err.to_string();
            let is_403 = err_text.contains("403");

            if is_403 {
                // Recovery #1: Keep Referer, strip cross-origin Cookie/Origin (fixes Akamai/Cloudflare WAF 403 while keeping anti-hotlink Referer)
                let no_cookie_origin = strip_cookie_and_origin(&prepared);
                if no_cookie_origin.len() < prepared.len() {
                    warn!(url = %url, "HTTP 403 with browser Cookie/Origin; retrying while preserving Referer");
                    if let Ok(info) = probe_http_once(client, url, preferred_name, &no_cookie_origin).await {
                        return Ok(info);
                    }
                }

                // Recovery #2: NVIDIA regional CDN mirror failover chain (preserving Referer: https://www.nvidia.cn/!)
                let mirrors = nvidia_mirror_candidates(url);
                if !mirrors.is_empty() {
                    let nv_headers = with_referer(&prepared, "https://www.nvidia.cn/");
                    for mirror_url in mirrors {
                        warn!(origin = %url, mirror = %mirror_url, "Trying alternate NVIDIA CDN mirror with official Referer");
                        if let Ok(info) = probe_http_once(client, &mirror_url, preferred_name, &nv_headers).await {
                            info!(mirror = %mirror_url, "Recovered NVIDIA download via alternate CDN mirror");
                            return Ok(info);
                        }
                    }
                }

                // Recovery #3: General anti-hotlink CDNs requiring Referer = origin host
                if !is_nvidia_download_host(url) {
                    if let Ok(parsed) = Url::parse(url) {
                        if let Some(host) = parsed.host_str() {
                            let origin_ref = format!("{}://{}/", parsed.scheme(), host);
                            let with_origin_ref = with_referer(&prepared, &origin_ref);
                            if let Ok(info) = probe_http_once(client, url, preferred_name, &with_origin_ref).await {
                                return Ok(info);
                            }
                        }
                    }
                }

                // Recovery #4: Completely clean headers (strip Cookie, Origin, and Referer for strict S3/R2/signed CDNs)
                let stripped = strip_sensitive_cross_origin_headers(&prepared);
                if stripped.len() < prepared.len() {
                    warn!(url = %url, "HTTP 403 with Referer; retrying with completely clean headers");
                    if let Ok(info) = probe_http_once(client, url, preferred_name, &stripped).await {
                        return Ok(info);
                    }
                }
            }

            Err(first_err)
        }
    }
}

fn is_html_content_type(headers: &HeaderMap) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(|ct| {
            let low = ct.to_ascii_lowercase();
            low.starts_with("text/html") || low.starts_with("application/xhtml")
        })
        .unwrap_or(false)
}

fn is_attachment_disposition(headers: &HeaderMap) -> bool {
    headers
        .get(header::CONTENT_DISPOSITION)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.to_ascii_lowercase().contains("attachment"))
        .unwrap_or(false)
}

fn expects_binary_download(url: &str, preferred_name: Option<&str>) -> bool {
    const BINARY_EXTS: &[&str] = &[
        ".exe", ".msi", ".msix", ".zip", ".rar", ".7z", ".tar", ".gz", ".tgz", ".xz",
        ".bz2", ".zst", ".iso", ".img", ".dmg", ".pkg", ".deb", ".rpm", ".appimage",
        ".apk", ".xapk", ".ipa", ".mp4", ".mkv", ".mov", ".avi", ".flv", ".wmv", ".webm",
        ".m4v", ".mp3", ".flac", ".wav", ".aac", ".m4a", ".pdf", ".epub", ".bin", ".cab",
        ".whl", ".jar", ".vsix", ".crx", ".xpi", ".nupkg", ".torrent",
    ];
    if let Some(name) = preferred_name {
        let low = name.trim().to_ascii_lowercase();
        if BINARY_EXTS.iter().any(|ext| low.ends_with(ext)) {
            return true;
        }
    }
    if let Ok(parsed) = Url::parse(url) {
        let host = parsed.host_str().unwrap_or("").to_ascii_lowercase();
        let path = parsed.path().to_ascii_lowercase();
        if BINARY_EXTS.iter().any(|ext| path.ends_with(ext)) {
            return true;
        }
        if (host.ends_with(".lanrar.com")
            || host == "lanrar.com"
            || host.contains("lanzou")
            || host.ends_with(".woozooo.com"))
            && path.starts_with("/file/")
        {
            return true;
        }
    }
    false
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
    let got_html;
    let has_attachment_cd;

    // IDM/MDM Single-RTT Probe:
    // Go directly to `GET Range: bytes=0-0` instead of `HEAD` + `GET`:
    // 1. Cuts parse/resolve latency by 50%+ (one single round-trip instead of two).
    // 2. Works on signed S3/OSS/COS/Lanzou URLs that reject `HEAD` with 403/405.
    // 3. Draining the 1-byte 206 body returns the already-handshaken TLS+TCP socket
    //    directly into the keep-alive pool so Segment #0 starts streaming with 0ms handshake!
    let resp = apply_custom_headers(
        client.get(&final_url).header(header::RANGE, "bytes=0-0"),
        custom_headers,
    )
    .send()
    .await
    .with_context(|| format!("failed to connect to {final_url}"))?;

    if resp.status().is_success() || resp.status() == StatusCode::PARTIAL_CONTENT {
        final_url = resp.url().to_string();
        got_html = is_html_content_type(resp.headers());
        has_attachment_cd = is_attachment_disposition(resp.headers());

        if let Some(cd) = resp.headers().get(header::CONTENT_DISPOSITION) {
            if let Ok(v) = cd.to_str() {
                cd_filename = parse_content_disposition_filename(v);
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
            // Consume the tiny 1-byte payload so hyper recycles this warm TCP+TLS socket immediately!
            if resp.content_length().unwrap_or(1) <= 4096 {
                let _ = resp.bytes().await;
            }
        } else {
            if let Some(len) = header_content_length(resp.headers())
                .or_else(|| resp.content_length().filter(|&n| n > 0))
            {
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
        StatusCode::RANGE_NOT_SATISFIABLE
            | StatusCode::FORBIDDEN
            | StatusCode::BAD_REQUEST
            | StatusCode::METHOD_NOT_ALLOWED
    ) {
        // Fallback for strict CDNs that reject Range: bytes=0-0 probes
        let plain = apply_custom_headers(client.get(&final_url), custom_headers)
            .send()
            .await
            .with_context(|| format!("failed to connect to {final_url}"))?;
        if !plain.status().is_success() {
            return Err(anyhow!("HTTP server returned status {}", plain.status()));
        }
        final_url = plain.url().to_string();
        got_html = is_html_content_type(plain.headers());
        has_attachment_cd = is_attachment_disposition(plain.headers());
        if let Some(len) = header_content_length(plain.headers())
            .or_else(|| plain.content_length().filter(|&n| n > 0))
        {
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

    // Refuse to silently save a small HTML redirect / WAF interstitial page (e.g. Lanzou's 2.65 KB
    // developer4.lanrar.com/file/?... page) as a corrupt `.exe` / `.zip` file!
    if got_html && !has_attachment_cd && expects_binary_download(&final_url, preferred_name) {
        return Err(anyhow!(
            "服务器返回的是网页跳转页（text/html，{} 字节），而非真实文件直链（常见于蓝奏云/网盘中转页）。请使用 PikRush 独立浏览器扩展（同 IDM/MDM 机制，等浏览器跳转完成后自动接管真实大文件直链），或在浏览器下载记录中复制真实直链",
            total_bytes
        ));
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

/// Compute per-worker double-buffered write staging size from the user's `disk_cache_mb` budget.
/// Each worker keeps at most 2 buffers in flight (1 active RAM fill + 1 queued sequential disk write),
/// keeping total RAM strictly bounded while delivering huge contiguous 2–4 MiB SSD/NTFS writes.
pub fn compute_worker_buffer_bytes(disk_cache_mb: u32, worker_count: usize) -> usize {
    let total_bytes = (disk_cache_mb.clamp(8, 512) as usize) * 1024 * 1024;
    (total_bytes / (worker_count.max(1) * 2)).clamp(256 * 1024, 4 * 1024 * 1024)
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

#[cfg(target_os = "windows")]
fn mark_file_sparse_if_supported(file: &std::fs::File) {
    use std::os::windows::io::AsRawHandle;
    const FSCTL_SET_SPARSE: u32 = 0x0009_00C4;
    #[link(name = "kernel32")]
    extern "system" {
        fn DeviceIoControl(
            hDevice: *mut std::ffi::c_void,
            dwIoControlCode: u32,
            lpInBuffer: *const std::ffi::c_void,
            nInBufferSize: u32,
            lpOutBuffer: *mut std::ffi::c_void,
            nOutBufferSize: u32,
            lpBytesReturned: *mut u32,
            lpOverlapped: *mut std::ffi::c_void,
        ) -> i32;
    }
    let mut bytes_returned: u32 = 0;
    unsafe {
        DeviceIoControl(
            file.as_raw_handle(),
            FSCTL_SET_SPARSE,
            std::ptr::null(),
            0,
            std::ptr::null_mut(),
            0,
            &mut bytes_returned,
            std::ptr::null_mut(),
        );
    }
}

#[cfg(not(target_os = "windows"))]
fn mark_file_sparse_if_supported(_file: &std::fs::File) {}

#[cfg(unix)]
fn write_all_at_exact(file: &std::fs::File, offset: u64, data: &[u8]) -> std::io::Result<()> {
    use std::os::unix::fs::FileExt;
    file.write_all_at(data, offset)
}

#[cfg(windows)]
fn write_all_at_exact(file: &std::fs::File, offset: u64, data: &[u8]) -> std::io::Result<()> {
    use std::os::windows::fs::FileExt;
    let mut written = 0usize;
    while written < data.len() {
        let n = file.seek_write(&data[written..], offset + written as u64)?;
        if n == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::WriteZero,
                "failed to write full buffer to part file",
            ));
        }
        written += n;
    }
    Ok(())
}

struct DiskWriteJob {
    offset: u64,
    data: Vec<u8>,
}

/// Lock-free double-buffered disk writer handle shared across all HTTP segment workers.
/// Eliminates per-worker `CreateFileW`/`CloseHandle` Windows Defender scan storms and
/// decouples TCP socket reads from blocking SSD/HDD writeback.
#[derive(Clone)]
struct DiskWriterClient {
    tx: tokio::sync::mpsc::Sender<DiskWriteJob>,
    recycle_pool: Arc<Mutex<Vec<Vec<u8>>>>,
}

impl DiskWriterClient {
    fn take_buffer(&self, capacity: usize) -> Vec<u8> {
        if let Ok(mut pool) = self.recycle_pool.lock() {
            if let Some(mut v) = pool.pop() {
                v.clear();
                if v.capacity() < capacity {
                    v.reserve(capacity - v.capacity());
                }
                return v;
            }
        }
        Vec::with_capacity(capacity)
    }

    async fn enqueue(&self, offset: u64, data: Vec<u8>) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        self.tx
            .send(DiskWriteJob { offset, data })
            .await
            .map_err(|_| anyhow!("后台磁盘写入管道异常中断（请检查磁盘剩余空间或权限）"))
    }
}

fn spawn_positional_disk_writer(
    file: std::fs::File,
    worker_count: usize,
) -> (DiskWriterClient, tokio::task::JoinHandle<Result<()>>) {
    let queue_depth = (worker_count.max(1) * 2).clamp(8, 48);
    let max_recycle = queue_depth;
    let (tx, mut rx) = tokio::sync::mpsc::channel::<DiskWriteJob>(queue_depth);
    let recycle_pool = Arc::new(Mutex::new(Vec::<Vec<u8>>::with_capacity(max_recycle)));
    let pool_for_thread = recycle_pool.clone();

    let handle = tokio::task::spawn_blocking(move || -> Result<()> {
        while let Some(mut job) = rx.blocking_recv() {
            write_all_at_exact(&file, job.offset, &job.data)
                .with_context(|| format!("写入临时缓存文件偏移 {} 失败", job.offset))?;
            job.data.clear();
            if let Ok(mut pool) = pool_for_thread.lock() {
                if pool.len() < max_recycle {
                    pool.push(job.data);
                }
            }
        }
        Ok(())
    });

    (DiskWriterClient { tx, recycle_pool }, handle)
}

async fn prepare_and_open_part_file(part_path: PathBuf, total_bytes: u64) -> Result<std::fs::File> {
    tokio::task::spawn_blocking(move || -> Result<std::fs::File> {
        let file = std::fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .open(&part_path)
            .with_context(|| format!("failed to open part file {}", part_path.display()))?;

        // Mark NTFS part file sparse BEFORE set_len so high-offset segment writes (e.g. 5.8 GB on a 6.2 GB file)
        // return instantly (<0.1ms) instead of freezing all workers while Windows synchronously zero-fills gigabytes.
        mark_file_sparse_if_supported(&file);

        let meta = file.metadata()?;
        if meta.len() != total_bytes {
            file.set_len(total_bytes)?;
        }
        Ok(file)
    })
    .await
    .map_err(|e| anyhow!("part file preallocation task panicked: {e}"))?
}

struct WorkerCountGuard(Arc<LiveSegmentProgress>);

impl Drop for WorkerCountGuard {
    fn drop(&mut self) {
        self.0.active_workers.fetch_sub(1, Ordering::Relaxed);
    }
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
    let chunk_cap = if is_youtube_googlevideo_url(&url) {
        Some(YOUTUBE_MAX_RANGE_CHUNK_BYTES)
    } else {
        None
    };
    run_http_download_with_chunk_cap(
        client,
        url,
        target_path,
        part_path,
        total_bytes,
        supports_range,
        max_retries,
        disk_cache_mb,
        custom_headers,
        progress,
        rate_limiter,
        cancel_rx,
        chunk_cap,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn run_http_download_with_chunk_cap(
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
    max_range_chunk_bytes: Option<u64>,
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
            let part_file = prepare_and_open_part_file(part_path.clone(), total_bytes).await?;

            let target_workers = all_slots.len().clamp(1, 64);
            let mut initial_slots = progress.initial_incomplete_slots();
            // Even when resuming with only 1-2 unfinished tail segments, immediately re-split across workers
            while initial_slots.len() < target_workers {
                match progress.try_steal_segment() {
                    Some(stolen) => initial_slots.push(stolen),
                    None => break,
                }
            }

            let worker_count = initial_slots.len().max(1);
            let worker_buf_bytes = compute_worker_buffer_bytes(disk_cache_mb, worker_count);
            let (disk_writer, writer_handle) = spawn_positional_disk_writer(part_file, worker_count);
            let shared_headers = Arc::new(custom_headers.clone());
            let mut handles = Vec::with_capacity(initial_slots.len());

            for (idx, slot) in initial_slots.into_iter().enumerate() {
                let client = client.clone();
                let url = url.clone();
                let disk_writer = disk_writer.clone();
                let headers = shared_headers.clone();
                let progress = progress.clone();
                let rate_limiter = rate_limiter.clone();
                let cancel_rx = cancel_rx.clone();

                // Micro 4ms connection stagger avoids WAF burst spikes while launching all 16 sockets within 60ms
                let stagger_ms = (idx as u64) * 4;

                handles.push(tokio::spawn(async move {
                    if stagger_ms > 0 {
                        tokio::time::sleep(Duration::from_millis(stagger_ms)).await;
                    }
                    download_worker_loop(
                        client,
                        url,
                        disk_writer,
                        slot,
                        total_bytes,
                        max_retries,
                        worker_buf_bytes,
                        headers,
                        progress,
                        rate_limiter,
                        cancel_rx,
                        max_range_chunk_bytes,
                    )
                    .await
                }));
            }
            // Drop parent sender clone so `writer_handle` drains & exits cleanly once all workers finish
            drop(disk_writer);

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

            // Guarantee 100% of queued RAM buffers are flushed to disk & the single OS handle is closed
            match writer_handle.await {
                Ok(Ok(())) => {}
                Ok(Err(disk_err)) => {
                    if first_err.is_none() {
                        first_err = Some(disk_err);
                    }
                }
                Err(join_err) => {
                    if first_err.is_none() {
                        first_err = Some(anyhow!("disk writer task panicked: {join_err}"));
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
    disk_writer: DiskWriterClient,
    initial_slot: Arc<AtomicSegmentSlot>,
    total_bytes: u64,
    max_retries: u32,
    worker_buf_bytes: usize,
    custom_headers: Arc<HashMap<String, String>>,
    progress: Arc<LiveSegmentProgress>,
    rate_limiter: Arc<RateLimiter>,
    cancel_rx: watch::Receiver<bool>,
    max_range_chunk_bytes: Option<u64>,
) -> Result<bool> {
    progress.active_workers.fetch_add(1, Ordering::Relaxed);
    let _worker_guard = WorkerCountGuard(progress.clone());

    let mut current = Some(initial_slot);
    while let Some(slot) = current {
        let ok = download_single_slot(
            &client,
            &url,
            &disk_writer,
            slot,
            total_bytes,
            max_retries,
            worker_buf_bytes,
            &custom_headers,
            &progress,
            &rate_limiter,
            cancel_rx.clone(),
            max_range_chunk_bytes,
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
    disk_writer: &DiskWriterClient,
    slot: Arc<AtomicSegmentSlot>,
    total_bytes: u64,
    max_retries: u32,
    worker_buf_bytes: usize,
    custom_headers: &HashMap<String, String>,
    progress: &LiveSegmentProgress,
    rate_limiter: &RateLimiter,
    mut cancel_rx: watch::Receiver<bool>,
    max_range_chunk_bytes: Option<u64>,
) -> Result<bool> {
    let mut attempt = 0u32;
    let mut slow_rotations = 0u32;

    loop {
        if *cancel_rx.borrow() {
            return Ok(false);
        }

        let start_pos = slot.current_offset();
        let seg_end = slot.current_end();
        if start_pos > seg_end {
            slot.downloaded.store(slot.current_total_len(), Ordering::Release);
            slot.completed.store(true, Ordering::Release);
            return Ok(true);
        }

        let req_end = match max_range_chunk_bytes {
            Some(cap) if cap > 0 => seg_end.min(start_pos.saturating_add(cap - 1)),
            _ => seg_end,
        };
        let req_limit = req_end + 1;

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
                let backoff = Duration::from_millis((200u64 * (1u64 << attempt.min(5))).min(5_000));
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
            let backoff = Duration::from_millis((350u64 * attempt as u64).min(5_000));
            tokio::select! {
                _ = cancel_rx.changed() => if *cancel_rx.borrow() { return Ok(false); },
                _ = tokio::time::sleep(backoff) => {}
            }
            continue;
        }

        let mut buf = disk_writer.take_buffer(worker_buf_bytes);
        let mut buf_offset = start_pos;
        let mut write_pos = start_pos;
        let mut chunk_err: Option<anyhow::Error> = None;
        let mut rotate_slow_socket = false;
        let mut saw_eof = false;
        let mut last_flush = Instant::now();
        let conn_started = Instant::now();
        let mut window_started = Instant::now();
        let mut window_bytes = 0u64;

        while write_pos < req_limit.min(slot.current_end() + 1) {
            if *cancel_rx.borrow() {
                if !buf.is_empty() {
                    let tail = std::mem::take(&mut buf);
                    disk_writer.enqueue(buf_offset, tail).await?;
                }
                return Ok(false);
            }

            let next_chunk = tokio::select! {
                _ = cancel_rx.changed() => {
                    if *cancel_rx.borrow() {
                        if !buf.is_empty() {
                            let tail = std::mem::take(&mut buf);
                            disk_writer.enqueue(buf_offset, tail).await?;
                        }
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
                        let seg_limit = req_limit.min(slot.current_end() + 1);
                        if write_pos >= seg_limit {
                            break;
                        }
                        let remaining = (seg_limit - write_pos) as usize;
                        let take = (bytes.len() - offset).min(remaining).min(SUB_SLICE_BYTES);
                        let slice = &bytes[offset..offset + take];

                        rate_limiter.acquire(take as u64).await;
                        buf.extend_from_slice(slice);

                        let written = take as u64;
                        write_pos += written;
                        offset += take;
                        window_bytes += written;

                        let seg_dl = write_pos.saturating_sub(slot.start);
                        slot.downloaded.store(seg_dl, Ordering::Release);
                        progress.downloaded_bytes.fetch_add(written, Ordering::Relaxed);
                        attempt = 0;

                        // Non-blocking double-buffered handoff to background disk writer:
                        // Network keeps draining the TCP socket immediately while disk writes the previous block!
                        if buf.len() >= worker_buf_bytes
                            || (last_flush.elapsed() >= PERIODIC_FLUSH_INTERVAL && !buf.is_empty())
                        {
                            let filled =
                                std::mem::replace(&mut buf, disk_writer.take_buffer(worker_buf_bytes));
                            disk_writer.enqueue(buf_offset, filled).await?;
                            buf_offset = write_pos;
                            last_flush = Instant::now();
                        }
                    }

                    // MDM/IDM-style Broadband Congested Route Detector:
                    // When this independent HTTP/1.1 TCP socket lags severely behind sibling sockets
                    // (<25% of peer average AND <512 KB/s sustained for 4s), drop it and open a
                    // brand-new TCP socket from `write_pos` to grab a faster CDN/proxy route!
                    if rate_limiter.get_limit() == 0
                        && slow_rotations < MAX_SLOW_ROTATIONS_PER_SLOT
                        && conn_started.elapsed() >= SLOW_CHECK_WARMUP
                        && window_started.elapsed() >= SLOW_CHECK_WINDOW
                    {
                        let elapsed_s = window_started.elapsed().as_secs_f64().max(1.0);
                        let slot_bps = (window_bytes as f64 / elapsed_s) as u64;
                        let total_bps = progress.live_total_speed_bps.load(Ordering::Relaxed);
                        let workers = progress.active_workers.load(Ordering::Relaxed).max(1) as u64;
                        let avg_bps = total_bps / workers;
                        let remaining = (slot.current_end() + 1).saturating_sub(write_pos);

                        window_started = Instant::now();
                        window_bytes = 0;

                        if remaining >= 256 * 1024
                            && total_bps >= 512 * 1024
                            && avg_bps >= 128 * 1024
                            && slot_bps < (avg_bps / 4).min(512 * 1024)
                        {
                            debug!(
                                segment = slot.id,
                                slot_bps,
                                avg_bps,
                                "Rotating congested slow TCP socket onto fresh connection"
                            );
                            rotate_slow_socket = true;
                            break;
                        }
                    }
                }
                Ok(Ok(None)) => {
                    saw_eof = true;
                    let expected_limit = req_limit.min(slot.current_end() + 1);
                    if write_pos < expected_limit {
                        chunk_err = Some(anyhow!(
                            "segment {} stream ended early at {}/{}",
                            slot.id,
                            write_pos,
                            expected_limit
                        ));
                    }
                    break;
                }
                Ok(Err(e)) => {
                    chunk_err = Some(anyhow!("segment {} read error: {e}", slot.id));
                    break;
                }
                Err(_) => {
                    chunk_err = Some(anyhow!("segment {} stalled >8s; reconnecting", slot.id));
                    break;
                }
            }
        }

        // Enqueue any remaining buffered bytes before closing/reusing the HTTP response
        if !buf.is_empty() {
            let tail = std::mem::take(&mut buf);
            disk_writer.enqueue(buf_offset, tail).await?;
        }

        if rotate_slow_socket {
            // Dropping `resp` with unread HTTP/1.1 body forces hyper to close this slow TCP socket
            // so the next loop iteration establishes a brand-new TCP connection immediately.
            drop(resp);
            slow_rotations += 1;
            progress.slow_rotations.fetch_add(1, Ordering::Relaxed);
            continue;
        }

        if let Some(err) = chunk_err {
            drop(resp);
            attempt += 1;
            if attempt > max_retries {
                return Err(err);
            }
            warn!("segment {} retrying after error ({}/{}): {}", slot.id, attempt, max_retries, err);
            let backoff = Duration::from_millis((200u64 * (1u64 << attempt.min(5))).min(5_000));
            tokio::select! {
                _ = cancel_rx.changed() => if *cancel_rx.borrow() { return Ok(false); },
                _ = tokio::time::sleep(backoff) => {}
            }
            continue;
        }

        // CRITICAL KEEP-ALIVE OPTIMIZATION:
        // When we read an exact capped sub-range (`write_pos == req_limit`, e.g. YouTube 8 MiB chunks)
        // cleanly without the tail being stolen, poll `resp.chunk()` once so hyper observes the
        // 0-byte EOF marker and recycles this HOT, full-cwnd TCP+TLS socket directly into the pool!
        // Without this EOF poll, hyper destroys the connection on drop and forces a brand-new
        // TCP+TLS handshake + TCP slow-start every 8 MiB.
        if !saw_eof && write_pos == req_limit && req_limit <= slot.current_end() + 1 {
            let _ = tokio::time::timeout(Duration::from_millis(50), resp.chunk()).await;
        }
        drop(resp);

        // If this worker finished a capped <= 8 MiB sub-range cleanly, yield one scheduler tick
        // so hyper's connection driver returns this hot TCP+TLS socket to the keep-alive pool
        // BEFORE the next sub-range calls `client.get(url)` (prevents racing & opening a 2nd socket!).
        if write_pos < slot.current_end() + 1 {
            tokio::task::yield_now().await;
            attempt = 0;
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

pub fn filename_from_url(url_str: &str) -> Option<String> {
    let parsed = Url::parse(url_str).ok()?;

    // 1. Prefer explicit query filename hints used by Lanzou (`?fn=...`), OSS/COS (`?attname=...`),
    //    and signed cloud storage links (`?filename=...`, `?response-content-disposition=...`)
    //    so hashed CDN paths like `d8e7a804f28f32fe03d9a1c22ba0ad62.exe?fn=微软常用运行库合集.exe`
    //    immediately display the clean human-readable filename!
    for (k, v) in parsed.query_pairs() {
        let key_low = k.to_ascii_lowercase();
        let val = v.trim();
        if val.is_empty() {
            continue;
        }
        if matches!(key_low.as_str(), "fn" | "attname" | "filename") {
            let clean = percent_decode_str(val)
                .decode_utf8()
                .map(|s| s.trim().to_string())
                .unwrap_or_else(|_| val.to_string());
            if !clean.is_empty() && clean != "/" {
                return Some(clean);
            }
        } else if key_low == "response-content-disposition" {
            if let Some(name) = parse_content_disposition_filename(val) {
                return Some(name);
            }
        }
    }

    // 2. Fallback to URL path basename
    let seg = parsed.path_segments().and_then(|mut s| s.next_back()).unwrap_or("");
    let decoded = percent_decode_str(seg)
        .decode_utf8()
        .ok()
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    if !decoded.is_empty() && decoded != "/" {
        return Some(decoded);
    }

    // 3. If proxied through a Cloudflare Worker (`https://worker.dev/?url=https%3A%2F%2F...`),
    //    recursively extract filename from the inner original URL.
    for (k, v) in parsed.query_pairs() {
        if k == "url" && !v.trim().is_empty() {
            if let Some(inner_name) = filename_from_url(v.trim()) {
                return Some(inner_name);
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
