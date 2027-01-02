use crate::bt_engine::parse_torrent_preview_bytes;
use crate::model::TorrentPreviewResponse;
use percent_encoding::percent_decode_str;
use reqwest::{Client, StatusCode};
use serde_json::json;
use std::collections::HashSet;
use std::path::Path;
use std::time::Duration;
use tracing::{info, warn};
use url::Url;

/// Default cloud metadata pre-fetch endpoint (fetches only tens of KB of `.torrent` metainfo;
/// 100% of actual torrent payload traffic always runs locally through aria2).
pub const DEFAULT_TORRENT_META_URL: &str = "https://so-api.wulindan.cc.cd/torrent-meta";

/// Timeout budget for VPS `/torrent-meta` requests before silently falling back to local DHT.
pub const TORRENT_META_TIMEOUT_SECS: u64 = 28;

/// Cap merged tracker lists to 20~35 active sources so dead/slow trackers never stall aria2.
pub const MAX_MERGED_TRACKERS: usize = 32;

/// Curated, high-availability public BT trackers (strictly `udp://`, `http://`, `https://`).
pub const CURATED_PUBLIC_TRACKERS: &[&str] = &[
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
];

#[derive(Debug, Clone)]
pub struct CloudTorrentMetaHit {
    pub bytes: Vec<u8>,
    pub preview: TorrentPreviewResponse,
    pub header_infohash: Option<String>,
    pub cache_status: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CloudTorrentMetaFallbackReason {
    MissingAppKey,
    MetadataTimeout404,
    RateLimited429,
    ServerError(u16),
    HttpStatus(u16),
    Timeout,
    NetworkError,
    InvalidPayload,
    InfoHashMismatch,
}

impl CloudTorrentMetaFallbackReason {
    pub fn user_hint(&self) -> &'static str {
        match self {
            Self::MetadataTimeout404 => "云端未命中种子，已切回本地 DHT 解析",
            Self::RateLimited429 => "云端解析繁忙，已切回本地 DHT 解析",
            Self::Timeout => "云端拉取超时，已切回本地 DHT 解析",
            _ => "云端未命中种子，已切回本地 DHT 解析",
        }
    }
}

#[derive(Debug, Clone)]
pub enum CloudTorrentMetaResult {
    Hit(CloudTorrentMetaHit),
    Fallback {
        reason: CloudTorrentMetaFallbackReason,
    },
}

/// Decodes an RFC-4648 Base32-encoded 20-byte BitTorrent v1 InfoHash (32 chars) into 40-char lowercase hex.
pub fn decode_base32_info_hash(input: &str) -> Option<String> {
    let clean = input.trim().to_ascii_uppercase();
    if clean.len() != 32 {
        return None;
    }
    let mut bits: u64 = 0;
    let mut bit_count: u32 = 0;
    let mut bytes = Vec::with_capacity(20);
    for ch in clean.bytes() {
        let val: u64 = match ch {
            b'A'..=b'Z' => (ch - b'A') as u64,
            b'2'..=b'7' => (ch - b'2' + 26) as u64,
            _ => return None,
        };
        bits = (bits << 5) | val;
        bit_count += 5;
        while bit_count >= 8 {
            bit_count -= 8;
            bytes.push(((bits >> bit_count) & 0xFF) as u8);
        }
    }
    if bytes.len() != 20 {
        return None;
    }
    let mut hex = String::with_capacity(40);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{b:02x}");
    }
    Some(hex)
}

/// Extracts and normalizes a canonical 40-char lowercase hex BitTorrent v1 InfoHash from:
/// - a `magnet:?` URI (`xt=urn:btih:<40-hex>` or `xt=urn:btih:<32-base32>`)
/// - a bare 40-char hex InfoHash
/// - a bare 32-char Base32 InfoHash
pub fn extract_and_normalize_info_hash(source: &str) -> Option<String> {
    let trimmed = source.trim();
    if trimmed.len() == 40 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Some(trimmed.to_ascii_lowercase());
    }
    if trimmed.len() == 32 && trimmed.bytes().all(|b| b.is_ascii_alphanumeric()) {
        if let Some(hex) = decode_base32_info_hash(trimmed) {
            return Some(hex);
        }
    }
    if !trimmed.to_ascii_lowercase().starts_with("magnet:?") {
        return None;
    }
    let query = trimmed.split_once('?')?.1;
    for pair in query.split('&') {
        let Some((k, v)) = pair.split_once('=') else {
            continue;
        };
        if !k.eq_ignore_ascii_case("xt") {
            continue;
        }
        let decoded = percent_decode_str(v).decode_utf8_lossy();
        let low = decoded.trim().to_ascii_lowercase();
        if let Some(hash_raw) = low.strip_prefix("urn:btih:") {
            let hash = hash_raw.trim();
            if hash.len() == 40 && hash.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Some(hash.to_string());
            }
            if hash.len() == 32 {
                if let Some(hex) = decode_base32_info_hash(hash) {
                    return Some(hex);
                }
            }
        }
    }
    None
}

/// Validates and normalizes a single BT tracker URL.
/// Strictly permits ONLY `udp://`, `http://`, and `https://` schemes with a non-empty host.
/// Lowercases scheme and host (including `udp://` non-special URLs) while preserving explicit port/path.
pub fn normalize_tracker_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.contains(',') {
        return None;
    }
    let parsed = Url::parse(trimmed).ok()?;
    let scheme = parsed.scheme().to_ascii_lowercase();
    if !matches!(scheme.as_str(), "udp" | "http" | "https") {
        return None;
    }
    let host = parsed.host_str().map(str::trim).filter(|h| !h.is_empty())?;
    let host_lower = host.to_ascii_lowercase();

    // Preserve explicit `:port` from raw authority when specified (e.g. `:443` / `:80`),
    // while normalizing scheme and host to lowercase for consistent matching across udp/http/https.
    let after_scheme = trimmed.split_once("://")?.1;
    let authority_end = after_scheme
        .find(['/', '?', '#'])
        .unwrap_or(after_scheme.len());
    let authority = &after_scheme[..authority_end];
    let rest = &after_scheme[authority_end..];

    let normalized_authority = if let Some(colon_idx) = authority.rfind(':') {
        let port_part = &authority[colon_idx + 1..];
        if !port_part.is_empty() && port_part.bytes().all(|b| b.is_ascii_digit()) {
            format!("{host_lower}:{port_part}")
        } else {
            host_lower
        }
    } else if let Some(port) = parsed.port() {
        format!("{host_lower}:{port}")
    } else {
        host_lower
    };

    Some(format!("{scheme}://{normalized_authority}{rest}"))
}

fn tracker_dedup_key(normalized_url: &str) -> String {
    if let Ok(parsed) = Url::parse(normalized_url) {
        let scheme = parsed.scheme().to_ascii_lowercase();
        let host = parsed
            .host_str()
            .unwrap_or("")
            .to_ascii_lowercase();
        let effective_port = parsed.port_or_known_default().unwrap_or(0);
        let path = parsed.path();
        let query = parsed.query().unwrap_or("");
        format!("{scheme}://{host}:{effective_port}{path}?{query}")
    } else {
        normalized_url.to_ascii_lowercase()
    }
}

/// Extracts, filters (`udp://`, `http://`, `https://`), and deduplicates `tr=` trackers from a magnet URI.
pub fn extract_magnet_trackers(source: &str) -> Vec<String> {
    let trimmed = source.trim();
    let Some(query) = trimmed.split_once('?').map(|(_, q)| q) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for pair in query.split('&') {
        let Some((k, v)) = pair.split_once('=') else {
            continue;
        };
        if !k.eq_ignore_ascii_case("tr") {
            continue;
        }
        let decoded = percent_decode_str(v).decode_utf8_lossy();
        if let Some(norm) = normalize_tracker_url(&decoded) {
            if seen.insert(tracker_dedup_key(&norm)) {
                out.push(norm);
            }
        }
    }
    out
}

/// Merges `primary` trackers (e.g. from magnet `tr=`), `secondary` trackers (e.g. auto-synced cache),
/// and curated built-in public trackers, filtering strictly to `udp://`, `http://`, `https://`,
/// deduplicating, and capping at `max_count` (typically `MAX_MERGED_TRACKERS = 32`).
pub fn merge_and_dedup_trackers(
    primary: &[String],
    secondary: &[String],
    include_builtins: bool,
    max_count: usize,
) -> Vec<String> {
    let cap = max_count.max(1);
    let mut seen = HashSet::with_capacity(cap);
    let mut merged = Vec::with_capacity(cap);

    let mut push_one = |raw: &str| {
        if merged.len() >= cap {
            return;
        }
        if let Some(norm) = normalize_tracker_url(raw) {
            if seen.insert(tracker_dedup_key(&norm)) {
                merged.push(norm);
            }
        }
    };

    for t in primary {
        push_one(t);
    }
    for t in secondary {
        push_one(t);
    }
    if include_builtins {
        for &t in CURATED_PUBLIC_TRACKERS {
            push_one(t);
        }
    }

    merged
}

/// Formats merged/deduped trackers (`<= 32` entries) into an aria2-compatible comma-separated string.
pub fn format_aria2_tracker_csv(
    primary: &[String],
    secondary: &[String],
    include_builtins: bool,
) -> Option<String> {
    let merged = merge_and_dedup_trackers(
        primary,
        secondary,
        include_builtins,
        MAX_MERGED_TRACKERS,
    );
    if merged.is_empty() {
        None
    } else {
        Some(merged.join(","))
    }
}

/// Resolves the `/torrent-meta` endpoint URL.
/// Uses `DEFAULT_TORRENT_META_URL` by default; if the user configured a custom search gateway URL,
/// derives the sibling `/torrent-meta` endpoint on the same origin without modifying `/search`.
pub fn resolve_torrent_meta_url(custom_search_api_url: &str) -> String {
    let raw = custom_search_api_url.trim();
    if raw.is_empty() {
        return DEFAULT_TORRENT_META_URL.to_string();
    }
    let Ok(mut parsed) = Url::parse(raw) else {
        return DEFAULT_TORRENT_META_URL.to_string();
    };
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return DEFAULT_TORRENT_META_URL.to_string();
    }
    parsed.set_query(None);
    parsed.set_fragment(None);
    let path = parsed.path().trim_end_matches('/');
    let new_path = if let Some(prefix) = path.strip_suffix("/search") {
        format!("{prefix}/torrent-meta")
    } else if path.ends_with("/torrent-meta") {
        path.to_string()
    } else {
        "/torrent-meta".to_string()
    };
    parsed.set_path(&new_path);
    parsed.to_string()
}

/// Loads a cryptographically verified cached `.torrent` file from local cache dir or `save_dir` (0ms).
pub async fn load_local_cached_torrent_meta(
    data_dir: &Path,
    save_dir: &str,
    info_hash_lower: &str,
) -> Option<(Vec<u8>, TorrentPreviewResponse)> {
    let candidates = [
        data_dir
            .join("torrent-meta-cache")
            .join(format!("{info_hash_lower}.torrent")),
        Path::new(save_dir).join(format!("{info_hash_lower}.torrent")),
        Path::new(save_dir).join(format!("{}.torrent", info_hash_lower.to_ascii_uppercase())),
    ];

    for cand in candidates {
        if let Ok(bytes) = tokio::fs::read(&cand).await {
            if bytes.len() >= 40 && bytes.len() <= 16 * 1024 * 1024 && bytes[0] == b'd' {
                if let Ok(mut meta) = parse_torrent_preview_bytes(&bytes, "cached.torrent") {
                    meta.info_hash = meta.info_hash.to_ascii_lowercase();
                    if meta.info_hash.eq_ignore_ascii_case(info_hash_lower) {
                        info!(
                            info_hash = %info_hash_lower,
                            path = %cand.display(),
                            "Loaded verified local cached .torrent metadata (0ms)"
                        );
                        return Some((bytes, meta));
                    }
                }
            }
        }
    }
    None
}

/// Saves verified `.torrent` metadata bytes into `<data_dir>/torrent-meta-cache/<info_hash>.torrent`
/// so future resumes or re-adds resolve instantly offline.
pub async fn save_local_cached_torrent_meta(
    data_dir: &Path,
    info_hash_lower: &str,
    bytes: &[u8],
) {
    if info_hash_lower.len() != 40 || !info_hash_lower.bytes().all(|b| b.is_ascii_hexdigit()) {
        return;
    }
    let cache_dir = data_dir.join("torrent-meta-cache");
    if tokio::fs::create_dir_all(&cache_dir).await.is_ok() {
        let target = cache_dir.join(format!("{info_hash_lower}.torrent"));
        let _ = tokio::fs::write(target, bytes).await;
    }
}

/// Requests `.torrent` metadata bytes from the VPS `/torrent-meta` endpoint.
/// - Sends `POST {endpoint}` with `Content-Type: application/json`, `X-App-Key`,
///   and JSON body `{ "magnet": ..., "trackers": [...] }`.
/// - Never logs or echoes `X-App-Key`.
/// - Strictly verifies bencode structure and `info_hash` match before returning `Hit`.
/// - Any 404/429/5xx/timeout/network/validation failure gracefully returns `Fallback`.
pub async fn fetch_cloud_torrent_meta(
    client: &Client,
    endpoint: &str,
    app_key: Option<&str>,
    magnet: &str,
    trackers: &[String],
    expected_info_hash: Option<&str>,
    timeout: Duration,
) -> CloudTorrentMetaResult {
    let Some(key) = app_key.map(str::trim).filter(|s| !s.is_empty()) else {
        warn!("Cloud /torrent-meta skipped: X-App-Key unavailable; falling back to local DHT");
        return CloudTorrentMetaResult::Fallback {
            reason: CloudTorrentMetaFallbackReason::MissingAppKey,
        };
    };

    let filtered_trackers = merge_and_dedup_trackers(trackers, &[], false, MAX_MERGED_TRACKERS);
    let payload = json!({
        "magnet": magnet.trim(),
        "trackers": filtered_trackers,
    });

    let body_bytes = match serde_json::to_vec(&payload) {
        Ok(b) => b,
        Err(_) => {
            return CloudTorrentMetaResult::Fallback {
                reason: CloudTorrentMetaFallbackReason::InvalidPayload,
            };
        }
    };

    let req = client
        .post(endpoint)
        .timeout(timeout)
        .header("Content-Type", "application/json")
        .header("Accept", "application/x-bittorrent, application/octet-stream, */*")
        .header("X-App-Key", key)
        .body(body_bytes);

    let resp = match req.send().await {
        Ok(r) => r,
        Err(e) => {
            let reason = if e.is_timeout() {
                warn!("Cloud /torrent-meta timed out after {}s; falling back to local DHT", timeout.as_secs());
                CloudTorrentMetaFallbackReason::Timeout
            } else {
                warn!("Cloud /torrent-meta request failed; falling back to local DHT");
                CloudTorrentMetaFallbackReason::NetworkError
            };
            return CloudTorrentMetaResult::Fallback { reason };
        }
    };

    let status = resp.status();
    if status != StatusCode::OK {
        let code = status.as_u16();
        let reason = match code {
            404 => CloudTorrentMetaFallbackReason::MetadataTimeout404,
            429 => CloudTorrentMetaFallbackReason::RateLimited429,
            500..=599 => CloudTorrentMetaFallbackReason::ServerError(code),
            _ => CloudTorrentMetaFallbackReason::HttpStatus(code),
        };
        warn!(status = code, "Cloud /torrent-meta returned non-200; falling back to local DHT");
        return CloudTorrentMetaResult::Fallback { reason };
    }

    let content_type = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    if !content_type.is_empty()
        && !content_type.contains("bittorrent")
        && !content_type.contains("octet-stream")
    {
        warn!(content_type = %content_type, "Cloud /torrent-meta returned unexpected Content-Type; falling back");
        return CloudTorrentMetaResult::Fallback {
            reason: CloudTorrentMetaFallbackReason::InvalidPayload,
        };
    }

    let header_infohash = resp
        .headers()
        .get("x-infohash")
        .and_then(|v| v.to_str().ok())
        .and_then(extract_and_normalize_info_hash);
    let cache_status = resp
        .headers()
        .get("x-meta-cache")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_ascii_uppercase())
        .filter(|s| !s.is_empty());

    let bytes = match tokio::time::timeout(Duration::from_secs(10), resp.bytes()).await {
        Ok(Ok(b)) => b.to_vec(),
        Ok(Err(_)) => {
            return CloudTorrentMetaResult::Fallback {
                reason: CloudTorrentMetaFallbackReason::NetworkError,
            };
        }
        Err(_) => {
            return CloudTorrentMetaResult::Fallback {
                reason: CloudTorrentMetaFallbackReason::Timeout,
            };
        }
    };

    if bytes.len() < 40 || bytes.len() > 16 * 1024 * 1024 || bytes[0] != b'd' {
        warn!(size = bytes.len(), "Cloud /torrent-meta payload is not a valid bencoded torrent");
        return CloudTorrentMetaResult::Fallback {
            reason: CloudTorrentMetaFallbackReason::InvalidPayload,
        };
    }

    let mut preview = match parse_torrent_preview_bytes(&bytes, "cloud.torrent") {
        Ok(p) => p,
        Err(e) => {
            warn!(err = %e, "Failed to parse .torrent bytes from cloud /torrent-meta");
            return CloudTorrentMetaResult::Fallback {
                reason: CloudTorrentMetaFallbackReason::InvalidPayload,
            };
        }
    };
    preview.info_hash = preview.info_hash.to_ascii_lowercase();

    if let Some(expected) = expected_info_hash {
        if !preview.info_hash.eq_ignore_ascii_case(expected) {
            warn!(
                expected = %expected,
                actual = %preview.info_hash,
                "Cloud /torrent-meta info_hash mismatch; rejecting payload"
            );
            return CloudTorrentMetaResult::Fallback {
                reason: CloudTorrentMetaFallbackReason::InfoHashMismatch,
            };
        }
    }
    if let Some(ref hdr_ih) = header_infohash {
        if !hdr_ih.eq_ignore_ascii_case(&preview.info_hash) {
            warn!(
                header = %hdr_ih,
                actual = %preview.info_hash,
                "Cloud /torrent-meta X-Infohash header mismatch; rejecting payload"
            );
            return CloudTorrentMetaResult::Fallback {
                reason: CloudTorrentMetaFallbackReason::InfoHashMismatch,
            };
        }
    }

    info!(
        info_hash = %preview.info_hash,
        name = %preview.name,
        total_bytes = preview.total_bytes,
        files = preview.files.len(),
        meta_bytes = bytes.len(),
        cache = cache_status.as_deref().unwrap_or("UNKNOWN"),
        "Cloud /torrent-meta resolved .torrent metadata"
    );

    CloudTorrentMetaResult::Hit(CloudTorrentMetaHit {
        bytes,
        preview,
        header_infohash,
        cache_status,
    })
}
