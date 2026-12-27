use crate::model::{WebDavEntry, WebDavListResponse, WebDavProfile};
use anyhow::{anyhow, Context, Result};
use base64::Engine as _;
use percent_encoding::{percent_decode_str, utf8_percent_encode, AsciiSet, NON_ALPHANUMERIC};
use reqwest::{Client, Method};
use std::collections::HashMap;
use std::time::{Duration, Instant};
use url::Url;

const PATH_SEG_ENCODE_SET: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~');

const PROPFIND_BODY: &str = r#"<?xml version="1.0" encoding="utf-8" ?>
<D:propfind xmlns:D="DAV:">
  <D:prop>
    <D:displayname/>
    <D:resourcetype/>
    <D:getcontentlength/>
    <D:getlastmodified/>
    <D:getcontenttype/>
  </D:prop>
</D:propfind>"#;

/// Builds HTTP Basic Authorization header for a WebDAV profile (if username/password is configured).
pub fn webdav_auth_headers(profile: &WebDavProfile) -> HashMap<String, String> {
    let mut headers = HashMap::new();
    if !profile.username.is_empty() || !profile.password.is_empty() {
        let token = base64::engine::general_purpose::STANDARD
            .encode(format!("{}:{}", profile.username, profile.password));
        headers.insert("Authorization".to_string(), format!("Basic {token}"));
    }
    headers
}

fn normalize_rel_path(raw: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for seg in raw.split('/') {
        let s = seg.trim();
        if s.is_empty() || s == "." {
            continue;
        }
        if s == ".." {
            parts.pop();
        } else {
            parts.push(s);
        }
    }
    if parts.is_empty() {
        "/".to_string()
    } else {
        format!("/{}", parts.join("/"))
    }
}

/// Resolves a profile's `base_url` + optional `root_path` + relative `rel_path` into a full HTTP(S) URL.
pub fn build_webdav_url(profile: &WebDavProfile, rel_path: &str, trailing_slash: bool) -> Result<String> {
    let base = profile.base_url.trim().trim_end_matches('/');
    if !(base.starts_with("http://") || base.starts_with("https://")) {
        return Err(anyhow!("WebDAV 地址必须以 http:// 或 https:// 开头"));
    }
    let parsed_base = Url::parse(base).context("无效的 WebDAV 服务器地址")?;
    let base_prefix = parsed_base.path().trim_end_matches('/');

    let root_norm = normalize_rel_path(&profile.root_path);
    let rel_norm = normalize_rel_path(rel_path);

    let mut combined_segments: Vec<String> = Vec::new();
    for seg in base_prefix.split('/').filter(|s| !s.is_empty()) {
        combined_segments.push(seg.to_string());
    }
    for seg in root_norm.split('/').filter(|s| !s.is_empty()) {
        combined_segments.push(utf8_percent_encode(seg, PATH_SEG_ENCODE_SET).to_string());
    }
    for seg in rel_norm.split('/').filter(|s| !s.is_empty()) {
        combined_segments.push(utf8_percent_encode(seg, PATH_SEG_ENCODE_SET).to_string());
    }

    let mut out = format!(
        "{}://{}",
        parsed_base.scheme(),
        parsed_base.host_str().unwrap_or_default()
    );
    if let Some(port) = parsed_base.port() {
        out.push_str(&format!(":{port}"));
    }
    if combined_segments.is_empty() {
        out.push('/');
    } else {
        out.push('/');
        out.push_str(&combined_segments.join("/"));
        if trailing_slash {
            out.push('/');
        }
    }
    Ok(out)
}

fn xml_unescape(s: &str) -> String {
    s.trim()
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
}

/// Namespace-agnostic XML tag extractor (matches `<tag>`, `<D:tag>`, `<lp1:tag>`, etc.).
fn find_xml_blocks<'a>(xml: &'a str, local_name: &str) -> Vec<&'a str> {
    let mut blocks = Vec::new();
    let low = xml.to_ascii_lowercase();
    let target = local_name.to_ascii_lowercase();
    let bytes = low.as_bytes();
    let mut cur = 0usize;

    while let Some(rel_lt) = low[cur..].find('<') {
        let open_start = cur + rel_lt;
        let after_lt = open_start + 1;
        if after_lt >= bytes.len() {
            break;
        }
        // Skip closing tags, comments, declarations
        if matches!(bytes[after_lt], b'/' | b'!' | b'?') {
            cur = after_lt + 1;
            continue;
        }
        let Some(gt_rel) = low[after_lt..].find('>') else {
            break;
        };
        let open_end = after_lt + gt_rel;
        let open_inner = &low[after_lt..open_end];
        let self_closing = open_inner.ends_with('/');
        let tag_name = open_inner
            .split(|c: char| c.is_whitespace() || c == '/')
            .next()
            .unwrap_or("");
        let local = tag_name.rsplit(':').next().unwrap_or(tag_name);

        if local != target {
            cur = open_end + 1;
            continue;
        }

        if self_closing {
            blocks.push("");
            cur = open_end + 1;
            continue;
        }

        let content_start = open_end + 1;
        // Find matching closing tag `</...local_name>`
        let mut search = content_start;
        let mut found_close = None;
        while let Some(c_rel) = low[search..].find("</") {
            let close_start = search + c_rel;
            let Some(c_gt_rel) = low[close_start + 2..].find('>') else {
                break;
            };
            let close_tag = low[close_start + 2..close_start + 2 + c_gt_rel].trim();
            let close_local = close_tag.rsplit(':').next().unwrap_or(close_tag);
            if close_local == target {
                found_close = Some((close_start, close_start + 2 + c_gt_rel + 1));
                break;
            }
            search = close_start + 2;
        }

        if let Some((close_start, next_cur)) = found_close {
            blocks.push(&xml[content_start..close_start]);
            cur = next_cur;
        } else {
            cur = content_start;
        }
    }

    blocks
}

fn extract_xml_local(block: &str, local_name: &str) -> Option<String> {
    find_xml_blocks(block, local_name)
        .into_iter()
        .next()
        .map(xml_unescape)
}

fn is_collection_block(block: &str) -> bool {
    if let Some(rt) = find_xml_blocks(block, "resourcetype").into_iter().next() {
        let low = rt.to_ascii_lowercase();
        if low.contains(":collection") || low.contains("<collection") {
            return true;
        }
    }
    false
}

/// Lists entries in a remote WebDAV directory via RFC 4918 `PROPFIND` (Depth: 1).
pub async fn list_webdav_directory(
    client: &Client,
    profile: &WebDavProfile,
    rel_path: &str,
) -> Result<WebDavListResponse> {
    let started = Instant::now();
    let current_path = normalize_rel_path(rel_path);
    let target_url = build_webdav_url(profile, &current_path, true)?;
    let parsed_target = Url::parse(&target_url)?;
    let target_decoded_path = percent_decode_str(parsed_target.path())
        .decode_utf8_lossy()
        .trim_end_matches('/')
        .to_string();

    // Compute the decoded base+root prefix so each returned entry's `path` is cleanly relative to profile root
    let root_url = build_webdav_url(profile, "/", true)?;
    let root_decoded_prefix = Url::parse(&root_url)
        .ok()
        .map(|u| {
            percent_decode_str(u.path())
                .decode_utf8_lossy()
                .trim_end_matches('/')
                .to_string()
        })
        .unwrap_or_default();

    let method = Method::from_bytes(b"PROPFIND")?;
    let mut req = client
        .request(method, &target_url)
        .header("Depth", "1")
        .header("Content-Type", "application/xml; charset=utf-8")
        .body(PROPFIND_BODY);

    for (k, v) in webdav_auth_headers(profile) {
        req = req.header(k, v);
    }

    let resp = tokio::time::timeout(Duration::from_secs(15), req.send())
        .await
        .map_err(|_| anyhow!("连接 WebDAV 服务器超时，请检查地址与网络"))?
        .context("请求 WebDAV 服务器失败")?;

    let status = resp.status();
    if status.as_u16() == 401 || status.as_u16() == 403 {
        return Err(anyhow!("WebDAV 认证失败（HTTP {status}），请检查用户名或密码/令牌"));
    }
    if !status.is_success() && status.as_u16() != 207 {
        return Err(anyhow!("WebDAV 服务器返回异常状态: HTTP {status}"));
    }

    let xml = tokio::time::timeout(Duration::from_secs(15), resp.text())
        .await
        .map_err(|_| anyhow!("读取 WebDAV 目录响应超时"))??;

    let response_blocks = find_xml_blocks(&xml, "response");
    let mut entries = Vec::new();

    for block in response_blocks {
        let Some(raw_href) = extract_xml_local(block, "href") else {
            continue;
        };
        let href_trim = raw_href.trim();
        if href_trim.is_empty() {
            continue;
        }

        // Resolve absolute or relative href against target_url
        let entry_url = if href_trim.starts_with("http://") || href_trim.starts_with("https://") {
            Url::parse(href_trim).ok()
        } else {
            parsed_target.join(href_trim).ok()
        };
        let Some(entry_url) = entry_url else {
            continue;
        };

        let decoded_full_path = percent_decode_str(entry_url.path())
            .decode_utf8_lossy()
            .to_string();
        let trimmed_full = decoded_full_path.trim_end_matches('/');

        // Skip the directory itself returned as the first item in Depth: 1 PROPFIND
        if trimmed_full == target_decoded_path {
            continue;
        }

        let is_dir = is_collection_block(block) || decoded_full_path.ends_with('/');

        // Compute relative path under profile root
        let rel_under_root = if !root_decoded_prefix.is_empty()
            && trimmed_full.starts_with(&root_decoded_prefix)
        {
            let tail = &trimmed_full[root_decoded_prefix.len()..];
            normalize_rel_path(tail)
        } else {
            normalize_rel_path(trimmed_full)
        };

        let fallback_name = rel_under_root
            .rsplit('/')
            .next()
            .filter(|s| !s.is_empty())
            .unwrap_or("unnamed")
            .to_string();
        let display_name = extract_xml_local(block, "displayname")
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(fallback_name);

        let size_bytes = extract_xml_local(block, "getcontentlength")
            .and_then(|s| s.trim().parse::<u64>().ok())
            .unwrap_or(0);
        let modified_at = extract_xml_local(block, "getlastmodified").filter(|s| !s.is_empty());
        let content_type = extract_xml_local(block, "getcontenttype").filter(|s| !s.is_empty());

        entries.push(WebDavEntry {
            name: display_name,
            path: rel_under_root,
            download_url: entry_url.to_string(),
            is_dir,
            size_bytes: if is_dir { 0 } else { size_bytes },
            modified_at,
            content_type,
        });
    }

    // Folders first, then files sorted alphabetically (case-insensitive)
    entries.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
    });

    Ok(WebDavListResponse {
        profile_id: profile.id.clone(),
        profile_name: profile.name.clone(),
        current_path,
        entries,
        elapsed_ms: started.elapsed().as_millis() as u64,
    })
}
