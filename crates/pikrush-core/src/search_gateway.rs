use crate::model::{
    PanCloudGroup, PanSearchItem, PanSearchRequest, PanSearchResponse, PanTestConnectionRequest,
    PanTestConnectionResponse, DEFAULT_SEARCH_GATEWAY_URL,
};
use anyhow::{anyhow, Result};
use reqwest::{Client, StatusCode};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};
use url::Url;

/// Compile-time injected client App Key (set via `PIKRUSH_SEARCH_APP_KEY` env var during build).
/// Never printed in UI, error messages, or logs.
const BUILD_SEARCH_APP_KEY: Option<&str> = option_env!("PIKRUSH_SEARCH_APP_KEY");

/// Canonical ordering used only as a tie-breaker when two cloud categories have identical item counts.
const KNOWN_CLOUD_ORDER: &[&str] = &[
    "quark", "baidu", "aliyun", "115", "xunlei", "magnet", "guangya", "uc", "123", "tianyi",
    "mobile", "pikpak", "others",
];

/// Known cloud-drive share page hosts that MUST NEVER be sent directly to aria2 / HTTP direct downloader.
const CLOUD_SHARE_HOSTS: &[&str] = &[
    "pan.baidu.com",
    "yun.baidu.com",
    "pan.quark.cn",
    "drive.quark.cn",
    "alipan.com",
    "www.alipan.com",
    "aliyundrive.com",
    "www.aliyundrive.com",
    "115.com",
    "115cdn.com",
    "anxia.com",
    "pan.xunlei.com",
    "cloud.189.cn",
    "caiyun.139.com",
    "yun.139.com",
    "123pan.com",
    "www.123pan.com",
    "123pan.cn",
    "www.123pan.cn",
    "123684.com",
    "www.123684.com",
    "123865.com",
    "www.123865.com",
    "123912.com",
    "www.123912.com",
    "pan.uc.cn",
    "drive.uc.cn",
    "mypikpak.com",
    "pikpak.me",
    "guangya.com",
    "lanzou.com",
    "lanzoui.com",
    "lanzoux.com",
    "lanzouw.com",
    "lanzouy.com",
    "lanzouo.com",
    "lanzouj.com",
    "lanzouk.com",
    "lanzouh.com",
    "lanzouv.com",
    "lanzoup.com",
    "ctfile.com",
    "pipipan.com",
    "feijix.com",
    "share.weiyun.com",
    "weiyun.com",
    "cowtransfer.com",
    "wenshushu.cn",
    "mega.nz",
    "drive.google.com",
    "1drv.ms",
    "onedrive.live.com",
    "mediafire.com",
    "t.me",
];

/// Binary / media / archive / installer file extensions that identify a genuine direct HTTP download link.
const DIRECT_FILE_EXTENSIONS: &[&str] = &[
    ".zip", ".7z", ".rar", ".tar", ".gz", ".tgz", ".bz2", ".xz", ".zst", ".iso", ".img", ".dmg",
    ".exe", ".msi", ".msix", ".appx", ".deb", ".rpm", ".apk", ".ipa", ".pkg", ".appimage", ".mp4",
    ".mkv", ".webm", ".mov", ".avi", ".flv", ".ts", ".m4v", ".m4a", ".mp3", ".flac", ".wav",
    ".aac", ".ogg", ".opus", ".pdf", ".epub", ".bin", ".torrent", ".m3u8", ".gguf", ".safetensors",
    ".onnx", ".whl", ".jar",
];

/// Builds a lightweight HTTP client dedicated to the search gateway (auto gzip/zstd/brotli/deflate).
pub fn build_search_client(user_agent: &str) -> Result<Client> {
    Client::builder()
        .user_agent(user_agent)
        .connect_timeout(Duration::from_secs(10))
        .pool_max_idle_per_host(4)
        .pool_idle_timeout(Duration::from_secs(30))
        .build()
        .map_err(|e| anyhow!("初始化搜索网络客户端失败: {e}"))
}

/// Resolves the effective gateway URL (custom override if non-empty, otherwise default gateway).
pub fn resolve_gateway_url(custom_url: &str) -> Result<String> {
    let raw = custom_url.trim();
    let effective = if raw.is_empty() {
        DEFAULT_SEARCH_GATEWAY_URL
    } else {
        raw
    };
    let parsed = Url::parse(effective).map_err(|_| anyhow!("搜索网关地址格式无效，请检查设置"))?;
    match parsed.scheme() {
        "http" | "https" => {}
        _ => return Err(anyhow!("搜索网关地址必须以 http:// 或 https:// 开头")),
    }
    if parsed.host_str().is_none() {
        return Err(anyhow!("搜索网关地址缺少有效域名或 IP"));
    }
    Ok(effective.to_string())
}

/// Resolves the effective `X-App-Key` without ever exposing it to the frontend or logs:
/// 1. User's optional override in Advanced Settings
/// 2. Compile-time injected `PIKRUSH_SEARCH_APP_KEY`
/// 3. Runtime `PIKRUSH_SEARCH_APP_KEY` env var (for local dev/testing)
pub fn resolve_app_key(custom_key: &str) -> Option<String> {
    let custom = custom_key.trim();
    if !custom.is_empty() {
        return Some(custom.to_string());
    }
    if let Some(build_key) = BUILD_SEARCH_APP_KEY.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(build_key.to_string());
    }
    if let Ok(runtime_key) = std::env::var("PIKRUSH_SEARCH_APP_KEY") {
        let trimmed = runtime_key.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    None
}

fn decode_thunder_target(raw_url: &str) -> Option<String> {
    use base64::Engine as _;
    let encoded = raw_url.get("thunder://".len()..)?.trim();
    if encoded.is_empty() {
        return None;
    }
    let bytes = base64::engine::general_purpose::STANDARD.decode(encoded).ok()?;
    let text = String::from_utf8(bytes).ok()?;
    let stripped = text
        .strip_prefix("AA")
        .and_then(|s| s.strip_suffix("ZZ"))
        .unwrap_or(&text)
        .trim();
    if stripped.is_empty() {
        None
    } else {
        Some(stripped.to_string())
    }
}

/// Returns `true` ONLY when `raw_url` is `magnet:`, a valid `thunder://` wrapping a direct/magnet link,
/// or an explicit non-cloud-share direct downloadable file URL. Standard cloud-drive share pages ALWAYS return `false`.
pub fn is_direct_downloadable_url(raw_url: &str) -> bool {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("magnet:") {
        return true;
    }
    if lower.starts_with("thunder://") {
        // Decode Base64 `AA<real_url>ZZ` first; only allow if inner URL is itself a magnet or real direct file link.
        return decode_thunder_target(trimmed)
            .filter(|inner| !inner.to_ascii_lowercase().starts_with("thunder://"))
            .map(|inner| is_direct_downloadable_url(&inner))
            .unwrap_or(false);
    }
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        return false;
    }
    let Ok(parsed) = Url::parse(trimmed) else {
        return false;
    };
    let Some(host) = parsed.host_str().map(|h| h.to_ascii_lowercase()) else {
        return false;
    };
    if CLOUD_SHARE_HOSTS
        .iter()
        .any(|blocked| host == *blocked || host.ends_with(&format!(".{blocked}")))
    {
        return false;
    }
    if host.contains(".lanzou") || host.starts_with("lanzou") {
        return false;
    }

    let path_lower = parsed.path().to_ascii_lowercase();
    if DIRECT_FILE_EXTENSIONS
        .iter()
        .any(|ext| path_lower.ends_with(ext))
    {
        return true;
    }

    if let Some(query) = parsed.query() {
        let q_lower = query.to_ascii_lowercase();
        if q_lower.contains("response-content-disposition=attachment")
            || q_lower.contains("content-disposition=attachment")
            || q_lower.contains("download=1")
        {
            return true;
        }
    }

    false
}

fn extract_server_message(body: &str) -> Option<String> {
    let val = serde_json::from_str::<Value>(body).ok()?;
    for key in ["message", "msg", "error", "detail"] {
        if let Some(s) = val.get(key).and_then(|v| v.as_str()) {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

fn map_http_status_error(status: StatusCode, body: &str) -> anyhow::Error {
    match status.as_u16() {
        403 => anyhow!("当前客户端版本需要更新，请获取最新版"),
        429 => {
            let msg = extract_server_message(body)
                .unwrap_or_else(|| "请求过于频繁，请稍后重试".to_string());
            anyhow!("{msg}")
        }
        503 => {
            let msg = extract_server_message(body)
                .unwrap_or_else(|| "搜索服务繁忙，请稍后重试".to_string());
            anyhow!("{msg}")
        }
        502 | 504 => anyhow!("搜索服务暂不可用或超时，请稍后重试"),
        code => {
            if let Some(msg) = extract_server_message(body) {
                anyhow!("搜索失败：{msg}")
            } else {
                anyhow!("搜索服务异常（HTTP {code}），请稍后重试")
            }
        }
    }
}

fn map_network_error(_err: reqwest::Error) -> anyhow::Error {
    anyhow!("搜索服务暂不可用或超时，请稍后重试")
}

/// Sends `POST {gateway_url}` with JSON body `{"kw": "..."}` and optional `X-App-Key` header.
pub async fn search_gateway(
    client: &Client,
    custom_url: &str,
    custom_app_key: &str,
    timeout_secs: u64,
    req: &PanSearchRequest,
) -> Result<PanSearchResponse> {
    let started = Instant::now();
    let kw = req.kw.trim();
    if kw.is_empty() {
        return Err(anyhow!("请输入搜索关键词"));
    }

    let endpoint = resolve_gateway_url(custom_url)?;
    let timeout = Duration::from_secs(timeout_secs.clamp(5, 120));
    let body_json = serde_json::to_string(&json!({ "kw": kw }))?;

    let mut builder = client
        .post(&endpoint)
        .timeout(timeout)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .header(reqwest::header::ACCEPT, "application/json")
        .body(body_json);

    if let Some(app_key) = resolve_app_key(custom_app_key) {
        builder = builder.header("X-App-Key", app_key);
    }

    let resp = builder.send().await.map_err(map_network_error)?;
    let status = resp.status();
    let body = resp.text().await.map_err(map_network_error)?;

    if !status.is_success() {
        return Err(map_http_status_error(status, &body));
    }

    parse_gateway_response(kw, &body, started.elapsed().as_millis() as u64)
}

/// Tests connectivity against the configured (or default) search gateway without exposing any App Key.
pub async fn test_search_gateway(
    client: &Client,
    req: &PanTestConnectionRequest,
) -> Result<PanTestConnectionResponse> {
    let started = Instant::now();
    let res = search_gateway(
        client,
        &req.api_url,
        &req.app_key,
        req.timeout_secs,
        &PanSearchRequest {
            kw: "测试".to_string(),
        },
    )
    .await?;

    Ok(PanTestConnectionResponse {
        ok: true,
        message: format!("搜索网关连接成功（返回 {} 条示例结果）", res.items.len()),
        elapsed_ms: started.elapsed().as_millis() as u64,
    })
}

fn value_str(obj: &Value, keys: &[&str]) -> String {
    for k in keys {
        if let Some(v) = obj.get(*k) {
            if let Some(s) = v.as_str() {
                let t = s.trim();
                if !t.is_empty() {
                    return t.to_string();
                }
            } else if let Some(n) = v.as_i64() {
                return n.to_string();
            }
        }
    }
    String::new()
}

fn value_images(obj: &Value) -> Vec<String> {
    obj.get("images")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::trim))
                .filter(|s| s.starts_with("http://") || s.starts_with("https://"))
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn normalize_type_key(raw: &str) -> String {
    let trimmed = raw.trim().to_ascii_lowercase();
    if trimmed.is_empty() {
        "others".to_string()
    } else {
        trimmed
    }
}

fn known_cloud_rank(cloud_type: &str) -> usize {
    KNOWN_CLOUD_ORDER
        .iter()
        .position(|&k| k == cloud_type)
        .unwrap_or(KNOWN_CLOUD_ORDER.len())
}

/// Parses the verified gateway response format:
/// `{ "code": 0, "message": "success", "data": { "total": 857, "merged_by_type": { "<type>": [ ... ] } } }`
/// Dynamic/unknown category keys in `merged_by_type` are preserved verbatim instead of discarded.
pub fn parse_gateway_response(kw: &str, body: &str, elapsed_ms: u64) -> Result<PanSearchResponse> {
    let root: Value = serde_json::from_str(body)
        .map_err(|_| anyhow!("搜索网关返回了非 JSON 响应，请检查网关地址配置"))?;

    let code = root
        .get("code")
        .and_then(|v| v.as_i64())
        .ok_or_else(|| anyhow!("搜索响应格式异常（缺少 code 字段）"))?;

    if code != 0 {
        if code == 403 {
            return Err(anyhow!("当前客户端版本需要更新，请获取最新版"));
        }
        let msg = value_str(&root, &["message", "msg", "error"]);
        if code == 429 || code == 503 {
            return Err(anyhow!(
                "{}",
                if msg.is_empty() {
                    if code == 429 {
                        "请求过于频繁，请稍后重试"
                    } else {
                        "搜索服务繁忙，请稍后重试"
                    }
                } else {
                    msg.as_str()
                }
            ));
        }
        return Err(anyhow!(
            "{}",
            if msg.is_empty() {
                format!("搜索失败（错误码 {code}）")
            } else {
                msg
            }
        ));
    }

    let data = root.get("data").filter(|v| v.is_object()).unwrap_or(&root);

    let mut items: Vec<PanSearchItem> = Vec::new();
    let mut seen: HashSet<(String, String)> = HashSet::new();

    if let Some(merged) = data.get("merged_by_type").and_then(|v| v.as_object()) {
        for (raw_type, list_val) in merged {
            let cloud_type = normalize_type_key(raw_type);
            let Some(arr) = list_val.as_array() else {
                continue;
            };
            for entry in arr {
                if !entry.is_object() {
                    continue;
                }
                let url = value_str(entry, &["url", "link"]);
                if url.is_empty() {
                    continue;
                }
                if !seen.insert((cloud_type.clone(), url.clone())) {
                    continue;
                }
                let password = value_str(entry, &["password", "pwd", "code"]);
                let note = value_str(entry, &["note", "title", "name"]);
                let datetime = value_str(entry, &["datetime", "time", "date"]);
                let source = value_str(entry, &["source", "channel"]);
                let images = value_images(entry);
                let is_direct_download = is_direct_downloadable_url(&url);

                items.push(PanSearchItem {
                    cloud_type: cloud_type.clone(),
                    url,
                    password,
                    note,
                    datetime,
                    source,
                    images,
                    is_direct_download,
                });
            }
        }
    }

    // Default sort: newest datetime first (items without datetime fall to the end)
    items.sort_by(|a, b| {
        b.datetime
            .cmp(&a.datetime)
            .then_with(|| known_cloud_rank(&a.cloud_type).cmp(&known_cloud_rank(&b.cloud_type)))
            .then_with(|| a.cloud_type.cmp(&b.cloud_type))
    });

    // Category tabs sorted by item count descending, then known order, then key name
    let mut counts: HashMap<String, usize> = HashMap::new();
    for item in &items {
        *counts.entry(item.cloud_type.clone()).or_insert(0) += 1;
    }
    let mut groups: Vec<PanCloudGroup> = counts
        .into_iter()
        .map(|(cloud_type, count)| PanCloudGroup { cloud_type, count })
        .collect();
    groups.sort_by(|a, b| {
        b.count
            .cmp(&a.count)
            .then_with(|| known_cloud_rank(&a.cloud_type).cmp(&known_cloud_rank(&b.cloud_type)))
            .then_with(|| a.cloud_type.cmp(&b.cloud_type))
    });

    let reported_total = data
        .get("total")
        .and_then(|v| v.as_u64())
        .map(|v| v as usize)
        .unwrap_or(items.len());
    let total = reported_total.max(items.len());

    Ok(PanSearchResponse {
        kw: kw.to_string(),
        total,
        items,
        groups,
        elapsed_ms,
    })
}
