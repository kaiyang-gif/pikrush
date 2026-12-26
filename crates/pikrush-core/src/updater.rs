use crate::http_engine::{
    build_segments, probe_http_target, resolve_accelerated_url, run_http_download,
    sanitize_filename, HttpRunOutcome, LiveSegmentProgress,
};
use crate::model::{EngineSettings, UpdateCheckResult, UpdateProgressEvent};
use crate::ratelimit::RateLimiter;
use anyhow::{anyhow, Context, Result};
use reqwest::Client;
use serde::Deserialize;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::watch;
use tracing::{info, warn};

#[derive(Debug, Deserialize)]
struct GitHubRelease {
    tag_name: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    body: Option<String>,
    html_url: String,
    #[serde(default)]
    published_at: Option<String>,
    #[serde(default)]
    assets: Vec<GitHubAsset>,
}

#[derive(Debug, Deserialize)]
struct GitHubAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
}

/// Compare two semver strings like "0.6.0" and "v0.6.1".
pub fn is_newer_version(current: &str, latest: &str) -> bool {
    let parse = |s: &str| -> (u64, u64, u64) {
        let clean = s
            .trim()
            .trim_start_matches(['v', 'V'])
            .split(['-', '+'])
            .next()
            .unwrap_or("0");
        let mut parts = clean.split('.').map(|p| p.parse::<u64>().unwrap_or(0));
        (
            parts.next().unwrap_or(0),
            parts.next().unwrap_or(0),
            parts.next().unwrap_or(0),
        )
    };
    parse(latest) > parse(current)
}

fn select_platform_asset(assets: &[GitHubAsset]) -> Option<&GitHubAsset> {
    if cfg!(target_os = "windows") {
        assets
            .iter()
            .find(|a| a.name.to_ascii_lowercase().ends_with("-setup.exe"))
            .or_else(|| {
                assets
                    .iter()
                    .find(|a| a.name.to_ascii_lowercase().ends_with(".exe"))
            })
            .or_else(|| {
                assets
                    .iter()
                    .find(|a| a.name.to_ascii_lowercase().ends_with(".msi"))
            })
    } else if cfg!(target_os = "macos") {
        assets
            .iter()
            .find(|a| a.name.to_ascii_lowercase().ends_with(".dmg"))
    } else {
        assets
            .iter()
            .find(|a| a.name.to_ascii_lowercase().ends_with(".appimage"))
            .or_else(|| {
                assets
                    .iter()
                    .find(|a| a.name.to_ascii_lowercase().ends_with(".deb"))
            })
    }
}

/// Query GitHub Releases latest endpoint (with automatic Cloudflare Worker fallback when configured).
pub async fn check_for_updates(
    client: &Client,
    settings: &EngineSettings,
    current_version: &str,
) -> Result<UpdateCheckResult> {
    let repo = settings.update_repo.trim().trim_matches('/');
    if repo.is_empty() || !repo.contains('/') {
        return Err(anyhow!("更新仓库格式无效，应为 owner/repo（例如 kaiyang-gif/pikrush）"));
    }

    let api_url = format!("https://api.github.com/repos/{repo}/releases/latest");
    let mut headers = HashMap::new();
    headers.insert(
        "Accept".to_string(),
        "application/vnd.github+json".to_string(),
    );

    // Try direct first, then Cloudflare Worker fallback (or Worker first if configured)
    let release = fetch_release_json(client, &api_url, settings).await?;
    let latest_clean = release
        .tag_name
        .trim()
        .trim_start_matches(['v', 'V'])
        .to_string();
    let has_update = is_newer_version(current_version, &latest_clean);
    let chosen = select_platform_asset(&release.assets);

    Ok(UpdateCheckResult {
        current_version: current_version.to_string(),
        latest_version: latest_clean.clone(),
        has_update,
        release_name: release
            .name
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("PikRush v{latest_clean}")),
        release_notes: release.body.unwrap_or_default(),
        release_url: release.html_url,
        asset_name: chosen.map(|a| a.name.clone()),
        download_url: chosen.map(|a| a.browser_download_url.clone()),
        asset_size: chosen.map(|a| a.size).unwrap_or(0),
        published_at: release.published_at,
    })
}

async fn fetch_release_json(
    client: &Client,
    api_url: &str,
    settings: &EngineSettings,
) -> Result<GitHubRelease> {
    let mut candidate_urls: Vec<(String, HashMap<String, String>)> = Vec::new();

    // If user configured a Cloudflare Worker, try accelerated path first for fast China connectivity
    if !settings.cf_worker_url.trim().is_empty() && settings.cf_worker_mode != "off" {
        let mut cf_settings = settings.clone();
        cf_settings.cf_worker_mode = "all".to_string();
        let mut h = HashMap::new();
        let (eff, accel) = resolve_accelerated_url(api_url, &mut h, &cf_settings);
        if accel {
            candidate_urls.push((eff, h));
        }
    }
    candidate_urls.push((api_url.to_string(), HashMap::new()));

    let mut last_err = anyhow!("无法连接到 GitHub 检查更新");
    for (url, extra_hdrs) in candidate_urls {
        let mut req = client
            .get(&url)
            .header("Accept", "application/vnd.github+json")
            .timeout(Duration::from_secs(12));
        for (k, v) in extra_hdrs {
            req = req.header(&k, &v);
        }
        match req.send().await {
            Ok(resp) if resp.status().is_success() => {
                let bytes = resp.bytes().await.context("读取更新元数据失败")?;
                let rel: GitHubRelease =
                    serde_json::from_slice(&bytes).context("解析 GitHub Release JSON 失败")?;
                return Ok(rel);
            }
            Ok(resp) if resp.status().as_u16() == 404 => {
                return Err(anyhow!(
                    "仓库尚未发布正式 Release（等待 Actions 自动发布第一个 Release 后即可一键在线升级）"
                ));
            }
            Ok(resp) => {
                last_err = anyhow!("检查更新返回异常状态码 HTTP {}", resp.status());
            }
            Err(e) => {
                warn!(url = %url, "update check attempt failed: {e}");
                last_err = anyhow!("连接更新服务器失败: {e}");
            }
        }
    }

    Err(last_err)
}

/// Download the new platform installer using PikRush's own 8-thread accelerated HTTP engine
/// with live progress notifications.
pub async fn download_update_installer<F>(
    client: Client,
    download_url: &str,
    asset_name: &str,
    settings: &EngineSettings,
    on_progress: F,
) -> Result<PathBuf>
where
    F: Fn(UpdateProgressEvent) + Send + Sync + 'static,
{
    let update_dir = std::env::temp_dir().join("pikrush-updates");
    tokio::fs::create_dir_all(&update_dir).await?;
    let safe_name = sanitize_filename(asset_name);
    let target_path = update_dir.join(&safe_name);
    // Remove stale previous download if present
    let _ = tokio::fs::remove_file(&target_path).await;

    let mut headers = HashMap::new();
    let (eff_url, accelerated) = resolve_accelerated_url(download_url, &mut headers, settings);

    let probe = match probe_http_target(&client, &eff_url, Some(&safe_name), &headers).await {
        Ok(p) => p,
        Err(e) if accelerated => {
            warn!("CF Worker update download probe failed ({e}); falling back to direct GitHub");
            probe_http_target(&client, download_url, Some(&safe_name), &HashMap::new()).await?
        }
        Err(e) => return Err(e),
    };

    let segs = build_segments(probe.total_bytes, 8, probe.supports_range);
    let progress = Arc::new(LiveSegmentProgress::new(segs, probe.total_bytes));
    let rate_limiter = Arc::new(RateLimiter::new(0)); // Always full speed for app updates
    let (_cancel_tx, cancel_rx) = watch::channel(false);

    let cb = Arc::new(on_progress);
    let prog_poll = progress.clone();
    let cb_poll = cb.clone();
    let done_flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let done_poll = done_flag.clone();

    let reporter = tokio::spawn(async move {
        let mut last_bytes = 0u64;
        let mut last_ts = Instant::now();
        let mut interval = tokio::time::interval(Duration::from_millis(250));
        while !done_poll.load(Ordering::Relaxed) {
            interval.tick().await;
            let now = Instant::now();
            let dt = now.duration_since(last_ts).as_secs_f64().max(0.05);
            let dl = prog_poll.downloaded_bytes.load(Ordering::Relaxed);
            let total = prog_poll.total_bytes.load(Ordering::Relaxed);
            let speed = ((dl.saturating_sub(last_bytes)) as f64 / dt) as u64;
            last_bytes = dl;
            last_ts = now;
            let pct = if total > 0 {
                (dl as f64 / total as f64 * 100.0).clamp(0.0, 99.9)
            } else {
                0.0
            };
            cb_poll(UpdateProgressEvent {
                stage: "downloading".to_string(),
                downloaded_bytes: dl,
                total_bytes: total,
                progress: pct,
                speed_bps: speed,
                message: format!("正在高速下载更新包 ({pct:.1}%)..."),
            });
        }
    });

    let part_path = crate::http_engine::part_path_for(&target_path);
    let outcome = run_http_download(
        client,
        probe.final_url,
        target_path.clone(),
        part_path,
        probe.total_bytes,
        probe.supports_range,
        5,
        settings.disk_cache_mb,
        probe.effective_headers,
        progress.clone(),
        rate_limiter,
        cancel_rx,
    )
    .await;

    done_flag.store(true, Ordering::Relaxed);
    let _ = reporter.await;

    match outcome? {
        HttpRunOutcome::Completed { file_path, total_bytes } => {
            if total_bytes < 100 * 1024 {
                return Err(anyhow!("下载的更新包体积异常（{total_bytes} B），已中止安装"));
            }
            info!(path = %file_path.display(), bytes = total_bytes, "Update installer downloaded");
            cb(UpdateProgressEvent {
                stage: "launching".to_string(),
                downloaded_bytes: total_bytes,
                total_bytes,
                progress: 100.0,
                speed_bps: 0,
                message: "下载完成，正在启动新版安装程序...".to_string(),
            });
            Ok(file_path)
        }
        HttpRunOutcome::Paused => Err(anyhow!("更新下载被取消")),
    }
}
