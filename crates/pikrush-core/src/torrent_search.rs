use crate::aria2_engine::extract_magnet_info_hash;
use crate::model::{
    MagnetHealthItem, SearchSourceKind, SearchSourceStat, TorrentSearchRequest,
    TorrentSearchResponse, TorrentSearchResult, TorrentSearchSource,
};
use crate::tracker_scrape::{scrape_swarm_health, DEFAULT_SCRAPE_TRACKERS};
use anyhow::{anyhow, Result};
use percent_encoding::{percent_decode_str, utf8_percent_encode, AsciiSet, NON_ALPHANUMERIC};
use reqwest::Client;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Semaphore;
use tracing::{debug, info};
use url::Url;

const SOURCE_TIMEOUT: Duration = Duration::from_secs(9);
const TORRENT_ENRICH_MAX_ITEMS: usize = 24;
const TORRENT_ENRICH_CONCURRENCY: usize = 8;
const TORRENT_ENRICH_ITEM_TIMEOUT: Duration = Duration::from_millis(2400);
const TORRENT_ENRICH_BUDGET: Duration = Duration::from_millis(3200);
const TORRENT_ENRICH_MAX_BYTES: usize = 2 * 1024 * 1024;

/// RFC 3986 unreserved-preserving query component encoding (keeps A-Z, a-z, 0-9, '-', '_', '.', '~' intact).
const URI_QUERY_ENCODE_SET: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~');

#[derive(Debug, Clone)]
struct RawSearchItem {
    title: String,
    info_hash: String,
    magnet: String,
    torrent_url: Option<String>,
    size_bytes: u64,
    reported_seeders: Option<u32>,
    reported_leechers: Option<u32>,
    reported_completed: Option<u32>,
    source_name: String,
    category: String,
    published_at: Option<String>,
    /// Trackers extracted from `.torrent` metainfo (used for live scraping & magnet enrichment).
    extra_trackers: Vec<String>,
    /// True if the `.torrent` metainfo explicitly embeds BEP-19 HTTP WebSeeds (`url-list`).
    has_webseed: bool,
}

#[derive(Debug, Clone)]
struct ParsedTorrentMeta {
    info_hash: String,
    total_bytes: u64,
    trackers: Vec<String>,
    has_webseed: bool,
}

/// Parses a raw `.torrent` file in memory via `librqbit::torrent_from_bytes` to recover exact
/// 40-char lowercase `info_hash`, total file byte size, embedded announce trackers, and BEP-19 WebSeed presence.
fn parse_torrent_metainfo_bytes(bytes: &[u8]) -> Option<ParsedTorrentMeta> {
    if bytes.len() < 40 || bytes.len() > TORRENT_ENRICH_MAX_BYTES || bytes[0] != b'd' {
        return None;
    }
    let meta = librqbit::torrent_from_bytes(bytes).ok()?;
    let info_hash = meta.info_hash.as_string().to_ascii_lowercase();
    if info_hash.len() != 40 {
        return None;
    }
    let total_bytes: u64 = if let Some(len) = meta.info.data.length {
        len
    } else if let Some(ref files) = meta.info.data.files {
        files.iter().fold(0u64, |acc, f| acc.saturating_add(f.length))
    } else {
        0
    };

    let mut trackers = Vec::new();
    let mut seen = HashSet::new();
    for raw in meta.iter_announce() {
        if let Ok(tr) = std::str::from_utf8(raw.as_ref()) {
            let trimmed = tr.trim();
            if (trimmed.starts_with("udp://")
                || trimmed.starts_with("http://")
                || trimmed.starts_with("https://"))
                && seen.insert(trimmed.to_string())
            {
                trackers.push(trimmed.to_string());
                if trackers.len() >= 8 {
                    break;
                }
            }
        }
    }

    let has_webseed = bytes.windows(10).any(|w| w == b"8:url-list");
    Some(ParsedTorrentMeta {
        info_hash,
        total_bytes,
        trackers,
        has_webseed,
    })
}

fn build_enriched_magnet(info_hash: &str, title: &str, trackers: &[String]) -> String {
    let encoded_dn = utf8_percent_encode(title.trim(), URI_QUERY_ENCODE_SET).to_string();
    let mut uri = format!("magnet:?xt=urn:btih:{info_hash}");
    if !encoded_dn.is_empty() {
        uri.push_str("&dn=");
        uri.push_str(&encoded_dn);
    }
    let mut seen = HashSet::new();
    let tr_list: Vec<String> = if !trackers.is_empty() {
        trackers.to_vec()
    } else {
        DEFAULT_SCRAPE_TRACKERS
            .iter()
            .take(5)
            .map(|s| (*s).to_string())
            .collect()
    };
    for tr in tr_list.into_iter().take(8) {
        if seen.insert(tr.clone()) {
            uri.push_str("&tr=");
            uri.push_str(&utf8_percent_encode(&tr, URI_QUERY_ENCODE_SET).to_string());
        }
    }
    uri
}

fn render_source_url(source: &TorrentSearchSource, query: &str) -> String {
    let encoded_q = utf8_percent_encode(query.trim(), URI_QUERY_ENCODE_SET).to_string();
    let mut url = source.url_template.replace("{query}", &encoded_q);
    let api_key = source.api_key.trim();
    if url.contains("{apikey}") {
        url = url.replace(
            "{apikey}",
            &utf8_percent_encode(api_key, URI_QUERY_ENCODE_SET).to_string(),
        );
    } else if !api_key.is_empty() && !url.to_ascii_lowercase().contains("apikey=") {
        let sep = if url.contains('?') { '&' } else { '?' };
        url.push_str(&format!(
            "{sep}apikey={}",
            utf8_percent_encode(api_key, URI_QUERY_ENCODE_SET)
        ));
    }
    url
}

fn query_matches_text(query: &str, title: &str, category: &str) -> bool {
    let tokens: Vec<String> = query
        .split_whitespace()
        .map(|t| t.trim().to_ascii_lowercase())
        .filter(|t| !t.is_empty())
        .collect();
    if tokens.is_empty() {
        return true;
    }
    let hay = format!("{} {}", title.to_ascii_lowercase(), category.to_ascii_lowercase());
    tokens.iter().all(|tok| hay.contains(tok))
}

/// Scores how directly a result title matches the search query:
/// `2` = all tokens appear in title, `1` = at least one token appears in title, `0` = metadata-only match.
fn title_relevance(query: &str, title: &str) -> u8 {
    let tokens: Vec<String> = query
        .split_whitespace()
        .map(|t| t.trim().to_ascii_lowercase())
        .filter(|t| !t.is_empty())
        .collect();
    if tokens.is_empty() {
        return 2;
    }
    let hay = title.to_ascii_lowercase();
    let hits = tokens.iter().filter(|tok| hay.contains(tok.as_str())).count();
    if hits == tokens.len() {
        2
    } else if hits > 0 {
        1
    } else {
        0
    }
}

fn parse_human_size(raw: &str) -> u64 {
    let s = raw.trim().replace(',', "");
    if let Ok(n) = s.parse::<u64>() {
        return n;
    }
    let low = s.to_ascii_lowercase();
    let num_end = low
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(low.len());
    let Ok(val) = low[..num_end].trim().parse::<f64>() else {
        return 0;
    };
    let unit = low[num_end..].trim();
    let mult: f64 = if unit.starts_with("tb") || unit.starts_with("tib") {
        1024.0 * 1024.0 * 1024.0 * 1024.0
    } else if unit.starts_with("gb") || unit.starts_with("gib") {
        1024.0 * 1024.0 * 1024.0
    } else if unit.starts_with("mb") || unit.starts_with("mib") {
        1024.0 * 1024.0
    } else if unit.starts_with("kb") || unit.starts_with("kib") {
        1024.0
    } else {
        1.0
    };
    (val * mult).max(0.0) as u64
}

fn xml_unescape(raw: &str) -> String {
    let mut s = raw.trim().to_string();
    if let Some(inner) = s
        .strip_prefix("<![CDATA[")
        .and_then(|x| x.strip_suffix("]]>"))
    {
        s = inner.trim().to_string();
    }
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
}

fn extract_xml_tag(block: &str, tag: &str) -> Option<String> {
    let open_pat = format!("<{tag}");
    let close_pat = format!("</{tag}>");
    let low = block.to_ascii_lowercase();
    let open_idx = low.find(&open_pat.to_ascii_lowercase())?;
    let after_open = &block[open_idx + open_pat.len()..];
    // Ensure tag boundary (space, '>', or '/')
    let first = after_open.chars().next()?;
    if first != '>' && !first.is_whitespace() && first != '/' {
        return None;
    }
    let gt_rel = after_open.find('>')?;
    let content_start = open_idx + open_pat.len() + gt_rel + 1;
    let rest_low = &low[content_start..];
    let close_rel = rest_low.find(&close_pat.to_ascii_lowercase())?;
    Some(xml_unescape(&block[content_start..content_start + close_rel]))
}

fn extract_xml_attr(tag_text: &str, attr_name: &str) -> Option<String> {
    let low = tag_text.to_ascii_lowercase();
    let needle = format!("{}=", attr_name.to_ascii_lowercase());
    let mut search_from = 0usize;
    while let Some(pos) = low[search_from..].find(&needle) {
        let abs = search_from + pos;
        if abs > 0 {
            let prev = tag_text.as_bytes()[abs - 1];
            if !prev.is_ascii_whitespace() {
                search_from = abs + needle.len();
                continue;
            }
        }
        let after = &tag_text[abs + needle.len()..];
        let quote = after.chars().next()?;
        if quote == '"' || quote == '\'' {
            let rest = &after[1..];
            let end = rest.find(quote)?;
            return Some(xml_unescape(&rest[..end]));
        }
        search_from = abs + needle.len();
    }
    None
}

fn find_first_magnet_in_text(text: &str) -> Option<String> {
    let low = text.to_ascii_lowercase();
    let pos = low.find("magnet:?xt=urn:")?;
    let token: String = text[pos..]
        .chars()
        .take_while(|c| !c.is_whitespace() && !matches!(c, '"' | '\'' | '<' | '>'))
        .collect();
    if token.len() > 24 {
        Some(xml_unescape(&token))
    } else {
        None
    }
}

fn parse_xml_feed(body: &str, source_name: &str, filter_query: Option<&str>) -> Vec<RawSearchItem> {
    let mut items = Vec::new();
    let low_body = body.to_ascii_lowercase();
    let mut cursor = 0usize;

    while let Some(rel_start) = low_body[cursor..].find("<item") {
        let start = cursor + rel_start;
        let next_ch = body[start + 5..].chars().next().unwrap_or(' ');
        if next_ch != '>' && !next_ch.is_whitespace() {
            cursor = start + 5;
            continue;
        }
        let Some(rel_end) = low_body[start..].find("</item>") else {
            break;
        };
        let block = &body[start..start + rel_end + 7];
        cursor = start + rel_end + 7;

        let title = extract_xml_tag(block, "title")
            .unwrap_or_default()
            .trim()
            .to_string();
        if title.is_empty() {
            continue;
        }

        let category = extract_xml_tag(block, "category").unwrap_or_default();
        if let Some(q) = filter_query {
            if !query_matches_text(q, &title, &category) {
                continue;
            }
        }

        let published_at = extract_xml_tag(block, "pubdate")
            .or_else(|| extract_xml_tag(block, "dc:date"))
            .filter(|s| !s.is_empty());

        let link = extract_xml_tag(block, "link").unwrap_or_default();
        let guid = extract_xml_tag(block, "guid").unwrap_or_default();
        let desc = extract_xml_tag(block, "description").unwrap_or_default();

        let mut size_bytes = extract_xml_tag(block, "size")
            .or_else(|| extract_xml_tag(block, "torrent:contentlength"))
            .map(|s| parse_human_size(&s))
            .unwrap_or(0);
        let mut reported_seeders: Option<u32> = extract_xml_tag(block, "torrent:seeds")
            .or_else(|| extract_xml_tag(block, "seeders"))
            .and_then(|s| s.trim().parse::<u32>().ok());
        let mut reported_leechers: Option<u32> = extract_xml_tag(block, "torrent:peers")
            .or_else(|| extract_xml_tag(block, "leechers"))
            .and_then(|s| s.trim().parse::<u32>().ok());
        let mut reported_completed: Option<u32> = None;

        let mut info_hash = extract_xml_tag(block, "torrent:infohash")
            .or_else(|| extract_xml_tag(block, "infohash"))
            .and_then(|s| extract_magnet_info_hash(&s))
            .unwrap_or_default();
        let mut magnet = extract_xml_tag(block, "torrent:magneturi")
            .or_else(|| extract_xml_tag(block, "magneturi"))
            .filter(|s| s.to_ascii_lowercase().starts_with("magnet:?"))
            .unwrap_or_default();
        let mut torrent_url: Option<String> = None;

        // Parse `<enclosure ... />`
        let low_block = block.to_ascii_lowercase();
        if let Some(enc_idx) = low_block.find("<enclosure") {
            if let Some(gt) = block[enc_idx..].find('>') {
                let enc_tag = &block[enc_idx..=enc_idx + gt];
                if let Some(u) = extract_xml_attr(enc_tag, "url") {
                    if u.to_ascii_lowercase().starts_with("magnet:?") {
                        if magnet.is_empty() {
                            magnet = u;
                        }
                    } else if u.starts_with("http://") || u.starts_with("https://") {
                        torrent_url = Some(u);
                    }
                }
                if size_bytes == 0 {
                    if let Some(l) = extract_xml_attr(enc_tag, "length") {
                        size_bytes = parse_human_size(&l);
                    }
                }
            }
        }

        // Parse Torznab / Newznab `<torznab:attr name="..." value="..."/>`
        let mut attr_cur = 0usize;
        while let Some(pos) = low_block[attr_cur..].find(":attr") {
            let abs = attr_cur + pos;
            let Some(gt) = block[abs..].find('>') else {
                break;
            };
            let tag_slice = &block[abs..=abs + gt];
            attr_cur = abs + gt + 1;
            let Some(name) = extract_xml_attr(tag_slice, "name") else {
                continue;
            };
            let Some(val) = extract_xml_attr(tag_slice, "value") else {
                continue;
            };
            match name.to_ascii_lowercase().as_str() {
                "seeders" => {
                    if let Ok(n) = val.trim().parse::<u32>() {
                        reported_seeders = Some(n);
                    }
                }
                "peers" => {
                    if let Ok(n) = val.trim().parse::<u32>() {
                        // Torznab `peers` is typically seeders + leechers; convert cleanly if seeders known
                        let seeds = reported_seeders.unwrap_or(0);
                        reported_leechers = Some(n.saturating_sub(seeds));
                    }
                }
                "leechers" => {
                    if let Ok(n) = val.trim().parse::<u32>() {
                        reported_leechers = Some(n);
                    }
                }
                "grabs" | "completed" => {
                    if let Ok(n) = val.trim().parse::<u32>() {
                        reported_completed = Some(n);
                    }
                }
                "size" => {
                    if size_bytes == 0 {
                        size_bytes = parse_human_size(&val);
                    }
                }
                "infohash" => {
                    if info_hash.is_empty() {
                        if let Some(h) = extract_magnet_info_hash(&val) {
                            info_hash = h;
                        }
                    }
                }
                "magneturl" => {
                    if magnet.is_empty() && val.to_ascii_lowercase().starts_with("magnet:?") {
                        magnet = val;
                    }
                }
                _ => {}
            }
        }

        if magnet.is_empty() {
            if link.to_ascii_lowercase().starts_with("magnet:?") {
                magnet = link.clone();
            } else if let Some(m) = find_first_magnet_in_text(&desc)
                .or_else(|| find_first_magnet_in_text(&guid))
            {
                magnet = m;
            }
        }
        if torrent_url.is_none()
            && (link.starts_with("http://") || link.starts_with("https://"))
            && (link.to_ascii_lowercase().contains(".torrent")
                || link.to_ascii_lowercase().contains("/download"))
        {
            torrent_url = Some(link.clone());
        }
        if info_hash.is_empty() {
            info_hash = extract_magnet_info_hash(&magnet)
                .or_else(|| extract_magnet_info_hash(&guid))
                .unwrap_or_default();
        }
        if magnet.is_empty() && !info_hash.is_empty() {
            magnet = build_enriched_magnet(&info_hash, &title, &[]);
        }
        if magnet.is_empty() && torrent_url.is_none() {
            continue;
        }

        items.push(RawSearchItem {
            title,
            info_hash,
            magnet,
            torrent_url,
            size_bytes,
            reported_seeders,
            reported_leechers,
            reported_completed,
            source_name: source_name.to_string(),
            category,
            published_at,
            extra_trackers: Vec::new(),
            has_webseed: false,
        });
    }

    items
}

fn parse_archive_org_json(body: &str, source_name: &str) -> Vec<RawSearchItem> {
    let Ok(val) = serde_json::from_str::<Value>(body) else {
        return Vec::new();
    };
    let Some(docs) = val
        .get("response")
        .and_then(|r| r.get("docs"))
        .and_then(|d| d.as_array())
    else {
        return Vec::new();
    };

    let mut items = Vec::with_capacity(docs.len());
    for doc in docs {
        let Some(id) = doc.get("identifier").and_then(|v| v.as_str()) else {
            continue;
        };
        let id = id.trim();
        if id.is_empty() {
            continue;
        }
        let title = doc
            .get("title")
            .and_then(|v| {
                v.as_str()
                    .map(str::to_string)
                    .or_else(|| v.as_array().and_then(|a| a.first()).and_then(|x| x.as_str()).map(str::to_string))
            })
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| id.to_string());

        let size_bytes = doc
            .get("item_size")
            .and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse().ok())))
            .unwrap_or(0);
        let downloads = doc
            .get("downloads")
            .and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse().ok())))
            .unwrap_or(0)
            .min(u32::MAX as u64) as u32;
        let category = doc
            .get("mediatype")
            .and_then(|v| v.as_str())
            .unwrap_or("archive")
            .to_string();
        let published_at = doc
            .get("publicdate")
            .and_then(|v| v.as_str())
            .map(|s| s.chars().take(10).collect());

        let raw_btih = doc.get("btih").and_then(|v| {
            v.as_str()
                .map(str::to_string)
                .or_else(|| v.as_array().and_then(|a| a.first()).and_then(|x| x.as_str()).map(str::to_string))
        });
        let info_hash = raw_btih
            .as_deref()
            .and_then(extract_magnet_info_hash)
            .unwrap_or_default();
        let torrent_url = Some(format!(
            "https://archive.org/download/{id}/{id}_archive.torrent"
        ));
        let magnet = if !info_hash.is_empty() {
            build_enriched_magnet(&info_hash, &title, &[])
        } else {
            String::new()
        };

        items.push(RawSearchItem {
            title,
            info_hash,
            magnet,
            torrent_url,
            size_bytes,
            // Archive.org hosts permanent HTTP WebSeeds on every `.torrent`, so mark reported_seeders None
            // and let live tracker scrape augment peer counts while preserving Archive.org's direct `.torrent`!
            reported_seeders: None,
            reported_leechers: None,
            reported_completed: if downloads > 0 { Some(downloads) } else { None },
            source_name: source_name.to_string(),
            category,
            published_at,
            extra_trackers: Vec::new(),
            has_webseed: false,
        });
    }
    items
}

fn json_str_any<'a>(obj: &'a serde_json::Map<String, Value>, keys: &[&str]) -> Option<&'a str> {
    for &k in keys {
        if let Some(s) = obj.get(k).and_then(|v| v.as_str()).map(str::trim) {
            if !s.is_empty() {
                return Some(s);
            }
        }
    }
    None
}

fn json_u64_any(obj: &serde_json::Map<String, Value>, keys: &[&str]) -> Option<u64> {
    for &k in keys {
        if let Some(v) = obj.get(k) {
            if let Some(n) = v.as_u64() {
                return Some(n);
            }
            if let Some(s) = v.as_str() {
                let parsed = parse_human_size(s);
                if parsed > 0 || s.trim() == "0" {
                    return Some(parsed);
                }
            }
        }
    }
    None
}

fn parse_generic_json(body: &str, source_name: &str) -> Vec<RawSearchItem> {
    let Ok(val) = serde_json::from_str::<Value>(body) else {
        return Vec::new();
    };
    let arr_opt = val.as_array().or_else(|| {
        for key in ["results", "Results", "data", "items", "torrents", "list"] {
            if let Some(a) = val.get(key).and_then(|v| v.as_array()) {
                return Some(a);
            }
        }
        None
    });
    let Some(arr) = arr_opt else {
        return Vec::new();
    };

    let mut items = Vec::with_capacity(arr.len());
    for entry in arr {
        let Some(obj) = entry.as_object() else {
            continue;
        };
        let Some(title) = json_str_any(obj, &["title", "name", "Title", "Name"]) else {
            continue;
        };

        let mut magnet = json_str_any(
            obj,
            &["magnet", "magnet_url", "MagnetUri", "magnetUrl", "magnet_uri"],
        )
        .unwrap_or("")
        .to_string();
        let mut info_hash = json_str_any(obj, &["info_hash", "infoHash", "InfoHash", "hash"])
            .and_then(extract_magnet_info_hash)
            .unwrap_or_default();
        let torrent_url = json_str_any(obj, &["torrent_url", "torrentUrl", "Link", "download_url", "url"])
            .filter(|u| u.starts_with("http://") || u.starts_with("https://"))
            .map(str::to_string);

        if info_hash.is_empty() && !magnet.is_empty() {
            info_hash = extract_magnet_info_hash(&magnet).unwrap_or_default();
        }
        if magnet.is_empty() && !info_hash.is_empty() {
            magnet = build_enriched_magnet(&info_hash, title, &[]);
        }
        if magnet.is_empty() && torrent_url.is_none() {
            continue;
        }

        let size_bytes = json_u64_any(obj, &["size_bytes", "size", "Size", "length", "bytes"]).unwrap_or(0);
        let reported_seeders = json_u64_any(obj, &["seeders", "Seeders", "seeds", "complete"])
            .map(|n| n.min(u32::MAX as u64) as u32);
        let reported_leechers = json_u64_any(obj, &["leechers", "Leechers", "peers", "incomplete"])
            .map(|n| n.min(u32::MAX as u64) as u32);
        let reported_completed = json_u64_any(obj, &["completed", "grabs", "Grabs", "downloads"])
            .map(|n| n.min(u32::MAX as u64) as u32);
        let category = json_str_any(obj, &["category", "CategoryDesc", "type"])
            .unwrap_or("")
            .to_string();
        let published_at = json_str_any(
            obj,
            &["published_at", "PublishDate", "pubDate", "created_at", "date", "added"],
        )
        .map(str::to_string);

        items.push(RawSearchItem {
            title: title.to_string(),
            info_hash,
            magnet,
            torrent_url,
            size_bytes,
            reported_seeders,
            reported_leechers,
            reported_completed,
            source_name: source_name.to_string(),
            category,
            published_at,
            extra_trackers: Vec::new(),
            has_webseed: false,
        });
    }

    items
}

fn deduplicate_raw_items(all_raw: Vec<RawSearchItem>) -> Vec<RawSearchItem> {
    let mut dedup_map: HashMap<String, RawSearchItem> = HashMap::new();
    let mut order_keys: Vec<String> = Vec::new();

    for item in all_raw {
        let key = if !item.info_hash.is_empty() {
            format!("ih:{}", item.info_hash)
        } else if let Some(ref tu) = item.torrent_url {
            format!("url:{}", tu.to_ascii_lowercase())
        } else {
            format!("title:{}", item.title.to_ascii_lowercase())
        };

        if let Some(existing) = dedup_map.get_mut(&key) {
            if item.title.len() > existing.title.len() {
                existing.title = item.title;
            }
            if existing.size_bytes == 0 && item.size_bytes > 0 {
                existing.size_bytes = item.size_bytes;
            }
            if existing.torrent_url.is_none() && item.torrent_url.is_some() {
                existing.torrent_url = item.torrent_url;
            }
            if existing.magnet.is_empty() && !item.magnet.is_empty() {
                existing.magnet = item.magnet;
            }
            existing.has_webseed |= item.has_webseed;
            for tr in item.extra_trackers {
                if !existing.extra_trackers.contains(&tr) && existing.extra_trackers.len() < 8 {
                    existing.extra_trackers.push(tr);
                }
            }
            existing.reported_seeders = match (existing.reported_seeders, item.reported_seeders) {
                (Some(a), Some(b)) => Some(a.max(b)),
                (a, b) => a.or(b),
            };
            existing.reported_leechers = match (existing.reported_leechers, item.reported_leechers) {
                (Some(a), Some(b)) => Some(a.max(b)),
                (a, b) => a.or(b),
            };
            existing.reported_completed = match (existing.reported_completed, item.reported_completed) {
                (Some(a), Some(b)) => Some(a.max(b)),
                (a, b) => a.or(b),
            };
            if !existing.source_name.contains(&item.source_name) {
                existing.source_name = format!("{} + {}", existing.source_name, item.source_name);
            }
        } else {
            order_keys.push(key.clone());
            dedup_map.insert(key, item);
        }
    }

    order_keys
        .into_iter()
        .filter_map(|k| dedup_map.remove(&k))
        .collect()
}

/// Concurrently fetches `.torrent` files for items that provide a direct `torrent_url` without an
/// explicit `info_hash` (e.g. FOSS Torrents RSS or generic RSS/Torznab feeds), parsing their exact
/// SHA-1 `info_hash`, total file size, embedded trackers, and BEP-19 WebSeeds (`url-list`) within
/// a tight parallel budget so they participate in live tracker scraping & never get falsely dropped.
async fn enrich_missing_torrent_metadata(
    client: &Client,
    items: &mut [RawSearchItem],
    query: &str,
) {
    let mut candidate_indices: Vec<usize> = items
        .iter()
        .enumerate()
        .filter(|(_, item)| {
            item.info_hash.is_empty()
                && item
                    .torrent_url
                    .as_deref()
                    .map(|u| u.starts_with("http://") || u.starts_with("https://"))
                    .unwrap_or(false)
        })
        .map(|(idx, _)| idx)
        .collect();

    if candidate_indices.is_empty() {
        return;
    }

    // Prioritize items whose titles match the search query directly
    candidate_indices.sort_by(|&a, &b| {
        title_relevance(query, &items[b].title).cmp(&title_relevance(query, &items[a].title))
    });
    candidate_indices.truncate(TORRENT_ENRICH_MAX_ITEMS);

    let sem = Arc::new(Semaphore::new(TORRENT_ENRICH_CONCURRENCY));
    let (tx, mut rx) = tokio::sync::mpsc::channel::<(usize, ParsedTorrentMeta)>(candidate_indices.len());
    let total_tasks = candidate_indices.len();

    for idx in candidate_indices {
        let Some(url) = items[idx].torrent_url.clone() else {
            continue;
        };
        let http = client.clone();
        let sem_c = sem.clone();
        let tx_c = tx.clone();
        tokio::spawn(async move {
            let Ok(_permit) = sem_c.acquire_owned().await else {
                return;
            };
            let fetch = async {
                let resp = tokio::time::timeout(TORRENT_ENRICH_ITEM_TIMEOUT, http.get(&url).send())
                    .await
                    .ok()?
                    .ok()?;
                if !resp.status().is_success() {
                    return None;
                }
                if let Some(len) = resp.content_length() {
                    if len as usize > TORRENT_ENRICH_MAX_BYTES {
                        return None;
                    }
                }
                let bytes = tokio::time::timeout(TORRENT_ENRICH_ITEM_TIMEOUT, resp.bytes())
                    .await
                    .ok()?
                    .ok()?;
                parse_torrent_metainfo_bytes(&bytes)
            };
            if let Some(meta) = fetch.await {
                let _ = tx_c.send((idx, meta)).await;
            }
        });
    }
    drop(tx);

    let deadline = tokio::time::Instant::now() + TORRENT_ENRICH_BUDGET;
    let mut enriched_count = 0usize;
    while let Ok(Some((idx, meta))) = tokio::time::timeout_at(deadline, rx.recv()).await {
        if let Some(item) = items.get_mut(idx) {
            if item.info_hash.is_empty() {
                item.info_hash = meta.info_hash;
            }
            if item.size_bytes == 0 && meta.total_bytes > 0 {
                item.size_bytes = meta.total_bytes;
            }
            item.has_webseed |= meta.has_webseed;
            for tr in meta.trackers {
                if !item.extra_trackers.contains(&tr) && item.extra_trackers.len() < 8 {
                    item.extra_trackers.push(tr);
                }
            }
            if item.magnet.is_empty() && !item.info_hash.is_empty() {
                item.magnet =
                    build_enriched_magnet(&item.info_hash, &item.title, &item.extra_trackers);
            }
            enriched_count += 1;
        }
    }

    if enriched_count > 0 {
        debug!(
            enriched = enriched_count,
            attempted = total_tasks,
            "Enriched .torrent-only search results with real info_hash, file size, and trackers"
        );
    }
}

async fn query_single_source(
    client: &Client,
    source: &TorrentSearchSource,
    query: &str,
) -> (Vec<RawSearchItem>, SearchSourceStat) {
    let started = Instant::now();
    let url = render_source_url(source, query);
    let is_static_feed = !source.url_template.contains("{query}");

    let fetch_res: Result<Vec<RawSearchItem>> = async {
        let resp = tokio::time::timeout(SOURCE_TIMEOUT, client.get(&url).send())
            .await
            .map_err(|_| anyhow!("搜索源请求超时"))??;
        if !resp.status().is_success() {
            return Err(anyhow!("HTTP {}", resp.status()));
        }
        let body = tokio::time::timeout(SOURCE_TIMEOUT, resp.text())
            .await
            .map_err(|_| anyhow!("读取响应超时"))??;

        let parsed = match source.kind {
            SearchSourceKind::ArchiveOrg => parse_archive_org_json(&body, &source.name),
            SearchSourceKind::Torznab | SearchSourceKind::Rss => {
                parse_xml_feed(&body, &source.name, if is_static_feed { Some(query) } else { None })
            }
            SearchSourceKind::Json => parse_generic_json(&body, &source.name),
        };
        Ok(parsed)
    }
    .await;

    let elapsed_ms = started.elapsed().as_millis() as u64;
    match fetch_res {
        Ok(items) => {
            let stat = SearchSourceStat {
                source_id: source.id.clone(),
                source_name: source.name.clone(),
                count: items.len(),
                elapsed_ms,
                error: None,
            };
            (items, stat)
        }
        Err(e) => {
            debug!(source = %source.name, err = %e, "Torrent search source failed");
            let stat = SearchSourceStat {
                source_id: source.id.clone(),
                source_name: source.name.clone(),
                count: 0,
                elapsed_ms,
                error: Some(e.to_string()),
            };
            (Vec::new(), stat)
        }
    }
}

fn classify_health(
    seeders: u32,
    verified: bool,
    reported_seeders: Option<u32>,
    confirmed_webseed: bool,
    known_webseed_host: bool,
) -> &'static str {
    if seeders >= 20 {
        "hot"
    } else if seeders >= 1 {
        "alive"
    } else if confirmed_webseed {
        "alive"
    } else if verified || reported_seeders == Some(0) {
        if known_webseed_host && !verified {
            "alive"
        } else {
            "dead"
        }
    } else if known_webseed_host {
        "alive"
    } else {
        "unknown"
    }
}

fn health_rank(health: &str) -> u8 {
    match health {
        "hot" => 3,
        "alive" => 2,
        "unknown" => 1,
        _ => 0,
    }
}

/// Searches all enabled torrent sources concurrently, enriches `.torrent`-only items with exact
/// `info_hash` / file size / embedded trackers, deduplicates by `info_hash`, optionally runs live
/// BEP-15 UDP + BEP-48 HTTP/HTTPS tracker swarm verification, automatically filters out dead
/// torrents (`seeders == 0`), and enriches magnet URIs with verified responding trackers!
pub async fn search_torrents(
    client: &Client,
    sources: &[TorrentSearchSource],
    req: &TorrentSearchRequest,
    scrape_trackers: &[String],
) -> Result<TorrentSearchResponse> {
    let query = req.query.trim();
    if query.is_empty() {
        return Err(anyhow!("请输入要搜索的资源关键词"));
    }
    let started = Instant::now();

    let active_sources: Vec<TorrentSearchSource> = sources
        .iter()
        .filter(|s| {
            if !s.enabled || s.url_template.trim().is_empty() {
                return false;
            }
            if let Some(ref ids) = req.source_ids {
                if !ids.is_empty() {
                    return ids.iter().any(|id| id == &s.id);
                }
            }
            true
        })
        .cloned()
        .collect();

    if active_sources.is_empty() {
        return Err(anyhow!("没有已启用的搜索源，请在「搜索源管理」中至少启用一个搜索源"));
    }

    let mut handles = Vec::with_capacity(active_sources.len());
    for src in active_sources {
        let http = client.clone();
        let q = query.to_string();
        handles.push(tokio::spawn(async move {
            query_single_source(&http, &src, &q).await
        }));
    }

    let mut all_raw = Vec::new();
    let mut source_stats = Vec::new();
    for h in handles {
        if let Ok((items, stat)) = h.await {
            all_raw.extend(items);
            source_stats.push(stat);
        }
    }

    // First deduplication pass before `.torrent` metadata enrichment
    let mut merged_items = deduplicate_raw_items(all_raw);

    // Enrich `.torrent`-only items (e.g. FOSS Torrents) with real SHA-1 info_hash, file size,
    // embedded trackers, and BEP-19 WebSeed detection so they get accurate sizes & live swarm checks!
    enrich_missing_torrent_metadata(client, &mut merged_items, query).await;

    // Second deduplication pass in case newly parsed info_hashes match items from other sources
    let merged_items = deduplicate_raw_items(merged_items);
    let total_found = merged_items.len();

    // Build effective scrape tracker list: default/caller trackers + up to 6 discovered `.torrent` trackers
    let mut effective_trackers: Vec<String> = if !scrape_trackers.is_empty() {
        scrape_trackers.to_vec()
    } else {
        DEFAULT_SCRAPE_TRACKERS
            .iter()
            .map(|s| (*s).to_string())
            .collect()
    };
    let mut extra_discovered: Vec<String> = Vec::new();
    for item in &merged_items {
        for tr in &item.extra_trackers {
            if !effective_trackers.contains(tr) && !extra_discovered.contains(tr) {
                extra_discovered.push(tr.clone());
            }
        }
    }
    // Prefer UDP trackers first for fast single-datagram batch scraping
    extra_discovered.sort_by_key(|t| if t.starts_with("udp://") { 0u8 } else { 1u8 });
    for tr in extra_discovered.into_iter().take(6) {
        effective_trackers.push(tr);
    }

    // Live BEP-15 UDP + BEP-48 HTTP/HTTPS Tracker Scrape for all deduplicated info_hashes
    let hashes_to_scrape: Vec<String> = merged_items
        .iter()
        .filter(|i| !i.info_hash.is_empty())
        .map(|i| i.info_hash.clone())
        .collect();

    let swarm_map = if req.verify_live_trackers && !hashes_to_scrape.is_empty() {
        scrape_swarm_health(client, &hashes_to_scrape, &effective_trackers, 2400).await
    } else {
        HashMap::new()
    };

    let verified_swarm_count = swarm_map.values().filter(|h| h.verified).count();
    let mut results = Vec::with_capacity(merged_items.len());
    let mut filtered_dead_count = 0usize;

    for item in merged_items {
        let live = if !item.info_hash.is_empty() {
            swarm_map.get(&item.info_hash)
        } else {
            None
        };
        let swarm_verified = live.map(|h| h.verified).unwrap_or(false);
        let live_seeders = live.map(|h| h.seeders).unwrap_or(0);
        let live_leechers = live.map(|h| h.leechers).unwrap_or(0);
        let live_completed = live.map(|h| h.completed).unwrap_or(0);

        // When live tracker scrape succeeded, trust live seeders if > 0; if live returned 0 while
        // source reported stale > 0, trust live 0 when verified! (Unless source had no scrape hash.)
        let effective_seeders = if swarm_verified {
            live_seeders
        } else {
            item.reported_seeders.unwrap_or(0)
        };
        let effective_leechers = if swarm_verified {
            live_leechers.max(item.reported_leechers.unwrap_or(0))
        } else {
            item.reported_leechers.unwrap_or(0)
        };
        let effective_completed = live_completed.max(item.reported_completed.unwrap_or(0));

        let known_webseed_host = item
            .torrent_url
            .as_deref()
            .map(|u| {
                u.contains("archive.org/download/")
                    || u.contains("fosstorrents.com/direct-files/")
            })
            .unwrap_or(false);
        let confirmed_webseed = item.has_webseed;
        let has_webseed_torrent = confirmed_webseed || known_webseed_host;

        let health = classify_health(
            effective_seeders,
            swarm_verified,
            item.reported_seeders,
            confirmed_webseed,
            known_webseed_host,
        );

        let is_dead_filtered = if req.filter_dead {
            if health == "dead" {
                true
            } else if req.min_seeders > 1 && effective_seeders < req.min_seeders {
                true
            } else if swarm_verified && effective_seeders < req.min_seeders.max(1) && !confirmed_webseed {
                true
            } else {
                // If live trackers verified OTHER items cleanly, drop unverified 0-seeder non-webseed magnets
                req.verify_live_trackers
                    && verified_swarm_count > 0
                    && health == "unknown"
                    && !has_webseed_torrent
            }
        } else {
            false
        };

        if is_dead_filtered {
            filtered_dead_count += 1;
            continue;
        }

        let enriched_magnet = if !item.info_hash.is_empty() {
            let live_trs = live.map(|h| h.live_trackers.as_slice()).unwrap_or(&[]);
            let mut combined_trs: Vec<String> = Vec::with_capacity(live_trs.len() + item.extra_trackers.len());
            for tr in live_trs {
                if !combined_trs.contains(tr) {
                    combined_trs.push(tr.clone());
                }
            }
            for tr in &item.extra_trackers {
                if !combined_trs.contains(tr) {
                    combined_trs.push(tr.clone());
                }
            }
            if !combined_trs.is_empty() || item.magnet.is_empty() {
                build_enriched_magnet(&item.info_hash, &item.title, &combined_trs)
            } else {
                item.magnet
            }
        } else {
            item.magnet
        };

        results.push(TorrentSearchResult {
            title: item.title,
            info_hash: item.info_hash,
            magnet: enriched_magnet,
            torrent_url: item.torrent_url,
            size_bytes: item.size_bytes,
            seeders: effective_seeders,
            leechers: effective_leechers,
            completed: effective_completed,
            swarm_verified,
            health: health.to_string(),
            source_name: item.source_name,
            category: item.category,
            published_at: item.published_at,
        });
    }

    // Sort results cleanly (using title relevance as a tiebreaker so exact matches float upward)
    match req.sort_by.trim().to_ascii_lowercase().as_str() {
        "size" => results.sort_by(|a, b| {
            b.size_bytes
                .cmp(&a.size_bytes)
                .then_with(|| b.seeders.cmp(&a.seeders))
        }),
        "date" => results.sort_by(|a, b| {
            b.published_at
                .cmp(&a.published_at)
                .then_with(|| b.seeders.cmp(&a.seeders))
        }),
        _ => results.sort_by(|a, b| {
            health_rank(&b.health)
                .cmp(&health_rank(&a.health))
                .then_with(|| b.seeders.cmp(&a.seeders))
                .then_with(|| title_relevance(query, &b.title).cmp(&title_relevance(query, &a.title)))
                .then_with(|| b.leechers.cmp(&a.leechers))
                .then_with(|| b.size_bytes.cmp(&a.size_bytes))
        }),
    }

    let elapsed_ms = started.elapsed().as_millis() as u64;
    info!(
        query = %query,
        total_found,
        kept = results.len(),
        filtered_dead = filtered_dead_count,
        verified_swarm = verified_swarm_count,
        elapsed_ms,
        "Torrent search completed"
    );

    Ok(TorrentSearchResponse {
        query: query.to_string(),
        results,
        total_found,
        filtered_dead_count,
        verified_swarm_count,
        elapsed_ms,
        source_stats,
    })
}

fn extract_magnet_dn(raw: &str) -> Option<String> {
    let parsed = Url::parse(raw.trim()).ok()?;
    for (k, v) in parsed.query_pairs() {
        if k == "dn" && !v.trim().is_empty() {
            return Some(percent_decode_str(&v).decode_utf8_lossy().trim().to_string());
        }
    }
    None
}

/// Batch live swarm health check for user-pasted magnet links or 40-char info hashes.
pub async fn check_magnets_health(
    client: &Client,
    sources_text: &str,
    scrape_trackers: &[String],
) -> Result<Vec<MagnetHealthItem>> {
    let mut entries: Vec<(String, String)> = Vec::new();
    let mut seen = HashSet::new();

    for line in sources_text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(ih) = extract_magnet_info_hash(trimmed) {
            if seen.insert(ih.clone()) {
                let dn = extract_magnet_dn(trimmed)
                    .unwrap_or_else(|| format!("磁力资源 {}", &ih[..12.min(ih.len())]));
                entries.push((ih, dn));
            }
        }
    }

    if entries.is_empty() {
        return Err(anyhow!("未识别到有效的磁力链接或 40 位 InfoHash"));
    }

    let hashes: Vec<String> = entries.iter().map(|(h, _)| h.clone()).collect();
    let swarm = scrape_swarm_health(client, &hashes, scrape_trackers, 2600).await;

    let mut out = Vec::with_capacity(entries.len());
    for (ih, title) in entries {
        let info = swarm.get(&ih);
        let verified = info.map(|s| s.verified).unwrap_or(false);
        let seeders = info.map(|s| s.seeders).unwrap_or(0);
        let leechers = info.map(|s| s.leechers).unwrap_or(0);
        let completed = info.map(|s| s.completed).unwrap_or(0);
        let live_trs = info.map(|s| s.live_trackers.as_slice()).unwrap_or(&[]);
        let health = if seeders >= 20 {
            "hot"
        } else if seeders >= 1 {
            "alive"
        } else if verified {
            "dead"
        } else {
            "unknown"
        };
        out.push(MagnetHealthItem {
            title: title.clone(),
            magnet: build_enriched_magnet(&ih, &title, live_trs),
            info_hash: ih,
            seeders,
            leechers,
            completed,
            verified,
            health: health.to_string(),
        });
    }

    out.sort_by(|a, b| {
        health_rank(&b.health)
            .cmp(&health_rank(&a.health))
            .then_with(|| b.seeders.cmp(&a.seeders))
    });
    Ok(out)
}
