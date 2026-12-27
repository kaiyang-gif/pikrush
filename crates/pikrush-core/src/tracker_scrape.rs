use anyhow::{anyhow, Result};
use reqwest::Client;
use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::net::UdpSocket;
use tracing::debug;
use url::Url;

/// High-availability public BitTorrent trackers supporting BEP-15 UDP Scrape or BEP-48 HTTP/HTTPS Scrape.
/// Mixing UDP + HTTPS ensures live swarm health checking works even behind HTTP/SOCKS5 proxies or strict NATs.
pub const DEFAULT_SCRAPE_TRACKERS: &[&str] = &[
    "udp://tracker.opentrackr.org:1337/announce",
    "udp://open.stealth.si:80/announce",
    "udp://tracker.torrent.eu.org:451/announce",
    "udp://exodus.desync.com:6969/announce",
    "https://tracker.tamersunion.org:443/announce",
    "https://tracker.gbitt.info:443/announce",
    "https://tracker.bt4g.com:443/announce",
];

const UDP_PROTOCOL_ID: u64 = 0x41727101980;
const UDP_ACTION_CONNECT: u32 = 0;
const UDP_ACTION_SCRAPE: u32 = 2;
const UDP_BATCH_SIZE: usize = 64;
const HTTP_BATCH_SIZE: usize = 32;

#[derive(Debug, Clone, Default)]
pub struct SwarmHealth {
    pub info_hash: String,
    pub seeders: u32,
    pub leechers: u32,
    pub completed: u32,
    /// True if at least one live BitTorrent tracker answered our scrape request for this hash.
    pub verified: bool,
    /// Trackers that responded live (trackers reporting seeders > 0 ordered first) so downloads
    /// launched from search results immediately connect to verified active peers!
    pub live_trackers: Vec<String>,
}

#[derive(Debug, Clone, Copy)]
struct RawScrapeEntry {
    seeders: u32,
    completed: u32,
    leechers: u32,
}

fn hex_to_hash20(hex_str: &str) -> Option<[u8; 20]> {
    let s = hex_str.trim();
    if s.len() != 40 {
        return None;
    }
    let bytes = s.as_bytes();
    let mut out = [0u8; 20];
    for i in 0..20 {
        let hi = hex_nibble(bytes[i * 2])?;
        let lo = hex_nibble(bytes[i * 2 + 1])?;
        out[i] = (hi << 4) | lo;
    }
    Some(out)
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn hash20_to_hex(hash: &[u8; 20]) -> String {
    let mut out = String::with_capacity(40);
    for b in hash {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn percent_encode_hash20(hash: &[u8; 20]) -> String {
    let mut out = String::with_capacity(60);
    for b in hash {
        use std::fmt::Write;
        let _ = write!(&mut out, "%{b:02x}");
    }
    out
}

fn pseudo_tx_id(salt: u32) -> u32 {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0x1357_9BDF);
    nanos.wrapping_mul(2_654_435_761).wrapping_add(salt ^ 0x5A3C_96A5)
}

/// Real BEP-15 UDP Tracker batch scrape (`connect` -> `scrape`, up to 64 hashes per single datagram).
async fn scrape_udp_tracker(
    tracker_url: &str,
    hashes: &[[u8; 20]],
    timeout: Duration,
) -> Result<HashMap<[u8; 20], RawScrapeEntry>> {
    if hashes.is_empty() {
        return Ok(HashMap::new());
    }
    let parsed = Url::parse(tracker_url)?;
    let host = parsed
        .host_str()
        .ok_or_else(|| anyhow!("missing UDP tracker host"))?;
    let port = parsed.port().unwrap_or(80);

    let addrs: Vec<SocketAddr> = tokio::time::timeout(
        Duration::from_millis(1200),
        tokio::net::lookup_host((host, port)),
    )
    .await
    .map_err(|_| anyhow!("UDP tracker DNS timeout"))??
    .collect();

    // Prefer IPv4 address first for wider home-router compatibility
    let target = addrs
        .iter()
        .copied()
        .find(|a| a.is_ipv4())
        .or_else(|| addrs.first().copied())
        .ok_or_else(|| anyhow!("no socket address resolved for UDP tracker"))?;

    let bind_addr = if target.is_ipv6() {
        "[::]:0"
    } else {
        "0.0.0.0:0"
    };
    let sock = UdpSocket::bind(bind_addr).await?;
    sock.connect(target).await?;

    // 1. BEP-15 Connect handshake (16 bytes)
    let tx_connect = pseudo_tx_id(1);
    let mut connect_req = [0u8; 16];
    connect_req[0..8].copy_from_slice(&UDP_PROTOCOL_ID.to_be_bytes());
    connect_req[8..12].copy_from_slice(&UDP_ACTION_CONNECT.to_be_bytes());
    connect_req[12..16].copy_from_slice(&tx_connect.to_be_bytes());

    sock.send(&connect_req).await?;
    let mut connect_resp = [0u8; 64];
    let n = tokio::time::timeout(timeout, sock.recv(&mut connect_resp))
        .await
        .map_err(|_| anyhow!("UDP tracker connect timeout"))??;
    if n < 16 {
        return Err(anyhow!("UDP tracker connect response too short ({n} bytes)"));
    }
    let resp_action = u32::from_be_bytes(connect_resp[0..4].try_into()?);
    let resp_tx = u32::from_be_bytes(connect_resp[4..8].try_into()?);
    if resp_action != UDP_ACTION_CONNECT || resp_tx != tx_connect {
        return Err(anyhow!("UDP tracker connect mismatch"));
    }
    let conn_id = u64::from_be_bytes(connect_resp[8..16].try_into()?);

    // 2. BEP-15 Batch Scrape (up to 64 hashes per UDP datagram)
    let mut out = HashMap::with_capacity(hashes.len());
    for (batch_idx, chunk) in hashes.chunks(UDP_BATCH_SIZE).enumerate() {
        let tx_scrape = pseudo_tx_id(100 + batch_idx as u32);
        let mut req = Vec::with_capacity(16 + chunk.len() * 20);
        req.extend_from_slice(&conn_id.to_be_bytes());
        req.extend_from_slice(&UDP_ACTION_SCRAPE.to_be_bytes());
        req.extend_from_slice(&tx_scrape.to_be_bytes());
        for h in chunk {
            req.extend_from_slice(h);
        }

        sock.send(&req).await?;
        let mut resp_buf = vec![0u8; 8 + chunk.len() * 12 + 64];
        let rlen = tokio::time::timeout(timeout, sock.recv(&mut resp_buf))
            .await
            .map_err(|_| anyhow!("UDP tracker scrape timeout"))??;
        if rlen < 8 + chunk.len() * 12 {
            continue;
        }
        let s_action = u32::from_be_bytes(resp_buf[0..4].try_into()?);
        let s_tx = u32::from_be_bytes(resp_buf[4..8].try_into()?);
        if s_action != UDP_ACTION_SCRAPE || s_tx != tx_scrape {
            continue;
        }
        for (i, h) in chunk.iter().enumerate() {
            let base = 8 + i * 12;
            let seeders = u32::from_be_bytes(resp_buf[base..base + 4].try_into()?);
            let completed = u32::from_be_bytes(resp_buf[base + 4..base + 8].try_into()?);
            let leechers = u32::from_be_bytes(resp_buf[base + 8..base + 12].try_into()?);
            out.insert(
                *h,
                RawScrapeEntry {
                    seeders,
                    completed,
                    leechers,
                },
            );
        }
    }

    Ok(out)
}

/// Converts a BEP-48 HTTP/HTTPS `/announce` tracker URL into its `/scrape` endpoint.
pub fn announce_to_scrape_url(tracker_url: &str) -> Option<String> {
    let parsed = Url::parse(tracker_url.trim()).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    let path = parsed.path();
    let last_slash = path.rfind('/')?;
    let tail = &path[last_slash + 1..];
    if !tail.starts_with("announce") {
        return None;
    }
    let new_tail = tail.replacen("announce", "scrape", 1);
    let new_path = format!("{}{}", &path[..=last_slash], new_tail);
    let mut updated = parsed;
    updated.set_path(&new_path);
    Some(updated.to_string())
}

/// Minimal zero-dependency, fuzz-safe bencode decoder for BEP-48 HTTP `/scrape` responses.
#[derive(Debug)]
enum BVal<'a> {
    Int(i64),
    Bytes(&'a [u8]),
    List,
    Dict(Vec<(&'a [u8], BVal<'a>)>),
}

fn parse_bencode<'a>(input: &'a [u8], pos: &mut usize, depth: usize) -> Option<BVal<'a>> {
    if depth > 16 || *pos >= input.len() {
        return None;
    }
    match input[*pos] {
        b'i' => {
            *pos += 1;
            let start = *pos;
            while *pos < input.len() && input[*pos] != b'e' {
                *pos += 1;
            }
            if *pos >= input.len() {
                return None;
            }
            let num_str = std::str::from_utf8(&input[start..*pos]).ok()?;
            let val = num_str.parse::<i64>().ok()?;
            *pos += 1;
            Some(BVal::Int(val))
        }
        b'l' => {
            *pos += 1;
            while *pos < input.len() && input[*pos] != b'e' {
                let _ = parse_bencode(input, pos, depth + 1)?;
            }
            if *pos >= input.len() {
                return None;
            }
            *pos += 1;
            Some(BVal::List)
        }
        b'd' => {
            *pos += 1;
            let mut entries = Vec::new();
            while *pos < input.len() && input[*pos] != b'e' {
                let BVal::Bytes(key) = parse_bencode(input, pos, depth + 1)? else {
                    return None;
                };
                let val = parse_bencode(input, pos, depth + 1)?;
                entries.push((key, val));
            }
            if *pos >= input.len() {
                return None;
            }
            *pos += 1;
            Some(BVal::Dict(entries))
        }
        b'0'..=b'9' => {
            let start = *pos;
            while *pos < input.len() && input[*pos].is_ascii_digit() {
                *pos += 1;
            }
            if *pos >= input.len() || input[*pos] != b':' {
                return None;
            }
            let len: usize = std::str::from_utf8(&input[start..*pos]).ok()?.parse().ok()?;
            *pos += 1;
            if *pos + len > input.len() {
                return None;
            }
            let slice = &input[*pos..*pos + len];
            *pos += len;
            Some(BVal::Bytes(slice))
        }
        _ => None,
    }
}

fn parse_http_scrape_bencode(body: &[u8]) -> HashMap<[u8; 20], RawScrapeEntry> {
    let mut out = HashMap::new();
    let mut pos = 0;
    let Some(BVal::Dict(root)) = parse_bencode(body, &mut pos, 0) else {
        return out;
    };
    for (k, v) in root {
        if k != b"files" {
            continue;
        }
        let BVal::Dict(files) = v else {
            continue;
        };
        for (raw_hash, stats_val) in files {
            if raw_hash.len() != 20 {
                continue;
            }
            let Ok(hash_arr) = <[u8; 20]>::try_from(raw_hash) else {
                continue;
            };
            let BVal::Dict(fields) = stats_val else {
                continue;
            };
            let mut seeders = 0u32;
            let mut completed = 0u32;
            let mut leechers = 0u32;
            for (fk, fv) in fields {
                if let BVal::Int(n) = fv {
                    let u = n.max(0).min(u32::MAX as i64) as u32;
                    match fk {
                        b"complete" => seeders = u,
                        b"downloaded" => completed = u,
                        b"incomplete" => leechers = u,
                        _ => {}
                    }
                }
            }
            out.insert(
                hash_arr,
                RawScrapeEntry {
                    seeders,
                    completed,
                    leechers,
                },
            );
        }
    }
    out
}

/// Real BEP-48 HTTP/HTTPS Tracker batch `/scrape` (inherits Windows system proxy automatically!).
async fn scrape_http_tracker(
    client: &Client,
    tracker_url: &str,
    hashes: &[[u8; 20]],
    timeout: Duration,
) -> Result<HashMap<[u8; 20], RawScrapeEntry>> {
    let Some(scrape_base) = announce_to_scrape_url(tracker_url) else {
        return Ok(HashMap::new());
    };
    let mut out = HashMap::new();
    for chunk in hashes.chunks(HTTP_BATCH_SIZE) {
        let sep = if scrape_base.contains('?') { '&' } else { '?' };
        let query: String = chunk
            .iter()
            .map(|h| format!("info_hash={}", percent_encode_hash20(h)))
            .collect::<Vec<_>>()
            .join("&");
        let full_url = format!("{scrape_base}{sep}{query}");
        let resp = tokio::time::timeout(timeout, client.get(&full_url).send())
            .await
            .map_err(|_| anyhow!("HTTP tracker scrape timeout"))??;
        if !resp.status().is_success() {
            continue;
        }
        let body = tokio::time::timeout(timeout, resp.bytes())
            .await
            .map_err(|_| anyhow!("HTTP tracker scrape read timeout"))??;
        let parsed = parse_http_scrape_bencode(&body);
        out.extend(parsed);
    }
    Ok(out)
}

/// Concurrently scrapes multiple BitTorrent trackers (BEP-15 UDP + BEP-48 HTTP/HTTPS) in parallel
/// for a batch of 40-char hex `info_hash`es and returns live aggregated `(seeders, leechers, completed)`
/// plus verified responding tracker URLs.
pub async fn scrape_swarm_health(
    client: &Client,
    info_hashes: &[String],
    custom_trackers: &[String],
    timeout_ms: u64,
) -> HashMap<String, SwarmHealth> {
    let mut unique_hashes: Vec<[u8; 20]> = Vec::new();
    let mut seen_hashes: HashSet<[u8; 20]> = HashSet::new();
    for raw in info_hashes {
        if let Some(h20) = hex_to_hash20(raw) {
            if seen_hashes.insert(h20) {
                unique_hashes.push(h20);
            }
        }
    }
    if unique_hashes.is_empty() {
        return HashMap::new();
    }

    let trackers: Vec<String> = if !custom_trackers.is_empty() {
        custom_trackers.to_vec()
    } else {
        DEFAULT_SCRAPE_TRACKERS
            .iter()
            .map(|s| (*s).to_string())
            .collect()
    };

    let per_tracker_timeout = Duration::from_millis(timeout_ms.clamp(400, 6000));
    let mut handles = Vec::with_capacity(trackers.len());

    for tr in trackers {
        let hashes_copy = unique_hashes.clone();
        let http = client.clone();
        handles.push(tokio::spawn(async move {
            let res = if tr.starts_with("udp://") {
                scrape_udp_tracker(&tr, &hashes_copy, per_tracker_timeout).await
            } else if tr.starts_with("http://") || tr.starts_with("https://") {
                scrape_http_tracker(&http, &tr, &hashes_copy, per_tracker_timeout).await
            } else {
                Ok(HashMap::new())
            };
            match res {
                Ok(map) => Some((tr, map)),
                Err(e) => {
                    debug!(tracker = %tr, err = %e, "Tracker scrape skipped");
                    None
                }
            }
        }));
    }

    let mut aggregated: HashMap<[u8; 20], SwarmHealth> = unique_hashes
        .iter()
        .map(|h| {
            (
                *h,
                SwarmHealth {
                    info_hash: hash20_to_hex(h),
                    ..Default::default()
                },
            )
        })
        .collect();

    // Wait for all tracker probes (bounded by per-tracker timeout + 250ms slack)
    let overall_budget = per_tracker_timeout + Duration::from_millis(250);
    let results = tokio::time::timeout(overall_budget, async {
        let mut collected = Vec::with_capacity(handles.len());
        for h in handles {
            if let Ok(Some(item)) = h.await {
                collected.push(item);
            }
        }
        collected
    })
    .await
    .unwrap_or_default();

    for (tracker_url, map) in results {
        let responded_any = !map.is_empty();
        if !responded_any {
            continue;
        }
        for (h20, entry) in map {
            if let Some(health) = aggregated.get_mut(&h20) {
                health.verified = true;
                health.seeders = health.seeders.max(entry.seeders);
                health.leechers = health.leechers.max(entry.leechers);
                health.completed = health.completed.max(entry.completed);
                if entry.seeders > 0 {
                    if !health.live_trackers.contains(&tracker_url) {
                        health.live_trackers.insert(0, tracker_url.clone());
                    }
                } else if health.live_trackers.len() < 4 && !health.live_trackers.contains(&tracker_url) {
                    health.live_trackers.push(tracker_url.clone());
                }
            }
        }
    }

    aggregated
        .into_values()
        .map(|h| (h.info_hash.clone(), h))
        .collect()
}
