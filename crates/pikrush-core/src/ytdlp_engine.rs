use crate::hls_engine::try_ffmpeg_merge_av;
use crate::http_engine::{
    apply_custom_headers, build_parallel_download_client, build_raw_parallel_client,
    build_segments, ensure_unique_file_path, is_youtube_googlevideo_url, probe_http_target,
    resolve_accelerated_url, run_http_download, run_http_download_with_chunk_cap,
    sanitize_filename, HttpRunOutcome, LiveSegmentProgress, YOUTUBE_MAX_RANGE_CHUNK_BYTES,
};
use crate::model::{EngineSettings, SegmentState};
use crate::ratelimit::RateLimiter;
use anyhow::{anyhow, Context, Result};
use flate2::read::GzDecoder;
use futures_util::StreamExt;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::Ordering;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::{watch, Mutex, Semaphore};
use tracing::{info, warn};
use url::Url;

static TOOLCHAIN_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
static PREWARM_SEMAPHORE: OnceLock<Semaphore> = OnceLock::new();

const RESOLVE_CACHE_TTL: Duration = Duration::from_secs(10 * 60);
const RESOLVE_CACHE_MAX_ENTRIES: usize = 32;

type ResolveCacheKey = (String, String, bool);
type InflightResult = std::result::Result<Option<ResolvedYtDlpMedia>, String>;
type InflightMap = HashMap<ResolveCacheKey, watch::Receiver<Option<InflightResult>>>;

static RESOLVE_CACHE: OnceLock<Mutex<HashMap<ResolveCacheKey, ResolvedYtDlpMedia>>> =
    OnceLock::new();
static INFLIGHT_RESOLVES: OnceLock<Mutex<InflightMap>> = OnceLock::new();

#[derive(Debug, Clone)]
pub struct YtDlpToolchain {
    pub ytdlp: PathBuf,
    pub ffmpeg: Option<PathBuf>,
    pub js_runtime: Option<(String, PathBuf)>,
}

#[derive(Debug, Clone)]
pub struct ResolvedStream {
    pub url: String,
    pub ext: String,
    pub filesize: Option<u64>,
    pub protocol: String,
    pub http_headers: HashMap<String, String>,
}

#[derive(Debug, Clone)]
pub struct ResolvedYtDlpMedia {
    pub id: String,
    pub title: String,
    pub streams: Vec<ResolvedStream>,
    pub resolved_at: Instant,
}

#[derive(Debug, Serialize, Deserialize)]
struct YtTrackCheckpoint {
    total_bytes: u64,
    segments: Vec<SegmentState>,
}

#[derive(Debug)]
pub enum YtDlpRunOutcome {
    Completed { file_path: PathBuf, total_bytes: u64 },
    Paused,
}

struct TempFileGuard(Option<PathBuf>);

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

fn normalize_quality_key(quality: Option<&str>) -> String {
    match quality.unwrap_or("best").trim().to_ascii_lowercase().as_str() {
        "audio" | "m4a" | "mp3" => "audio".to_string(),
        "2160p" | "4k" => "2160p".to_string(),
        "1440p" | "2k" => "1440p".to_string(),
        "1080p" => "1080p".to_string(),
        "720p" => "720p".to_string(),
        "480p" => "480p".to_string(),
        _ => "best".to_string(),
    }
}

async fn get_cached_resolution(key: &ResolveCacheKey) -> Option<ResolvedYtDlpMedia> {
    let cache = RESOLVE_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = cache.lock().await;
    if let Some(entry) = guard.get(key) {
        if entry.resolved_at.elapsed() < RESOLVE_CACHE_TTL {
            return Some(entry.clone());
        }
        guard.remove(key);
    }
    None
}

async fn put_cached_resolution(key: ResolveCacheKey, media: ResolvedYtDlpMedia) {
    let cache = RESOLVE_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = cache.lock().await;
    if guard.len() >= RESOLVE_CACHE_MAX_ENTRIES {
        if let Some(oldest_key) = guard
            .iter()
            .min_by_key(|(_, v)| v.resolved_at)
            .map(|(k, _)| k.clone())
        {
            guard.remove(&oldest_key);
        }
    }
    guard.insert(key, media);
}

async fn invalidate_cached_resolution(key: &ResolveCacheKey) {
    let cache = RESOLVE_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    cache.lock().await.remove(key);
}

/// Returns true if the URL is a YouTube video / Shorts / Live / youtu.be link handled by `yt-dlp`.
pub fn is_ytdlp_url(raw: &str) -> bool {
    extract_youtube_video_id(raw).is_some()
}

/// Extracts the YouTube video ID from standard watch, shorts, live, embed, music, or youtu.be URLs.
pub fn extract_youtube_video_id(raw: &str) -> Option<String> {
    let parsed = Url::parse(raw.trim()).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    let host = parsed.host_str()?.to_ascii_lowercase();

    if host == "youtu.be" || host == "www.youtu.be" {
        let seg = parsed.path_segments()?.next()?.trim();
        return validate_yt_id(seg);
    }

    let is_youtube_host = host == "youtube.com"
        || host == "www.youtube.com"
        || host == "m.youtube.com"
        || host == "music.youtube.com"
        || host == "youtube-nocookie.com"
        || host == "www.youtube-nocookie.com";
    if !is_youtube_host {
        return None;
    }

    let path = parsed.path();
    if path == "/watch" || path == "/watch/" {
        for (k, v) in parsed.query_pairs() {
            if k == "v" {
                return validate_yt_id(v.trim());
            }
        }
        return None;
    }

    let mut segs = parsed.path_segments()?;
    let first = segs.next()?;
    if matches!(first, "shorts" | "live" | "embed" | "v") {
        let second = segs.next()?.trim();
        return validate_yt_id(second);
    }

    None
}

fn validate_yt_id(id: &str) -> Option<String> {
    if id.len() >= 6
        && id.len() <= 32
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        Some(id.to_string())
    } else {
        None
    }
}

/// Normalizes any YouTube watch/shorts/live/youtu.be URL into canonical `https://www.youtube.com/watch?v=<id>`.
pub fn canonicalize_youtube_url(raw: &str) -> Option<String> {
    let id = extract_youtube_video_id(raw)?;
    Some(format!("https://www.youtube.com/watch?v={id}"))
}

fn exe_name(base: &str) -> String {
    if cfg!(target_os = "windows") && !base.to_ascii_lowercase().ends_with(".exe") {
        format!("{base}.exe")
    } else {
        base.to_string()
    }
}

/// Finds an external binary by searching `data_dir/bin`, optional bundled resource dirs, and system `PATH`.
pub fn find_binary(name: &str, bundled_hint: Option<&Path>, data_dir: &Path) -> Option<PathBuf> {
    let filename = exe_name(name);

    // 1. Auto-provisioned / user-updated binary inside data_dir/bin (highest priority)
    let data_bin = data_dir.join("bin").join(&filename);
    if data_bin.is_file() {
        return Some(data_bin);
    }

    // 2. Bundled application resources (e.g. Tauri resource_dir/bin/)
    if let Some(hint) = bundled_hint {
        let candidates = [
            hint.join("bin").join(&filename),
            hint.join(&filename),
            hint.join("resources").join("bin").join(&filename),
        ];
        for cand in candidates {
            if cand.is_file() {
                return Some(cand);
            }
        }
    }

    // 3. System PATH lookup (fast filesystem scan, zero subprocess overhead)
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let cand = dir.join(&filename);
            if cand.is_file() {
                return Some(cand);
            }
        }
    }

    None
}

/// Convenience helper shared with HLS/DASH remuxers to discover auto-provisioned or system `ffmpeg`.
pub fn find_ffmpeg_binary(bundled_hint: Option<&Path>, data_dir: &Path) -> Option<PathBuf> {
    find_binary("ffmpeg", bundled_hint, data_dir)
}

/// Discovers an unpacked Windows `yt-dlp_win.zip` onedir installation (`yt-dlp-fast/yt-dlp.exe`)
/// which skips PyInstaller `--onefile` temporary extraction + Defender rescan (~0.3s vs ~5s startup!).
fn find_ytdlp_fast_binary(bundled_hint: Option<&Path>, data_dir: &Path) -> Option<PathBuf> {
    let filename = exe_name("yt-dlp");
    let data_fast = data_dir.join("bin").join("yt-dlp-fast").join(&filename);
    if data_fast.is_file() {
        return Some(data_fast);
    }
    if let Some(hint) = bundled_hint {
        for cand in [
            hint.join("bin").join("yt-dlp-fast").join(&filename),
            hint.join("yt-dlp-fast").join(&filename),
        ] {
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    None
}

fn build_tool_parallel_client(base_client: &Client, settings: &EngineSettings) -> Client {
    let proxy_opt = (!settings.bt_proxy_url.trim().is_empty()).then_some(settings.bt_proxy_url.trim());
    build_parallel_download_client(&settings.user_agent, proxy_opt)
        .unwrap_or_else(|_| base_client.clone())
}

fn ytdlp_download_url() -> &'static str {
    if cfg!(target_os = "windows") {
        "https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp.exe"
    } else if cfg!(target_os = "macos") {
        "https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp_macos"
    } else if cfg!(target_arch = "aarch64") {
        "https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp_linux_aarch64"
    } else {
        "https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp_linux"
    }
}

fn ytdlp_win_onedir_url() -> &'static str {
    "https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp_win.zip"
}

fn deno_zip_url() -> Option<&'static str> {
    if cfg!(target_os = "windows") {
        Some("https://github.com/denoland/deno/releases/latest/download/deno-x86_64-pc-windows-msvc.zip")
    } else if cfg!(target_os = "macos") {
        if cfg!(target_arch = "aarch64") {
            Some("https://github.com/denoland/deno/releases/latest/download/deno-aarch64-apple-darwin.zip")
        } else {
            Some("https://github.com/denoland/deno/releases/latest/download/deno-x86_64-apple-darwin.zip")
        }
    } else if cfg!(target_os = "linux") {
        if cfg!(target_arch = "aarch64") {
            Some("https://github.com/denoland/deno/releases/latest/download/deno-aarch64-unknown-linux-gnu.zip")
        } else {
            Some("https://github.com/denoland/deno/releases/latest/download/deno-x86_64-unknown-linux-gnu.zip")
        }
    } else {
        None
    }
}

#[cfg(unix)]
fn mark_executable(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    if let Ok(meta) = std::fs::metadata(path) {
        let mut perms = meta.permissions();
        perms.set_mode(0o755);
        let _ = std::fs::set_permissions(path, perms);
    }
}

#[cfg(not(unix))]
fn mark_executable(_path: &Path) {}

/// Downloads an official tool binary using 8-thread parallel HTTP/1.1 Range acceleration
/// (falling back cleanly to streaming GET) while updating live task progress & MB/%.
async fn download_tool_file<F>(
    client: &Client,
    origin_url: &str,
    dest_path: &Path,
    label: &str,
    settings: &EngineSettings,
    task_progress: &Arc<LiveSegmentProgress>,
    cancel_rx: &mut watch::Receiver<bool>,
    on_status: &F,
) -> Result<()>
where
    F: Fn(&str),
{
    if let Some(parent) = dest_path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }

    let mut hdrs = HashMap::new();
    let (eff_url, accelerated) = resolve_accelerated_url(origin_url, &mut hdrs, settings);

    // Fast 8-thread parallel path (GitHub Releases CDN supports Range 206 -> ~6x faster!)
    let probe_res = match probe_http_target(client, &eff_url, None, &hdrs).await {
        Ok(info) => Ok(info),
        Err(_) if accelerated => {
            let empty = HashMap::new();
            probe_http_target(client, origin_url, None, &empty).await
        }
        Err(e) => Err(e),
    };

    if let Ok(info) = probe_res {
        if info.supports_range && info.total_bytes >= 512 * 1024 {
            let segs = build_segments(info.total_bytes, 8, true);
            let tool_prog = Arc::new(LiveSegmentProgress::new(segs, info.total_bytes));
            task_progress.total_bytes.store(info.total_bytes, Ordering::Relaxed);
            task_progress.downloaded_bytes.store(0, Ordering::Relaxed);

            let part_path = dest_path.with_extension("part");
            let limiter = Arc::new(RateLimiter::new(0));

            let dl_fut = run_http_download(
                client.clone(),
                info.final_url,
                dest_path.to_path_buf(),
                part_path.clone(),
                info.total_bytes,
                true,
                4,
                32,
                info.effective_headers,
                tool_prog.clone(),
                limiter,
                cancel_rx.clone(),
            );
            tokio::pin!(dl_fut);

            let mut ticker = tokio::time::interval(Duration::from_millis(350));
            let res = loop {
                tokio::select! {
                    r = &mut dl_fut => break r,
                    _ = ticker.tick() => {
                        let dl = tool_prog.downloaded_bytes.load(Ordering::Relaxed);
                        let tot = info.total_bytes;
                        task_progress.downloaded_bytes.store(dl, Ordering::Relaxed);
                        let pct = ((dl as f64 / tot.max(1) as f64) * 100.0).min(100.0);
                        let dl_mb = dl as f64 / (1024.0 * 1024.0);
                        let tot_mb = tot as f64 / (1024.0 * 1024.0);
                        on_status(&format!(
                            "首次加速配置 {label} ({dl_mb:.1} / {tot_mb:.1} MB · {pct:.0}%)..."
                        ));
                    }
                }
            };

            match res {
                Ok(HttpRunOutcome::Completed { .. }) => {
                    mark_executable(dest_path);
                    return Ok(());
                }
                Ok(HttpRunOutcome::Paused) => {
                    let _ = tokio::fs::remove_file(&part_path).await;
                    return Err(anyhow!("paused"));
                }
                Err(e) => {
                    let _ = tokio::fs::remove_file(&part_path).await;
                    warn!(label, err = %e, "Parallel tool download failed; falling back to single stream");
                }
            }
        }
    }

    // Fallback: single-stream download with live progress reporting
    let resp = match apply_custom_headers(client.get(&eff_url), &hdrs).send().await {
        Ok(r) if r.status().is_success() => r,
        Ok(_) if accelerated => client.get(origin_url).send().await?,
        Err(_) if accelerated => client.get(origin_url).send().await?,
        Ok(r) => return Err(anyhow!("下载组件失败 (HTTP {})", r.status())),
        Err(e) => return Err(e.into()),
    };

    if !resp.status().is_success() {
        return Err(anyhow!("下载组件失败 (HTTP {})", resp.status()));
    }

    let total = resp.content_length().unwrap_or(0);
    task_progress.total_bytes.store(total, Ordering::Relaxed);
    task_progress.downloaded_bytes.store(0, Ordering::Relaxed);

    let tmp_path = dest_path.with_extension("part");
    let mut file = tokio::fs::File::create(&tmp_path).await?;
    let mut stream = resp.bytes_stream();
    let mut downloaded = 0u64;
    let mut last_ui = Instant::now();

    loop {
        tokio::select! {
            _ = cancel_rx.changed() => {
                if *cancel_rx.borrow() {
                    drop(file);
                    let _ = tokio::fs::remove_file(&tmp_path).await;
                    return Err(anyhow!("paused"));
                }
            }
            next = stream.next() => {
                match next {
                    Some(Ok(chunk)) => {
                        file.write_all(&chunk).await?;
                        downloaded += chunk.len() as u64;
                        task_progress.downloaded_bytes.store(downloaded, Ordering::Relaxed);
                        if last_ui.elapsed() >= Duration::from_millis(350) {
                            last_ui = Instant::now();
                            let dl_mb = downloaded as f64 / (1024.0 * 1024.0);
                            if total > 0 {
                                let tot_mb = total as f64 / (1024.0 * 1024.0);
                                let pct = ((downloaded as f64 / total as f64) * 100.0).min(100.0);
                                on_status(&format!(
                                    "首次配置 {label} ({dl_mb:.1} / {tot_mb:.1} MB · {pct:.0}%)..."
                                ));
                            } else {
                                on_status(&format!("首次配置 {label} ({dl_mb:.1} MB)..."));
                            }
                        }
                    }
                    Some(Err(e)) => {
                        drop(file);
                        let _ = tokio::fs::remove_file(&tmp_path).await;
                        return Err(e.into());
                    }
                    None => break,
                }
            }
        }
    }

    file.flush().await?;
    drop(file);

    if dest_path.exists() {
        let _ = tokio::fs::remove_file(dest_path).await;
    }
    tokio::fs::rename(&tmp_path, dest_path).await?;
    mark_executable(dest_path);
    Ok(())
}

fn extract_gz_binary(gz_path: &Path, dest_path: &Path) -> Result<()> {
    let f = std::fs::File::open(gz_path)
        .with_context(|| format!("无法打开 GZIP 压缩包 {}", gz_path.display()))?;
    let mut decoder = GzDecoder::new(f);
    let tmp_out = dest_path.with_extension("extract");
    let mut out = std::fs::File::create(&tmp_out)?;
    let mut buf = [0u8; 128 * 1024];
    loop {
        let n = decoder.read(&mut buf)?;
        if n == 0 {
            break;
        }
        out.write_all(&buf[..n])?;
    }
    out.flush()?;
    drop(out);
    if dest_path.exists() {
        let _ = std::fs::remove_file(dest_path);
    }
    std::fs::rename(&tmp_out, dest_path)?;
    mark_executable(dest_path);
    Ok(())
}

fn extract_binary_from_zip(zip_path: &Path, target_basename: &str, dest_path: &Path) -> Result<()> {
    let f = std::fs::File::open(zip_path)
        .with_context(|| format!("无法打开压缩包 {}", zip_path.display()))?;
    let mut archive = zip::ZipArchive::new(f).context("无法解析 ZIP 压缩包")?;
    let needle_low = target_basename.to_ascii_lowercase();

    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)?;
        if entry.is_dir() {
            continue;
        }
        let name = entry.name().replace('\\', "/");
        let base = name.rsplit('/').next().unwrap_or(&name);
        if base.eq_ignore_ascii_case(&needle_low) {
            let tmp_out = dest_path.with_extension("extract");
            let mut out = std::fs::File::create(&tmp_out)?;
            let mut buf = [0u8; 128 * 1024];
            loop {
                let n = entry.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                out.write_all(&buf[..n])?;
            }
            out.flush()?;
            drop(out);
            if dest_path.exists() {
                let _ = std::fs::remove_file(dest_path);
            }
            std::fs::rename(&tmp_out, dest_path)?;
            mark_executable(dest_path);
            return Ok(());
        }
    }
    Err(anyhow!("压缩包中未找到目标程序: {target_basename}"))
}

/// Safely extracts an entire ZIP archive (e.g. `yt-dlp_win.zip` onedir bundle with `_internal/`)
/// into `dest_dir`, automatically stripping a single shared top-level wrapper folder if present.
fn extract_zip_tree_and_find_exe(
    zip_path: &Path,
    dest_dir: &Path,
    target_basename: &str,
) -> Result<PathBuf> {
    let f = std::fs::File::open(zip_path)
        .with_context(|| format!("无法打开压缩包 {}", zip_path.display()))?;
    let mut archive = zip::ZipArchive::new(f).context("无法解析 ZIP 压缩包")?;

    // Check if all file entries share a single top-level directory (e.g. `yt-dlp_win/...`)
    let mut common_root: Option<String> = None;
    let mut strip_root = true;
    for i in 0..archive.len() {
        let entry = archive.by_index(i)?;
        let Some(rel) = entry.enclosed_name() else {
            continue;
        };
        let mut comps = rel.components();
        let Some(Component::Normal(first)) = comps.next() else {
            strip_root = false;
            break;
        };
        // If there is a file directly at archive root (only 1 component and not a dir), don't strip
        if !entry.is_dir() && comps.next().is_none() {
            strip_root = false;
            break;
        }
        let first_str = first.to_string_lossy().to_string();
        match &common_root {
            None => common_root = Some(first_str),
            Some(existing) if existing == &first_str => {}
            Some(_) => {
                strip_root = false;
                break;
            }
        }
    }

    let staging = dest_dir.with_extension("staging");
    if staging.exists() {
        let _ = std::fs::remove_dir_all(&staging);
    }
    std::fs::create_dir_all(&staging)?;

    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)?;
        let Some(enclosed) = entry.enclosed_name() else {
            continue;
        };
        let rel_path = if strip_root {
            let mut comps = enclosed.components();
            let _ = comps.next();
            comps.as_path().to_path_buf()
        } else {
            enclosed.to_path_buf()
        };
        if rel_path.as_os_str().is_empty() {
            continue;
        }

        let out_path = staging.join(&rel_path);
        if entry.is_dir() {
            std::fs::create_dir_all(&out_path)?;
        } else {
            if let Some(parent) = out_path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let mut out = std::fs::File::create(&out_path)?;
            std::io::copy(&mut entry, &mut out)?;
        }
    }

    let expected_exe = staging.join(target_basename);
    if !expected_exe.is_file() {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(anyhow!("解压目录中未找到 {target_basename}"));
    }

    if dest_dir.exists() {
        let _ = std::fs::remove_dir_all(dest_dir);
    }
    std::fs::rename(&staging, dest_dir)?;
    let final_exe = dest_dir.join(target_basename);
    mark_executable(&final_exe);
    Ok(final_exe)
}

/// Ensures `yt-dlp` (preferring unpacked Windows `yt-dlp_win.zip` for ~0.3s startup!),
/// JS runtime `deno`/`node`, and lightweight 29MB Windows `ffmpeg` are available.
/// Missing components are automatically downloaded once in 8-thread parallel mode into `data_dir/bin/`.
#[allow(clippy::too_many_arguments)]
pub async fn ensure_ytdlp_toolchain<F>(
    base_client: &Client,
    settings: &EngineSettings,
    data_dir: &Path,
    bundled_hint: Option<&Path>,
    task_progress: &Arc<LiveSegmentProgress>,
    cancel_rx: &mut watch::Receiver<bool>,
    on_status: F,
) -> Result<YtDlpToolchain>
where
    F: Fn(&str),
{
    let lock = TOOLCHAIN_LOCK.get_or_init(|| Mutex::new(()));
    let _guard = lock.lock().await;

    let bin_dir = data_dir.join("bin");
    tokio::fs::create_dir_all(&bin_dir).await.ok();
    let client = build_tool_parallel_client(base_client, settings);
    let mut downloaded_any = false;

    // 1. yt-dlp binary:
    //    On Windows, prefer unpacked `yt-dlp_win.zip` (`yt-dlp-fast/yt-dlp.exe`) which eliminates
    //    PyInstaller `--onefile` temp extraction + Defender scans (cutting cold start from ~5s to ~0.3s!).
    let ytdlp = if let Some(fast_bin) = find_ytdlp_fast_binary(bundled_hint, data_dir) {
        fast_bin
    } else if cfg!(target_os = "windows") {
        let existing_onefile = find_binary("yt-dlp", bundled_hint, data_dir);
        let fast_dir = bin_dir.join("yt-dlp-fast");
        let zip_tmp = bin_dir.join("yt-dlp-win.zip");
        downloaded_any = true;
        on_status("首次升级免解压高速解析引擎 yt-dlp (8 线程 · 解析提速 10x)...");
        let onedir_res = match download_tool_file(
            &client,
            ytdlp_win_onedir_url(),
            &zip_tmp,
            "高速版 yt-dlp",
            settings,
            task_progress,
            cancel_rx,
            &on_status,
        )
        .await
        {
            Ok(()) => {
                let z = zip_tmp.clone();
                let d = fast_dir.clone();
                let target_name = exe_name("yt-dlp");
                let extracted = tokio::task::spawn_blocking(move || {
                    extract_zip_tree_and_find_exe(&z, &d, &target_name)
                })
                .await;
                let _ = tokio::fs::remove_file(&zip_tmp).await;
                match extracted {
                    Ok(Ok(exe)) => {
                        info!(dest = %exe.display(), "Auto-provisioned unpacked Windows yt-dlp-fast");
                        Some(exe)
                    }
                    other => {
                        warn!(err = ?other, "Failed to extract yt-dlp_win.zip; falling back to single-file yt-dlp.exe");
                        None
                    }
                }
            }
            Err(e) if e.to_string() == "paused" => return Err(e),
            Err(e) => {
                warn!(err = %e, "Failed to download yt-dlp_win.zip; falling back to single-file yt-dlp.exe");
                None
            }
        };

        if let Some(exe) = onedir_res {
            exe
        } else if let Some(existing) = existing_onefile {
            existing
        } else {
            on_status("首次加速配置解析引擎 yt-dlp (8 线程)...");
            let dest = bin_dir.join(exe_name("yt-dlp"));
            download_tool_file(
                &client,
                ytdlp_download_url(),
                &dest,
                "yt-dlp",
                settings,
                task_progress,
                cancel_rx,
                &on_status,
            )
            .await
            .context("自动下载 yt-dlp 失败，请确认网络或代理畅通")?;
            dest
        }
    } else if let Some(found) = find_binary("yt-dlp", bundled_hint, data_dir) {
        found
    } else {
        downloaded_any = true;
        on_status("首次加速配置解析引擎 yt-dlp (8 线程)...");
        let dest = bin_dir.join(exe_name("yt-dlp"));
        info!(dest = %dest.display(), "Auto-provisioning official yt-dlp binary");
        download_tool_file(
            &client,
            ytdlp_download_url(),
            &dest,
            "yt-dlp",
            settings,
            task_progress,
            cancel_rx,
            &on_status,
        )
        .await
        .context("自动下载 yt-dlp 失败，请确认网络或代理畅通")?;
        dest
    };

    // 2. JavaScript runtime (`deno` or `node`) for 2026 YouTube EJS signature / n-challenge unlocking
    let js_runtime = if let Some(p) = find_binary("deno", bundled_hint, data_dir) {
        Some(("deno".to_string(), p))
    } else if let Some(p) = find_binary("node", bundled_hint, data_dir) {
        Some(("node".to_string(), p))
    } else if let Some(url) = deno_zip_url() {
        downloaded_any = true;
        on_status("首次加速配置高速解码组件 deno (8 线程)...");
        let zip_tmp = bin_dir.join("deno-download.zip");
        let deno_dest = bin_dir.join(exe_name("deno"));
        match download_tool_file(
            &client,
            url,
            &zip_tmp,
            "deno 解码器",
            settings,
            task_progress,
            cancel_rx,
            &on_status,
        )
        .await
        {
            Ok(()) => {
                let z = zip_tmp.clone();
                let d = deno_dest.clone();
                let target_name = exe_name("deno");
                let extracted = tokio::task::spawn_blocking(move || {
                    extract_binary_from_zip(&z, &target_name, &d)
                })
                .await;
                let _ = tokio::fs::remove_file(&zip_tmp).await;
                match extracted {
                    Ok(Ok(())) => {
                        info!(dest = %deno_dest.display(), "Auto-provisioned deno JS runtime");
                        Some(("deno".to_string(), deno_dest))
                    }
                    other => {
                        warn!(err = ?other, "Failed to extract deno runtime; proceeding with fallback clients");
                        None
                    }
                }
            }
            Err(e) if e.to_string() == "paused" => return Err(e),
            Err(e) => {
                warn!(err = %e, "Failed to auto-download deno runtime; proceeding with fallback clients");
                None
            }
        }
    } else {
        None
    };

    // 3. ffmpeg binary (enables lossless 4K/2K/1080P MP4 video+audio merging & M4A audio extraction)
    // Primary Windows build: 29.5 MB static ffmpeg.exe.gz (7x smaller than 208 MB full suite!)
    let ffmpeg = if let Some(found) = find_binary("ffmpeg", bundled_hint, data_dir) {
        Some(found)
    } else if cfg!(target_os = "windows") {
        downloaded_any = true;
        on_status("首次加速配置轻量 4K 音画合并组件 ffmpeg (29 MB · 8 线程)...");
        let gz_tmp = bin_dir.join("ffmpeg-win32-x64.gz");
        let ffmpeg_dest = bin_dir.join("ffmpeg.exe");
        let fast_url =
            "https://github.com/eugeneware/ffmpeg-static/releases/latest/download/ffmpeg-win32-x64.gz";

        let fast_ok = match download_tool_file(
            &client,
            fast_url,
            &gz_tmp,
            "轻量 ffmpeg",
            settings,
            task_progress,
            cancel_rx,
            &on_status,
        )
        .await
        {
            Ok(()) => {
                let g = gz_tmp.clone();
                let d = ffmpeg_dest.clone();
                let extracted =
                    tokio::task::spawn_blocking(move || extract_gz_binary(&g, &d)).await;
                let _ = tokio::fs::remove_file(&gz_tmp).await;
                matches!(extracted, Ok(Ok(())))
            }
            Err(e) if e.to_string() == "paused" => return Err(e),
            Err(e) => {
                warn!(err = %e, "Lightweight ffmpeg-static download failed; trying fallback archive");
                false
            }
        };

        if fast_ok {
            info!(dest = %ffmpeg_dest.display(), "Auto-provisioned lightweight ffmpeg.exe");
            Some(ffmpeg_dest)
        } else {
            let zip_tmp = bin_dir.join("ffmpeg-download.zip");
            let fallback_url = "https://github.com/yt-dlp/FFmpeg-Builds/releases/download/latest/ffmpeg-master-latest-win64-gpl.zip";
            match download_tool_file(
                &client,
                fallback_url,
                &zip_tmp,
                "ffmpeg 备用包",
                settings,
                task_progress,
                cancel_rx,
                &on_status,
            )
            .await
            {
                Ok(()) => {
                    let z = zip_tmp.clone();
                    let d = ffmpeg_dest.clone();
                    let extracted = tokio::task::spawn_blocking(move || {
                        extract_binary_from_zip(&z, "ffmpeg.exe", &d)
                    })
                    .await;
                    let _ = tokio::fs::remove_file(&zip_tmp).await;
                    match extracted {
                        Ok(Ok(())) => Some(ffmpeg_dest),
                        _ => None,
                    }
                }
                Err(e) if e.to_string() == "paused" => return Err(e),
                Err(_) => None,
            }
        }
    } else {
        None
    };

    if downloaded_any {
        // Reset progress counters cleanly before the real video stream begins
        task_progress.downloaded_bytes.store(0, Ordering::Relaxed);
        task_progress.total_bytes.store(0, Ordering::Relaxed);
        task_progress.override_speed_bps.store(0, Ordering::Relaxed);
    }

    Ok(YtDlpToolchain {
        ytdlp,
        ffmpeg,
        js_runtime,
    })
}

fn build_format_selector(quality: Option<&str>, has_ffmpeg: bool) -> String {
    let q = quality
        .unwrap_or("best")
        .trim()
        .to_ascii_lowercase();

    match q.as_str() {
        "audio" | "m4a" | "mp3" => "bestaudio[ext=m4a]/bestaudio/best".to_string(),
        "2160p" | "4k" => build_video_height_selector(Some(2160), has_ffmpeg),
        "1440p" | "2k" => build_video_height_selector(Some(1440), has_ffmpeg),
        "1080p" => build_video_height_selector(Some(1080), has_ffmpeg),
        "720p" => build_video_height_selector(Some(720), has_ffmpeg),
        "480p" => build_video_height_selector(Some(480), has_ffmpeg),
        _ => build_video_height_selector(None, has_ffmpeg),
    }
}

fn build_video_height_selector(max_height: Option<u32>, has_ffmpeg: bool) -> String {
    if has_ffmpeg {
        match max_height {
            Some(h) => format!(
                "bestvideo[height<={h}][ext=mp4]+bestaudio[ext=m4a]/bestvideo[height<={h}]+bestaudio[ext=m4a]/bestvideo[height<={h}]+bestaudio/best[height<={h}]/best"
            ),
            None => "bestvideo[ext=mp4]+bestaudio[ext=m4a]/bestvideo+bestaudio[ext=m4a]/bestvideo+bestaudio/best"
                .to_string(),
        }
    } else {
        match max_height {
            Some(h) => format!("best[height<={h}][ext=mp4]/best[height<={h}]/best"),
            None => "best[ext=mp4]/best".to_string(),
        }
    }
}

fn build_format_args(quality: Option<&str>, has_ffmpeg: bool) -> Vec<String> {
    let q = quality
        .unwrap_or("best")
        .trim()
        .to_ascii_lowercase();
    let fmt = build_format_selector(quality, has_ffmpeg);

    match q.as_str() {
        "audio" | "m4a" | "mp3" => {
            if has_ffmpeg {
                vec![
                    "-f".into(),
                    fmt,
                    "-x".into(),
                    "--audio-format".into(),
                    "m4a".into(),
                ]
            } else {
                vec!["-f".into(), fmt]
            }
        }
        _ => {
            if has_ffmpeg {
                vec![
                    "-f".into(),
                    fmt,
                    "--merge-output-format".into(),
                    "mp4".into(),
                ]
            } else {
                vec!["-f".into(), fmt]
            }
        }
    }
}

/// Returns true ONLY when the Cookie header contains genuine `HttpOnly` YouTube auth cookies
/// (supplied by the browser extension's `chrome.cookies.getAll` or ScriptCat/TM-Beta `GM_cookie`).
///
/// Crucial: `document.cookie` from standard Tampermonkey contains non-HttpOnly `SID=`/`SAPISID=`
/// WITHOUT `HSID`/`SSID`/`__Secure-1PSID`/`LOGIN_INFO`. Feeding that half-baked cookie jar to
/// `yt-dlp` poisons YouTube's InnerTube API and triggers immediate `No title found in player responses`
/// + `Sign in to confirm you're not a bot`!
pub fn has_complete_youtube_auth_cookies(cookie_str: &str) -> bool {
    let mut has_1psid = false;
    let mut has_3psid = false;
    let mut has_login_info = false;
    let mut has_hsid = false;
    let mut has_ssid = false;

    for part in cookie_str.split(';') {
        let Some((name, val)) = part.trim().split_once('=') else {
            continue;
        };
        if val.trim().is_empty() {
            continue;
        }
        match name.trim() {
            "__Secure-1PSID" => has_1psid = true,
            "__Secure-3PSID" => has_3psid = true,
            "LOGIN_INFO" => has_login_info = true,
            "HSID" => has_hsid = true,
            "SSID" => has_ssid = true,
            _ => {}
        }
    }

    has_1psid || has_3psid || has_login_info || (has_hsid && has_ssid)
}

fn format_netscape_youtube_cookies(cookie_str: &str) -> String {
    let mut content = String::from("# Netscape HTTP Cookie File\n");
    let expiry = chrono::Utc::now().timestamp() + 86400 * 30;

    for part in cookie_str.split(';') {
        let trimmed = part.trim();
        if let Some((name, val)) = trimmed.split_once('=') {
            let n = name.trim();
            let v = val.trim();
            if n.is_empty() || v.is_empty() {
                continue;
            }
            let secure = if n.starts_with("__Secure-") || n.starts_with("__Host-") {
                "TRUE"
            } else {
                "FALSE"
            };
            content.push_str(&format!(
                ".youtube.com\tTRUE\t/\t{secure}\t{expiry}\t{n}\t{v}\n"
            ));
        }
    }
    content
}

/// Resolves a verified full-auth YouTube `cookies.txt` file, preferring:
/// 1. Live complete HttpOnly cookies from extension / ScriptCat `GM_cookie` (also persisted for future paste links)
/// 2. User-configured `settings.youtube_cookies_path`
/// 3. Previously synced `<data_dir>/youtube_cookies.txt`
///
/// Returns `(Option<PathBuf>, Option<TempFileGuard>)`. Never returns a broken partial `document.cookie` file!
fn resolve_youtube_cookies_file(
    headers: &HashMap<String, String>,
    settings: &EngineSettings,
    data_dir: &Path,
    temp_dir: &Path,
) -> (Option<PathBuf>, Option<TempFileGuard>) {
    if let Some(cookie_str) = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("cookie"))
        .map(|(_, v)| v.as_str())
    {
        if has_complete_youtube_auth_cookies(cookie_str) {
            let content = format_netscape_youtube_cookies(cookie_str);
            // Persist live full cookies so manually pasted YouTube URLs also work effortlessly
            let persisted = data_dir.join("youtube_cookies.txt");
            let _ = std::fs::create_dir_all(data_dir);
            let _ = std::fs::write(&persisted, &content);

            let _ = std::fs::create_dir_all(temp_dir);
            let cookie_path =
                temp_dir.join(format!("yt_cookies_{}.txt", uuid::Uuid::new_v4().simple()));
            if std::fs::write(&cookie_path, &content).is_ok() {
                return (Some(cookie_path.clone()), Some(TempFileGuard(Some(cookie_path))));
            }
            if persisted.is_file() {
                return (Some(persisted), None);
            }
        }
    }

    let custom_path = settings.youtube_cookies_path.trim();
    if !custom_path.is_empty() {
        let p = PathBuf::from(custom_path);
        if p.is_file() && std::fs::metadata(&p).map(|m| m.len() > 20).unwrap_or(false) {
            return (Some(p), None);
        }
    }

    let synced = data_dir.join("youtube_cookies.txt");
    if synced.is_file() && std::fs::metadata(&synced).map(|m| m.len() > 20).unwrap_or(false) {
        return (Some(synced), None);
    }

    (None, None)
}

fn has_firefox_profile() -> bool {
    #[cfg(target_os = "windows")]
    {
        if let Some(appdata) = std::env::var_os("APPDATA") {
            let profiles = PathBuf::from(appdata).join("Mozilla").join("Firefox").join("Profiles");
            if profiles.is_dir() {
                return true;
            }
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        if let Some(home) = dirs::home_dir() {
            if home.join(".mozilla").join("firefox").is_dir()
                || home
                    .join("Library")
                    .join("Application Support")
                    .join("Firefox")
                    .join("Profiles")
                    .is_dir()
            {
                return true;
            }
        }
    }
    false
}

fn parse_opt_u64(raw: &str) -> Option<u64> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("na")
        || trimmed.eq_ignore_ascii_case("none")
    {
        return None;
    }
    trimmed
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite() && *v >= 0.0)
        .map(|v| v as u64)
}

fn build_output_template(preferred_name: &str) -> String {
    let trimmed = preferred_name.trim();
    let is_placeholder = trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("download")
        || trimmed.starts_with("YouTube_");
    if is_placeholder {
        return "%(title).80s [%(id)s].%(ext)s".to_string();
    }

    let stem = trimmed
        .strip_suffix(".mp4")
        .or_else(|| trimmed.strip_suffix(".MP4"))
        .or_else(|| trimmed.strip_suffix(".m4a"))
        .or_else(|| trimmed.strip_suffix(".M4A"))
        .or_else(|| trimmed.strip_suffix(".webm"))
        .or_else(|| trimmed.strip_suffix(".WEBM"))
        .or_else(|| trimmed.strip_suffix(".mkv"))
        .unwrap_or(trimmed);

    let clean = sanitize_filename(stem).replace('%', "%%");
    if clean.is_empty() {
        "%(title).80s [%(id)s].%(ext)s".to_string()
    } else {
        format!("{clean} [%(id)s].%(ext)s")
    }
}

fn normalize_error_text(lines: &[String]) -> String {
    lines
        .join("\n")
        .replace(['\u{2018}', '\u{2019}', '\u{2032}'], "'")
        .to_ascii_lowercase()
}

fn is_bot_gate_stderr(stderr_lines: &[String]) -> bool {
    let low = normalize_error_text(stderr_lines);
    low.contains("sign in to confirm")
        || low.contains("not a bot")
        || low.contains("no title found in player responses")
        || low.contains("login_required")
}

fn is_recoverable_format_stderr(stderr_lines: &[String]) -> bool {
    let low = normalize_error_text(stderr_lines);
    low.contains("requested format is not available")
        || low.contains("only images are available")
        || low.contains("sabr")
}

pub fn friendly_ytdlp_error(stderr_lines: &[String], code: Option<i32>) -> String {
    let low = normalize_error_text(stderr_lines);

    if is_bot_gate_stderr(stderr_lines) {
        return "YouTube 检测到当前代理节点 IP 触发了人机验证（Sign in to confirm you're not a bot）。解决方案（任选其一）：① 装 PikRush 独立扩展或脚本猫（自动携带完整登录 Cookie）；② 在「引擎设置」导入 YouTube cookies.txt；③ 在代理软件切换干净节点后点重试".to_string();
    }
    if low.contains("private video") {
        return "该 YouTube 视频为私享视频，无法直接下载".to_string();
    }
    if low.contains("video unavailable") || low.contains("not available in your country") {
        return "该 YouTube 视频不可用或有地区限制，请检查代理节点地区后重试".to_string();
    }
    if low.contains("unable to download webpage")
        || low.contains("connectionerror")
        || low.contains("timed out")
        || low.contains("proxyerror")
    {
        return "无法连接 YouTube：请确认系统代理已开启，或在设置中填写代理地址（如 http://127.0.0.1:7890）".to_string();
    }

    if let Some(err_line) = stderr_lines
        .iter()
        .rev()
        .find(|l| l.contains("ERROR:"))
    {
        let clean = err_line
            .split_once("ERROR:")
            .map(|(_, rest)| rest.trim())
            .unwrap_or(err_line.trim());
        return format!("YouTube 下载失败: {clean}");
    }

    format!(
        "yt-dlp 退出异常 (code={:?}){}",
        code,
        stderr_lines
            .last()
            .map(|l| format!(": {}", l.trim()))
            .unwrap_or_default()
    )
}

/// Reads a single `\n`-delimited line as raw bytes and decodes via `from_utf8_lossy`.
/// Never fails with `InvalidData` on Windows CP936/GBK characters (like Chinese paths or curly apostrophes `’`)!
async fn read_lossy_line<R: AsyncBufReadExt + Unpin>(
    reader: &mut R,
    buf: &mut Vec<u8>,
) -> std::io::Result<Option<String>> {
    buf.clear();
    let n = reader.read_until(b'\n', buf).await?;
    if n == 0 {
        return Ok(None);
    }
    while matches!(buf.last(), Some(b'\n' | b'\r')) {
        buf.pop();
    }
    Ok(Some(String::from_utf8_lossy(buf).into_owned()))
}

enum YtDlpAttemptOutcome {
    Completed { final_path: Option<PathBuf> },
    Paused,
    Failed { code: Option<i32>, stderr_lines: Vec<String> },
}

enum ResolveAttemptOutcome {
    Resolved(ResolvedYtDlpMedia),
    NotJsonFallback,
    Paused,
    Failed { code: Option<i32>, stderr_lines: Vec<String> },
}

enum ResolvePipelineOutcome {
    Resolved(ResolvedYtDlpMedia),
    NotJsonFallback,
    Paused,
    FatalError(String),
}

#[derive(Debug, Clone)]
struct YtDlpStrategy {
    cookies_file: Option<PathBuf>,
    cookies_from_browser: Option<String>,
    player_clients: Option<String>,
    remote_ejs: bool,
}

fn is_ejs_challenge_stderr(stderr_lines: &[String]) -> bool {
    let low = normalize_error_text(stderr_lines);
    low.contains("ejs")
        || low.contains("challenge")
        || low.contains("signature extraction failed")
        || low.contains("n challenge")
        || low.contains("no video formats found")
        || low.contains("remote-components")
}

fn is_direct_https_stream(stream: &ResolvedStream) -> bool {
    let proto = stream.protocol.to_ascii_lowercase();
    let url_low = stream.url.to_ascii_lowercase();
    (proto.is_empty() || proto == "https" || proto == "http")
        && (url_low.starts_with("https://") || url_low.starts_with("http://"))
        && !url_low.contains(".m3u8")
}

fn parse_stream_json(v: &serde_json::Value) -> Option<ResolvedStream> {
    let url = v.get("url")?.as_str()?.trim().to_string();
    if url.is_empty() {
        return None;
    }
    let ext = v
        .get("ext")
        .and_then(|e| e.as_str())
        .unwrap_or("mp4")
        .trim()
        .to_ascii_lowercase();
    let filesize = v
        .get("filesize")
        .and_then(|n| n.as_u64())
        .filter(|&n| n > 0)
        .or_else(|| {
            v.get("filesize_approx")
                .and_then(|n| n.as_u64())
                .filter(|&n| n > 0)
        });
    let protocol = v
        .get("protocol")
        .and_then(|p| p.as_str())
        .unwrap_or("https")
        .trim()
        .to_string();
    let mut http_headers = HashMap::new();
    if let Some(obj) = v.get("http_headers").and_then(|h| h.as_object()) {
        for (k, val) in obj {
            if let Some(s) = val.as_str() {
                if !k.trim().is_empty() && !s.trim().is_empty() {
                    http_headers.insert(k.clone(), s.to_string());
                }
            }
        }
    }
    Some(ResolvedStream {
        url,
        ext,
        filesize,
        protocol,
        http_headers,
    })
}

fn parse_ytdlp_json(raw_stdout: &str, fallback_id: &str) -> Option<ResolvedYtDlpMedia> {
    // yt-dlp -J prints a single JSON object (possibly preceded/followed by blank lines)
    let json_slice = raw_stdout
        .lines()
        .rev()
        .find(|line| line.trim_start().starts_with('{'))?;
    let val: serde_json::Value = serde_json::from_str(json_slice.trim()).ok()?;
    let id = val
        .get("id")
        .and_then(|s| s.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback_id)
        .to_string();
    let title = val
        .get("title")
        .and_then(|s| s.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("YouTube Video")
        .to_string();

    let mut streams = Vec::new();
    if let Some(arr) = val.get("requested_formats").and_then(|f| f.as_array()) {
        for item in arr {
            if let Some(s) = parse_stream_json(item) {
                streams.push(s);
            }
        }
    } else if let Some(single) = parse_stream_json(&val) {
        streams.push(single);
    }

    if streams.is_empty() {
        return None;
    }

    Some(ResolvedYtDlpMedia {
        id,
        title,
        streams,
        resolved_at: Instant::now(),
    })
}

fn append_common_ytdlp_strategy_args(
    args: &mut Vec<String>,
    toolchain: &YtDlpToolchain,
    settings: &EngineSettings,
    strategy: &YtDlpStrategy,
) {
    if let Some((ref runtime_name, ref runtime_path)) = toolchain.js_runtime {
        args.push("--js-runtimes".into());
        args.push(format!("{runtime_name}:{}", runtime_path.to_string_lossy()));
        if strategy.remote_ejs {
            args.push("--remote-components".into());
            args.push("ejs:github".into());
        }
    }

    // Always skip 100+ translated subtitle tracks to speed up YouTube API extraction.
    let extractor_arg = match strategy.player_clients {
        Some(ref clients) => format!("youtube:player_client={clients};skip=translated_subs"),
        None => "youtube:skip=translated_subs".to_string(),
    };
    args.push("--extractor-args".into());
    args.push(extractor_arg);

    if let Some(ref cookie_path) = strategy.cookies_file {
        args.push("--cookies".into());
        args.push(cookie_path.to_string_lossy().to_string());
    } else if let Some(ref browser) = strategy.cookies_from_browser {
        args.push("--cookies-from-browser".into());
        args.push(browser.clone());
    }

    if !settings.bt_proxy_url.trim().is_empty() {
        args.push("--proxy".into());
        args.push(settings.bt_proxy_url.trim().to_string());
    }
}

#[allow(clippy::too_many_arguments)]
async fn resolve_ytdlp_attempt(
    toolchain: &YtDlpToolchain,
    canonical_url: &str,
    video_id: &str,
    save_dir: &Path,
    quality: Option<&str>,
    settings: &EngineSettings,
    ytdlp_cache_dir: &Path,
    strategy: &YtDlpStrategy,
    cancel_rx: &mut watch::Receiver<bool>,
) -> Result<ResolveAttemptOutcome> {
    let mut args: Vec<String> = vec![
        "--ignore-config".into(),
        "--no-update".into(),
        "--force-ipv4".into(),
        "--encoding".into(),
        "utf-8".into(),
        "--no-playlist".into(),
        "--skip-download".into(),
        "--dump-single-json".into(),
        "--socket-timeout".into(),
        "12".into(),
        "--retries".into(),
        "2".into(),
        "--cache-dir".into(),
        ytdlp_cache_dir.to_string_lossy().to_string(),
        "-P".into(),
        format!("home:{}", save_dir.to_string_lossy()),
        "-f".into(),
        build_format_selector(quality, toolchain.ffmpeg.is_some()),
    ];

    append_common_ytdlp_strategy_args(&mut args, toolchain, settings, strategy);

    args.push("--".into());
    args.push(canonical_url.to_string());

    let mut cmd = Command::new(&toolchain.ytdlp);
    cmd.args(&args)
        .env("PYTHONUTF8", "1")
        .env("PYTHONIOENCODING", "utf-8")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .stdin(Stdio::null())
        .kill_on_drop(true);

    if !settings.bt_proxy_url.trim().is_empty() {
        let p = settings.bt_proxy_url.trim();
        cmd.env("HTTP_PROXY", p).env("HTTPS_PROXY", p);
    }

    #[cfg(target_os = "windows")]
    {
        cmd.creation_flags(0x0800_0000);
    }

    let mut child = cmd
        .spawn()
        .with_context(|| format!("无法启动 yt-dlp ({})", toolchain.ytdlp.display()))?;

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| anyhow!("无法读取 yt-dlp 标准输出"))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| anyhow!("无法读取 yt-dlp 错误输出"))?;

    let stdout_handle = tokio::spawn(async move {
        let mut reader = BufReader::new(stdout);
        let mut buf = Vec::with_capacity(4096);
        let mut out = String::new();
        while let Ok(Some(line)) = read_lossy_line(&mut reader, &mut buf).await {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(&line);
        }
        out
    });

    let stderr_handle = tokio::spawn(async move {
        let mut reader = BufReader::new(stderr);
        let mut buf = Vec::with_capacity(512);
        let mut collected = Vec::new();
        while let Ok(Some(line)) = read_lossy_line(&mut reader, &mut buf).await {
            let trimmed = line.trim().to_string();
            if !trimmed.is_empty() {
                if collected.len() >= 100 {
                    collected.remove(0);
                }
                collected.push(trimmed);
            }
        }
        collected
    });

    let status = tokio::select! {
        _ = cancel_rx.changed() => {
            if *cancel_rx.borrow() {
                let _ = child.kill().await;
                let _ = child.wait().await;
                return Ok(ResolveAttemptOutcome::Paused);
            }
            child.wait().await?
        }
        res = child.wait() => res?,
    };

    let raw_stdout = stdout_handle.await.unwrap_or_default();
    let stderr_lines = stderr_handle.await.unwrap_or_default();

    if status.success() {
        if let Some(media) = parse_ytdlp_json(&raw_stdout, video_id) {
            Ok(ResolveAttemptOutcome::Resolved(media))
        } else {
            Ok(ResolveAttemptOutcome::NotJsonFallback)
        }
    } else {
        Ok(ResolveAttemptOutcome::Failed {
            code: status.code(),
            stderr_lines,
        })
    }
}

#[allow(clippy::too_many_arguments)]
async fn resolve_ytdlp_with_recovery<F>(
    toolchain: &YtDlpToolchain,
    canonical_url: &str,
    video_id: &str,
    save_dir: &Path,
    quality: Option<&str>,
    settings: &EngineSettings,
    ytdlp_cache_dir: &Path,
    cookies_file: Option<PathBuf>,
    explicit_browser: Option<String>,
    browser_pref: &str,
    cancel_rx: &mut watch::Receiver<bool>,
    on_status: &F,
) -> Result<ResolvePipelineOutcome>
where
    F: Fn(&str),
{
    let primary = YtDlpStrategy {
        cookies_file: cookies_file.clone(),
        cookies_from_browser: if cookies_file.is_none() {
            explicit_browser.clone()
        } else {
            None
        },
        player_clients: None,
        remote_ejs: false,
    };

    let mut last_failure: Option<(Option<i32>, Vec<String>)>;

    match resolve_ytdlp_attempt(
        toolchain,
        canonical_url,
        video_id,
        save_dir,
        quality,
        settings,
        ytdlp_cache_dir,
        &primary,
        cancel_rx,
    )
    .await?
    {
        ResolveAttemptOutcome::Resolved(media) => return Ok(ResolvePipelineOutcome::Resolved(media)),
        ResolveAttemptOutcome::NotJsonFallback => return Ok(ResolvePipelineOutcome::NotJsonFallback),
        ResolveAttemptOutcome::Paused => return Ok(ResolvePipelineOutcome::Paused),
        ResolveAttemptOutcome::Failed { code, stderr_lines } => {
            let bot_gated = is_bot_gate_stderr(&stderr_lines);
            let format_err = is_recoverable_format_stderr(&stderr_lines);
            let ejs_err = is_ejs_challenge_stderr(&stderr_lines);
            last_failure = Some((code, stderr_lines));

            if bot_gated || format_err || ejs_err {
                let stage2 = if ejs_err && !bot_gated {
                    on_status("正在同步最新 YouTube 解码脚本重试...");
                    YtDlpStrategy {
                        cookies_file: primary.cookies_file.clone(),
                        cookies_from_browser: primary.cookies_from_browser.clone(),
                        player_clients: None,
                        remote_ejs: true,
                    }
                } else if primary.cookies_file.is_some() || primary.cookies_from_browser.is_some() {
                    on_status("Cookie 校验异常，正在切换免登录高清线路重试...");
                    YtDlpStrategy {
                        cookies_file: None,
                        cookies_from_browser: None,
                        player_clients: Some("android_vr,tv_simply,web".to_string()),
                        remote_ejs: true,
                    }
                } else {
                    on_status("当前节点触发风控，正在自动切换抗验证解析线路...");
                    YtDlpStrategy {
                        cookies_file: None,
                        cookies_from_browser: None,
                        player_clients: Some("android_vr,tv_simply,ios".to_string()),
                        remote_ejs: true,
                    }
                };

                match resolve_ytdlp_attempt(
                    toolchain,
                    canonical_url,
                    video_id,
                    save_dir,
                    quality,
                    settings,
                    ytdlp_cache_dir,
                    &stage2,
                    cancel_rx,
                )
                .await?
                {
                    ResolveAttemptOutcome::Resolved(media) => {
                        return Ok(ResolvePipelineOutcome::Resolved(media));
                    }
                    ResolveAttemptOutcome::NotJsonFallback => {
                        return Ok(ResolvePipelineOutcome::NotJsonFallback);
                    }
                    ResolveAttemptOutcome::Paused => return Ok(ResolvePipelineOutcome::Paused),
                    ResolveAttemptOutcome::Failed { code, stderr_lines } => {
                        if !last_failure
                            .as_ref()
                            .map(|(_, l)| is_bot_gate_stderr(l))
                            .unwrap_or(false)
                            || is_bot_gate_stderr(&stderr_lines)
                        {
                            last_failure = Some((code, stderr_lines));
                        }
                    }
                }
            }

            if bot_gated
                && browser_pref == "auto"
                && primary.cookies_file.is_none()
                && has_firefox_profile()
            {
                on_status("正在尝试自动读取本机 Firefox 登录态解锁 YouTube...");
                let stage3 = YtDlpStrategy {
                    cookies_file: None,
                    cookies_from_browser: Some("firefox".to_string()),
                    player_clients: None,
                    remote_ejs: true,
                };
                match resolve_ytdlp_attempt(
                    toolchain,
                    canonical_url,
                    video_id,
                    save_dir,
                    quality,
                    settings,
                    ytdlp_cache_dir,
                    &stage3,
                    cancel_rx,
                )
                .await?
                {
                    ResolveAttemptOutcome::Resolved(media) => {
                        return Ok(ResolvePipelineOutcome::Resolved(media));
                    }
                    ResolveAttemptOutcome::NotJsonFallback => {
                        return Ok(ResolvePipelineOutcome::NotJsonFallback);
                    }
                    ResolveAttemptOutcome::Paused => return Ok(ResolvePipelineOutcome::Paused),
                    ResolveAttemptOutcome::Failed { .. } => {}
                }
            }
        }
    }

    let (code, stderr_lines) = last_failure.unwrap_or((None, Vec::new()));
    Ok(ResolvePipelineOutcome::FatalError(friendly_ytdlp_error(
        &stderr_lines,
        code,
    )))
}

/// Resolves YouTube stream URLs with 10-minute memory caching AND in-flight deduplication
/// (so hover pre-warming and clicking Download share one single `yt-dlp -J` invocation!).
#[allow(clippy::too_many_arguments)]
async fn resolve_ytdlp_cached<F>(
    toolchain: &YtDlpToolchain,
    canonical_url: &str,
    video_id: &str,
    save_dir: &Path,
    quality: Option<&str>,
    settings: &EngineSettings,
    ytdlp_cache_dir: &Path,
    cookies_file: Option<PathBuf>,
    explicit_browser: Option<String>,
    browser_pref: &str,
    cancel_rx: &mut watch::Receiver<bool>,
    on_status: &F,
) -> Result<ResolvePipelineOutcome>
where
    F: Fn(&str),
{
    let qkey = normalize_quality_key(quality);
    let cache_key: ResolveCacheKey = (video_id.to_string(), qkey, toolchain.ffmpeg.is_some());

    if let Some(hit) = get_cached_resolution(&cache_key).await {
        info!(video_id, "YouTube stream resolve cache hit (0ms)");
        return Ok(ResolvePipelineOutcome::Resolved(hit));
    }

    // Atomically join an already in-flight resolve (e.g. hover prewarm) OR claim ownership as leader!
    let leader_tx = loop {
        enum JoinOrLead {
            Join(watch::Receiver<Option<InflightResult>>),
            Lead(watch::Sender<Option<InflightResult>>),
        }

        let decision = {
            let map = INFLIGHT_RESOLVES.get_or_init(|| Mutex::new(HashMap::new()));
            let mut guard = map.lock().await;
            if let Some(rx) = guard.get(&cache_key) {
                JoinOrLead::Join(rx.clone())
            } else {
                let (tx, rx) = watch::channel(None);
                guard.insert(cache_key.clone(), rx);
                JoinOrLead::Lead(tx)
            }
        };

        match decision {
            JoinOrLead::Lead(tx) => break tx,
            JoinOrLead::Join(mut rx) => {
                on_status("正在复用后台预解析结果...");
                loop {
                    if let Some(res) = rx.borrow().clone() {
                        return match res {
                            Ok(Some(media)) => Ok(ResolvePipelineOutcome::Resolved(media)),
                            Ok(None) => Ok(ResolvePipelineOutcome::NotJsonFallback),
                            Err(msg) => Ok(ResolvePipelineOutcome::FatalError(msg)),
                        };
                    }
                    tokio::select! {
                        _ = cancel_rx.changed() => {
                            if *cancel_rx.borrow() {
                                return Ok(ResolvePipelineOutcome::Paused);
                            }
                        }
                        changed = rx.changed() => {
                            if changed.is_err() {
                                break;
                            }
                        }
                    }
                }
                if let Some(hit) = get_cached_resolution(&cache_key).await {
                    return Ok(ResolvePipelineOutcome::Resolved(hit));
                }
                // Leader was cancelled/timed out without resolving; loop once to take ownership cleanly.
            }
        }
    };

    struct InflightGuard(Option<ResolveCacheKey>);
    impl Drop for InflightGuard {
        fn drop(&mut self) {
            if let Some(key) = self.0.take() {
                if let Some(map) = INFLIGHT_RESOLVES.get() {
                    if let Ok(mut guard) = map.try_lock() {
                        guard.remove(&key);
                    } else {
                        tokio::spawn(async move {
                            if let Some(map) = INFLIGHT_RESOLVES.get() {
                                map.lock().await.remove(&key);
                            }
                        });
                    }
                }
            }
        }
    }
    let _inflight_guard = InflightGuard(Some(cache_key.clone()));

    let res = resolve_ytdlp_with_recovery(
        toolchain,
        canonical_url,
        video_id,
        save_dir,
        quality,
        settings,
        ytdlp_cache_dir,
        cookies_file,
        explicit_browser,
        browser_pref,
        cancel_rx,
        on_status,
    )
    .await;

    match &res {
        Ok(ResolvePipelineOutcome::Resolved(media)) => {
            put_cached_resolution(cache_key.clone(), media.clone()).await;
            let _ = leader_tx.send(Some(Ok(Some(media.clone()))));
        }
        Ok(ResolvePipelineOutcome::NotJsonFallback) => {
            let _ = leader_tx.send(Some(Ok(None)));
        }
        Ok(ResolvePipelineOutcome::FatalError(msg)) => {
            let _ = leader_tx.send(Some(Err(msg.clone())));
        }
        Ok(ResolvePipelineOutcome::Paused) | Err(_) => {
            // Don't cache cancellations or spawn errors; dropping leader_tx wakes any waiters
        }
    }

    res
}

/// Lightweight background pre-warm triggered when the user hovers the YouTube download button.
/// Only runs if `yt-dlp` is already installed locally (never triggers background tool downloads).
pub async fn prewarm_youtube_stream(
    url: String,
    quality: Option<String>,
    headers: HashMap<String, String>,
    settings: EngineSettings,
    data_dir: PathBuf,
    bundled_hint: Option<PathBuf>,
) -> bool {
    let Some(canonical_url) = canonicalize_youtube_url(&url) else {
        return false;
    };
    let Some(video_id) = extract_youtube_video_id(&canonical_url) else {
        return false;
    };

    let Some(ytdlp) = find_ytdlp_fast_binary(bundled_hint.as_deref(), &data_dir)
        .or_else(|| find_binary("yt-dlp", bundled_hint.as_deref(), &data_dir))
    else {
        return false;
    };

    let ffmpeg = find_binary("ffmpeg", bundled_hint.as_deref(), &data_dir);
    let js_runtime = find_binary("deno", bundled_hint.as_deref(), &data_dir)
        .map(|p| ("deno".to_string(), p))
        .or_else(|| {
            find_binary("node", bundled_hint.as_deref(), &data_dir)
                .map(|p| ("node".to_string(), p))
        });
    let toolchain = YtDlpToolchain {
        ytdlp,
        ffmpeg,
        js_runtime,
    };

    let qkey = normalize_quality_key(quality.as_deref());
    let cache_key: ResolveCacheKey = (video_id.clone(), qkey, toolchain.ffmpeg.is_some());
    if get_cached_resolution(&cache_key).await.is_some() {
        return true;
    }

    // Bound background auto-prewarms to at most 2 concurrent yt-dlp invocations so rapid
    // Shorts/watch tab switching never saturates CPU or proxy connections.
    let sem = PREWARM_SEMAPHORE.get_or_init(|| Semaphore::new(2));
    let Ok(_prewarm_permit) = sem.try_acquire() else {
        return false;
    };

    let ytdlp_cache_dir = data_dir.join("ytdlp-cache");
    let _ = tokio::fs::create_dir_all(&ytdlp_cache_dir).await;

    let cache_dir = settings.cache_dir.trim();
    let cookie_tmp_dir = if !cache_dir.is_empty() {
        PathBuf::from(cache_dir)
    } else {
        data_dir.join("tmp")
    };
    let (cookies_file, _cookie_guard) =
        resolve_youtube_cookies_file(&headers, &settings, &data_dir, &cookie_tmp_dir);

    let browser_pref = settings.youtube_cookies_browser.trim().to_ascii_lowercase();
    let explicit_browser = match browser_pref.as_str() {
        "firefox" | "edge" | "chrome" | "brave" | "chromium" => Some(browser_pref.clone()),
        _ => None,
    };

    let save_dir = PathBuf::from(&settings.download_dir);
    let (_cancel_tx, mut cancel_rx) = watch::channel(false);

    let fut = resolve_ytdlp_cached(
        &toolchain,
        &canonical_url,
        &video_id,
        &save_dir,
        quality.as_deref(),
        &settings,
        &ytdlp_cache_dir,
        cookies_file,
        explicit_browser,
        &browser_pref,
        &mut cancel_rx,
        &|_| {},
    );

    matches!(
        tokio::time::timeout(Duration::from_secs(30), fut).await,
        Ok(Ok(ResolvePipelineOutcome::Resolved(_)))
    )
}

fn load_track_checkpoint(meta_path: &Path, part_path: &Path, expected_total: u64) -> Option<Vec<SegmentState>> {
    if expected_total == 0 || !meta_path.is_file() || !part_path.is_file() {
        return None;
    }
    let part_len = std::fs::metadata(part_path).ok()?.len();
    if part_len != expected_total {
        return None;
    }
    let raw = std::fs::read_to_string(meta_path).ok()?;
    let cp: YtTrackCheckpoint = serde_json::from_str(&raw).ok()?;
    if cp.total_bytes != expected_total || cp.segments.is_empty() {
        return None;
    }
    Some(cp.segments)
}

fn save_track_checkpoint(meta_path: &Path, total_bytes: u64, progress: &LiveSegmentProgress) {
    let segs = progress.snapshot_segments();
    if segs.is_empty() || total_bytes == 0 {
        return;
    }
    let cp = YtTrackCheckpoint {
        total_bytes,
        segments: segs,
    };
    if let Ok(json) = serde_json::to_string(&cp) {
        let _ = std::fs::write(meta_path, json);
    }
}

fn build_final_stem(preferred_name: &str, resolved_title: &str) -> String {
    let trimmed = preferred_name.trim();
    let is_placeholder = trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("download")
        || trimmed.starts_with("YouTube_");

    let raw_stem = if !is_placeholder {
        trimmed
            .strip_suffix(".mp4")
            .or_else(|| trimmed.strip_suffix(".MP4"))
            .or_else(|| trimmed.strip_suffix(".m4a"))
            .or_else(|| trimmed.strip_suffix(".M4A"))
            .or_else(|| trimmed.strip_suffix(".webm"))
            .or_else(|| trimmed.strip_suffix(".WEBM"))
            .or_else(|| trimmed.strip_suffix(".mkv"))
            .unwrap_or(trimmed)
    } else {
        resolved_title
    };

    let clean = sanitize_filename(raw_stem);
    let truncated: String = clean.chars().take(80).collect();
    let final_stem = truncated.trim().to_string();
    if final_stem.is_empty() {
        "YouTube Video".to_string()
    } else {
        final_stem
    }
}

async fn try_ffmpeg_extract_m4a(input: &Path, output: &Path, ffmpeg_bin: Option<&Path>) -> bool {
    let mut cmd = match ffmpeg_bin {
        Some(p) => Command::new(p),
        None => Command::new("ffmpeg"),
    };
    #[cfg(target_os = "windows")]
    {
        cmd.creation_flags(0x0800_0000);
    }
    let status = cmd
        .args(["-y", "-v", "error", "-i"])
        .arg(input)
        .args(["-vn", "-c:a", "aac", "-b:a", "192k", "-movflags", "+faststart"])
        .arg(output)
        .status()
        .await;
    matches!(status, Ok(s) if s.success())
}

async fn resolve_direct_stream_meta(
    client: &Client,
    stream: &ResolvedStream,
) -> Result<(String, u64, bool, HashMap<String, String>)> {
    // Zero-RTT fast path for YouTube `googlevideo.com/videoplayback`:
    // yt-dlp already extracted exact `filesize` (from `clen=`) and googlevideo always supports Range 206,
    // so skipping the extra probe RTT launches all parallel TCP download sockets in 0ms!
    if is_youtube_googlevideo_url(&stream.url) {
        if let Some(len) = stream.filesize.filter(|&n| n > 0) {
            return Ok((stream.url.clone(), len, true, stream.http_headers.clone()));
        }
    }
    let probe = probe_http_target(client, &stream.url, None, &stream.http_headers).await?;
    let total = if probe.total_bytes > 0 {
        probe.total_bytes
    } else {
        stream.filesize.unwrap_or(0)
    };
    Ok((
        probe.final_url,
        total,
        probe.supports_range,
        probe.effective_headers,
    ))
}

/// PikRush Multi-TCP Rust Parallel YouTube Downloader!
/// Downloads `yt-dlp`-resolved YouTube Video + Audio streams concurrently using PikRush's
/// multi-TCP HTTP/1.1 Range engine with an 8 MiB per-request burst cap (staying under
/// YouTube's 10 MiB throttle cliff), HTTP/1.1 Keep-Alive socket reuse across sub-ranges,
/// decoupled double-buffered disk writes, Dynamic Work Stealing, Slow-Socket Rotation,
/// pause/resume checkpoints, and lossless `ffmpeg` muxing.
#[allow(clippy::too_many_arguments)]
async fn download_resolved_youtube_parallel<F>(
    media: &ResolvedYtDlpMedia,
    toolchain: &YtDlpToolchain,
    save_dir: &Path,
    preferred_name: &str,
    quality: Option<&str>,
    settings: &EngineSettings,
    progress: &Arc<LiveSegmentProgress>,
    cancel_rx: &mut watch::Receiver<bool>,
    on_status: &F,
) -> Result<YtDlpRunOutcome>
where
    F: Fn(&str),
{
    if media.streams.is_empty() || media.streams.len() > 2 {
        return Err(anyhow!("unsupported resolved stream count: {}", media.streams.len()));
    }
    if !media.streams.iter().all(is_direct_https_stream) {
        return Err(anyhow!("resolved stream is non-direct (HLS/manifest); fallback to yt-dlp"));
    }
    if media.streams.len() == 2 && toolchain.ffmpeg.is_none() {
        return Err(anyhow!("ffmpeg unavailable for parallel A/V mux; fallback to yt-dlp"));
    }

    let custom_proxy = settings.bt_proxy_url.trim();
    let custom_proxy_opt = (!custom_proxy.is_empty()).then_some(custom_proxy);
    let primary_ua = media.streams[0]
        .http_headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("user-agent"))
        .map(|(_, v)| v.as_str())
        .unwrap_or(&settings.user_agent);
    let client = build_raw_parallel_client(primary_ua, custom_proxy_opt)?;

    let cache_dir = settings.cache_dir.trim();
    let work_dir = if !cache_dir.is_empty() {
        PathBuf::from(cache_dir)
    } else {
        save_dir.to_path_buf()
    };
    tokio::fs::create_dir_all(&work_dir).await?;

    let qkey = normalize_quality_key(quality);
    let safe_id = sanitize_filename(&media.id);
    let stem_key = format!(".pikrush_yt_{safe_id}_{qkey}");
    let limiter = Arc::new(RateLimiter::new(settings.max_download_speed_bps));
    let video_threads = settings.http_threads.clamp(4, 32);

    if media.streams.len() == 2 {
        let v_stream = &media.streams[0];
        let a_stream = &media.streams[1];

        on_status(&format!(
            "已解析真实高清流，正在建立 {} 线程极速连接...",
            video_threads
        ));
        let (v_meta_res, a_meta_res) = tokio::join!(
            resolve_direct_stream_meta(&client, v_stream),
            resolve_direct_stream_meta(&client, a_stream),
        );
        let (v_final_url, v_total, v_supports_range, v_effective_headers) =
            v_meta_res.context("视频流探测失败")?;
        let (a_final_url, a_total, a_supports_range, a_effective_headers) =
            a_meta_res.context("音频流探测失败")?;

        if v_total == 0 || a_total == 0 {
            return Err(anyhow!("YouTube stream length unknown; fallback to yt-dlp"));
        }
        if v_total >= 512 * 1024 && !v_supports_range {
            return Err(anyhow!("YouTube video stream does not support Range 206"));
        }

        let v_ext = if v_stream.ext.is_empty() { "mp4" } else { &v_stream.ext };
        let a_ext = if a_stream.ext.is_empty() { "m4a" } else { &a_stream.ext };

        let v_part = work_dir.join(format!("{stem_key}.v.{v_ext}.part"));
        let v_done = work_dir.join(format!("{stem_key}.v.{v_ext}"));
        let v_meta = work_dir.join(format!("{stem_key}.v.seg.json"));

        let a_part = work_dir.join(format!("{stem_key}.a.{a_ext}.part"));
        let a_done = work_dir.join(format!("{stem_key}.a.{a_ext}"));
        let a_meta = work_dir.join(format!("{stem_key}.a.seg.json"));

        let v_already_done = tokio::fs::metadata(&v_done)
            .await
            .map(|m| m.len() == v_total)
            .unwrap_or(false);
        let a_already_done = tokio::fs::metadata(&a_done)
            .await
            .map(|m| m.len() == a_total)
            .unwrap_or(false);

        let v_segs = if v_already_done {
            vec![SegmentState {
                id: 0,
                start: 0,
                end: v_total - 1,
                downloaded: v_total,
                completed: true,
            }]
        } else {
            load_track_checkpoint(&v_meta, &v_part, v_total)
                .unwrap_or_else(|| build_segments(v_total, video_threads, v_supports_range))
        };
        let a_segs = if a_already_done {
            vec![SegmentState {
                id: 0,
                start: 0,
                end: a_total - 1,
                downloaded: a_total,
                completed: true,
            }]
        } else {
            let a_threads = if a_total >= 4 * 1024 * 1024 && a_supports_range {
                6
            } else if a_total >= 1024 * 1024 && a_supports_range {
                4
            } else {
                1
            };
            load_track_checkpoint(&a_meta, &a_part, a_total)
                .unwrap_or_else(|| build_segments(a_total, a_threads, a_supports_range))
        };

        let v_prog = Arc::new(LiveSegmentProgress::new(v_segs, v_total));
        let a_prog = Arc::new(LiveSegmentProgress::new(a_segs, a_total));

        let combined_total = v_total + a_total;
        progress.override_speed_bps.store(0, Ordering::Relaxed);
        progress.replace_segments(v_prog.snapshot_segments(), combined_total);
        progress.downloaded_bytes.store(
            v_prog.downloaded_bytes.load(Ordering::Relaxed)
                + a_prog.downloaded_bytes.load(Ordering::Relaxed),
            Ordering::Relaxed,
        );
        on_status("");

        // Child cancel token stops sibling track immediately if either track fails or user pauses
        let (child_cancel_tx, child_cancel_rx) = watch::channel(*cancel_rx.borrow());

        let v_client = client.clone();
        let v_url = v_final_url;
        let v_headers = v_effective_headers;
        let v_done_c = v_done.clone();
        let v_part_c = v_part.clone();
        let v_prog_c = v_prog.clone();
        let v_lim = limiter.clone();
        let v_rx = child_cancel_rx.clone();
        let v_tx = child_cancel_tx.clone();
        let v_cache_mb = settings.disk_cache_mb.max(32);

        let a_client = client.clone();
        let a_url = a_final_url;
        let a_headers = a_effective_headers;
        let a_done_c = a_done.clone();
        let a_part_c = a_part.clone();
        let a_prog_c = a_prog.clone();
        let a_lim = limiter.clone();
        let a_rx = child_cancel_rx.clone();
        let a_tx = child_cancel_tx.clone();

        let v_task = async move {
            if v_already_done {
                return Ok(HttpRunOutcome::Completed {
                    file_path: v_done_c,
                    total_bytes: v_total,
                });
            }
            let res = run_http_download_with_chunk_cap(
                v_client,
                v_url,
                v_done_c,
                v_part_c,
                v_total,
                v_supports_range,
                2,
                v_cache_mb,
                v_headers,
                v_prog_c,
                v_lim,
                v_rx,
                Some(YOUTUBE_MAX_RANGE_CHUNK_BYTES),
            )
            .await;
            if res.is_err() {
                let _ = v_tx.send(true);
            }
            res
        };

        let a_task = async move {
            if a_already_done {
                return Ok(HttpRunOutcome::Completed {
                    file_path: a_done_c,
                    total_bytes: a_total,
                });
            }
            let res = run_http_download_with_chunk_cap(
                a_client,
                a_url,
                a_done_c,
                a_part_c,
                a_total,
                a_supports_range,
                2,
                16,
                a_headers,
                a_prog_c,
                a_lim,
                a_rx,
                Some(YOUTUBE_MAX_RANGE_CHUNK_BYTES),
            )
            .await;
            if res.is_err() {
                let _ = a_tx.send(true);
            }
            res
        };

        let both_fut = async move { tokio::join!(v_task, a_task) };
        tokio::pin!(both_fut);

        let mut ticker = tokio::time::interval(Duration::from_millis(250));
        let (v_res, a_res) = loop {
            tokio::select! {
                res = &mut both_fut => break res,
                _ = cancel_rx.changed() => {
                    if *cancel_rx.borrow() {
                        let _ = child_cancel_tx.send(true);
                    }
                }
                _ = ticker.tick() => {
                    let v_dl = v_prog.downloaded_bytes.load(Ordering::Relaxed);
                    let a_dl = a_prog.downloaded_bytes.load(Ordering::Relaxed);
                    progress.downloaded_bytes.store(v_dl + a_dl, Ordering::Relaxed);
                    progress.total_bytes.store(combined_total, Ordering::Relaxed);
                    progress.mirror_segments_from(&v_prog);
                    let live_spd = progress.live_total_speed_bps.load(Ordering::Relaxed);
                    v_prog.live_total_speed_bps.store(live_spd, Ordering::Relaxed);
                }
            }
        };

        // Final telemetry sync
        progress.downloaded_bytes.store(
            v_prog.downloaded_bytes.load(Ordering::Relaxed)
                + a_prog.downloaded_bytes.load(Ordering::Relaxed),
            Ordering::Relaxed,
        );
        progress.mirror_segments_from(&v_prog);

        if *cancel_rx.borrow()
            || matches!(v_res, Ok(HttpRunOutcome::Paused))
            || matches!(a_res, Ok(HttpRunOutcome::Paused))
        {
            if !v_done.is_file() {
                save_track_checkpoint(&v_meta, v_total, &v_prog);
            }
            if !a_done.is_file() {
                save_track_checkpoint(&a_meta, a_total, &a_prog);
            }
            return Ok(YtDlpRunOutcome::Paused);
        }

        v_res.context("视频流并行下载失败")?;
        a_res.context("音频流并行下载失败")?;

        on_status("正在使用 ffmpeg 无损封装音视频...");
        let stem = build_final_stem(preferred_name, &media.title);
        let target_mp4 = ensure_unique_file_path(save_dir, &format!("{stem} [{safe_id}].mp4"));

        let final_out = if try_ffmpeg_merge_av(
            &v_done,
            &a_done,
            &target_mp4,
            toolchain.ffmpeg.as_deref(),
        )
        .await
        {
            target_mp4
        } else {
            let target_mkv = ensure_unique_file_path(save_dir, &format!("{stem} [{safe_id}].mkv"));
            if try_ffmpeg_merge_av(&v_done, &a_done, &target_mkv, toolchain.ffmpeg.as_deref()).await
            {
                let _ = tokio::fs::remove_file(&target_mp4).await;
                target_mkv
            } else {
                let _ = tokio::fs::remove_file(&target_mp4).await;
                let _ = tokio::fs::remove_file(&target_mkv).await;
                return Err(anyhow!("ffmpeg 无损封装失败，回退 yt-dlp 处理"));
            }
        };

        for tmp in [&v_done, &a_done, &v_part, &a_part, &v_meta, &a_meta] {
            let _ = tokio::fs::remove_file(tmp).await;
        }

        let total_bytes = tokio::fs::metadata(&final_out)
            .await
            .map(|m| m.len())
            .unwrap_or(combined_total);
        progress.total_bytes.store(total_bytes, Ordering::Relaxed);
        progress.downloaded_bytes.store(total_bytes, Ordering::Relaxed);

        return Ok(YtDlpRunOutcome::Completed {
            file_path: final_out,
            total_bytes,
        });
    }

    // Single-stream (audio-only or muxed progressive MP4)
    let stream = &media.streams[0];
    on_status("已解析真实流，正在建立多线程极速连接...");
    let (s_final_url, total, s_supports_range, s_effective_headers) =
        resolve_direct_stream_meta(&client, stream)
            .await
            .context("流探测失败")?;
    if total == 0 {
        return Err(anyhow!("YouTube single stream length unknown; fallback to yt-dlp"));
    }

    let raw_ext = if stream.ext.is_empty() {
        if qkey == "audio" { "m4a" } else { "mp4" }
    } else {
        &stream.ext
    };
    let s_part = work_dir.join(format!("{stem_key}.s.{raw_ext}.part"));
    let s_done = work_dir.join(format!("{stem_key}.s.{raw_ext}"));
    let s_meta = work_dir.join(format!("{stem_key}.s.seg.json"));

    let threads = if total >= 2 * 1024 * 1024 && s_supports_range {
        video_threads
    } else if s_supports_range {
        4
    } else {
        1
    };
    let segs = load_track_checkpoint(&s_meta, &s_part, total)
        .unwrap_or_else(|| build_segments(total, threads, s_supports_range));
    let s_prog = Arc::new(LiveSegmentProgress::new(segs, total));

    progress.override_speed_bps.store(0, Ordering::Relaxed);
    progress.replace_segments(s_prog.snapshot_segments(), total);
    progress
        .downloaded_bytes
        .store(s_prog.downloaded_bytes.load(Ordering::Relaxed), Ordering::Relaxed);
    on_status("");

    let dl_fut = run_http_download_with_chunk_cap(
        client,
        s_final_url,
        s_done.clone(),
        s_part.clone(),
        total,
        s_supports_range,
        2,
        settings.disk_cache_mb.max(32),
        s_effective_headers,
        s_prog.clone(),
        limiter,
        cancel_rx.clone(),
        Some(YOUTUBE_MAX_RANGE_CHUNK_BYTES),
    );
    tokio::pin!(dl_fut);

    let mut ticker = tokio::time::interval(Duration::from_millis(250));
    let dl_res = loop {
        tokio::select! {
            r = &mut dl_fut => break r,
            _ = ticker.tick() => {
                progress
                    .downloaded_bytes
                    .store(s_prog.downloaded_bytes.load(Ordering::Relaxed), Ordering::Relaxed);
                progress.total_bytes.store(total, Ordering::Relaxed);
                progress.mirror_segments_from(&s_prog);
                s_prog
                    .live_total_speed_bps
                    .store(progress.live_total_speed_bps.load(Ordering::Relaxed), Ordering::Relaxed);
            }
        }
    };

    if *cancel_rx.borrow() || matches!(dl_res, Ok(HttpRunOutcome::Paused)) {
        if !s_done.is_file() {
            save_track_checkpoint(&s_meta, total, &s_prog);
        }
        return Ok(YtDlpRunOutcome::Paused);
    }
    dl_res.context("流并行下载失败")?;

    let stem = build_final_stem(preferred_name, &media.title);
    let final_out = if qkey == "audio" && raw_ext != "m4a" && toolchain.ffmpeg.is_some() {
        on_status("正在使用 ffmpeg 封装 M4A 音频...");
        let target_m4a = ensure_unique_file_path(save_dir, &format!("{stem} [{safe_id}].m4a"));
        if try_ffmpeg_extract_m4a(&s_done, &target_m4a, toolchain.ffmpeg.as_deref()).await {
            let _ = tokio::fs::remove_file(&s_done).await;
            target_m4a
        } else {
            let fallback_out =
                ensure_unique_file_path(save_dir, &format!("{stem} [{safe_id}].{raw_ext}"));
            crate::http_engine::finalize_temp_file(&s_done, &fallback_out).await?;
            fallback_out
        }
    } else {
        let out_ext = if qkey == "audio" { "m4a" } else { raw_ext };
        let target = ensure_unique_file_path(save_dir, &format!("{stem} [{safe_id}].{out_ext}"));
        crate::http_engine::finalize_temp_file(&s_done, &target).await?;
        target
    };

    for tmp in [&s_part, &s_meta] {
        let _ = tokio::fs::remove_file(tmp).await;
    }

    let final_bytes = tokio::fs::metadata(&final_out)
        .await
        .map(|m| m.len())
        .unwrap_or(total);
    progress.total_bytes.store(final_bytes, Ordering::Relaxed);
    progress.downloaded_bytes.store(final_bytes, Ordering::Relaxed);

    Ok(YtDlpRunOutcome::Completed {
        file_path: final_out,
        total_bytes: final_bytes,
    })
}

#[allow(clippy::too_many_arguments)]
async fn execute_ytdlp_attempt<F>(
    toolchain: &YtDlpToolchain,
    canonical_url: &str,
    save_dir: &Path,
    output_tmpl: &str,
    quality: Option<&str>,
    settings: &EngineSettings,
    ytdlp_cache_dir: &Path,
    strategy: &YtDlpStrategy,
    progress: &Arc<LiveSegmentProgress>,
    cancel_rx: &mut watch::Receiver<bool>,
    on_status: &F,
) -> Result<YtDlpAttemptOutcome>
where
    F: Fn(&str) + Send + Sync + 'static,
{
    let cache_dir = settings.cache_dir.trim();
    let mut args: Vec<String> = vec![
        "--ignore-config".into(),
        "--no-update".into(),
        "--force-ipv4".into(),
        "--encoding".into(),
        "utf-8".into(),
        "--progress".into(),
        "--newline".into(),
        "--no-playlist".into(),
        "--continue".into(),
        "--http-chunk-size".into(),
        "8M".into(),
        "--concurrent-fragments".into(),
        "16".into(),
        "--socket-timeout".into(),
        "15".into(),
        "--retries".into(),
        "3".into(),
        "--fragment-retries".into(),
        "5".into(),
        "--cache-dir".into(),
        ytdlp_cache_dir.to_string_lossy().to_string(),
        "--progress-template".into(),
        "download:PIKRUSH_PROG|%(progress.downloaded_bytes)s|%(progress.total_bytes)s|%(progress.total_bytes_estimate)s|%(progress.speed)s|%(progress.eta)s".into(),
        "--print".into(),
        "after_move:PIKRUSH_FINAL|%(filepath)s".into(),
        "-P".into(),
        format!("home:{}", save_dir.to_string_lossy()),
        "-o".into(),
        output_tmpl.to_string(),
    ];

    if !cache_dir.is_empty() {
        args.push("-P".into());
        args.push(format!("temp:{cache_dir}"));
    }

    args.extend(build_format_args(quality, toolchain.ffmpeg.is_some()));

    if let Some(ref ffmpeg_path) = toolchain.ffmpeg {
        if let Some(parent) = ffmpeg_path.parent() {
            args.push("--ffmpeg-location".into());
            args.push(parent.to_string_lossy().to_string());
        }
    }

    append_common_ytdlp_strategy_args(&mut args, toolchain, settings, strategy);

    if settings.max_download_speed_bps > 0 {
        args.push("--limit-rate".into());
        args.push(settings.max_download_speed_bps.to_string());
    }

    args.push("--".into());
    args.push(canonical_url.to_string());

    info!(
        bin = %toolchain.ytdlp.display(),
        url = %canonical_url,
        quality = ?quality,
        has_ffmpeg = toolchain.ffmpeg.is_some(),
        has_js = toolchain.js_runtime.is_some(),
        has_cookies = strategy.cookies_file.is_some(),
        browser_cookies = ?strategy.cookies_from_browser,
        clients = ?strategy.player_clients,
        remote_ejs = strategy.remote_ejs,
        "Starting yt-dlp native attempt"
    );

    let mut cmd = Command::new(&toolchain.ytdlp);
    cmd.args(&args)
        .env("PYTHONUTF8", "1")
        .env("PYTHONIOENCODING", "utf-8")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .stdin(Stdio::null())
        .kill_on_drop(true);

    if !settings.bt_proxy_url.trim().is_empty() {
        let p = settings.bt_proxy_url.trim();
        cmd.env("HTTP_PROXY", p).env("HTTPS_PROXY", p);
    }

    #[cfg(target_os = "windows")]
    {
        cmd.creation_flags(0x0800_0000);
    }

    let mut child = cmd
        .spawn()
        .with_context(|| format!("无法启动 yt-dlp ({})", toolchain.ytdlp.display()))?;

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| anyhow!("无法读取 yt-dlp 标准输出"))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| anyhow!("无法读取 yt-dlp 错误输出"))?;

    let stderr_handle = tokio::spawn(async move {
        let mut reader = BufReader::new(stderr);
        let mut buf = Vec::with_capacity(512);
        let mut collected = Vec::new();
        while let Ok(Some(line)) = read_lossy_line(&mut reader, &mut buf).await {
            let trimmed = line.trim().to_string();
            if !trimmed.is_empty() {
                if collected.len() >= 100 {
                    collected.remove(0);
                }
                collected.push(trimmed);
            }
        }
        collected
    });

    let mut stdout_reader = BufReader::new(stdout);
    let mut stdout_buf = Vec::with_capacity(512);
    let mut final_path: Option<PathBuf> = None;
    let mut paused = false;
    let mut announced_downloading = false;

    loop {
        tokio::select! {
            _ = cancel_rx.changed() => {
                if *cancel_rx.borrow() {
                    paused = true;
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                    break;
                }
            }
            next = read_lossy_line(&mut stdout_reader, &mut stdout_buf) => {
                match next {
                    Ok(Some(line)) => {
                        let trimmed = line.trim();
                        if let Some(rest) = trimmed.strip_prefix("PIKRUSH_PROG|") {
                            if !announced_downloading {
                                announced_downloading = true;
                                on_status("");
                            }
                            let parts: Vec<&str> = rest.split('|').collect();
                            if parts.len() >= 4 {
                                if let Some(dl) = parse_opt_u64(parts[0]) {
                                    progress.downloaded_bytes.store(dl, Ordering::Relaxed);
                                }
                                let total = parse_opt_u64(parts[1])
                                    .or_else(|| parse_opt_u64(parts[2]));
                                if let Some(tot) = total {
                                    if tot > 0 {
                                        progress.total_bytes.store(tot, Ordering::Relaxed);
                                    }
                                }
                                if let Some(spd) = parse_opt_u64(parts[3]) {
                                    progress.override_speed_bps.store(spd, Ordering::Relaxed);
                                }
                            }
                        } else if let Some(path_str) = trimmed.strip_prefix("PIKRUSH_FINAL|") {
                            let p = path_str.trim();
                            if !p.is_empty() {
                                final_path = Some(PathBuf::from(p));
                            }
                        } else if trimmed.starts_with("[Merger]")
                            || trimmed.starts_with("[Fixup")
                            || trimmed.starts_with("[ExtractAudio]")
                        {
                            progress.override_speed_bps.store(0, Ordering::Relaxed);
                            on_status("正在使用 ffmpeg 无损封装音视频...");
                        }
                    }
                    Ok(None) => break,
                    Err(_) => break,
                }
            }
        }
    }

    if paused {
        progress.override_speed_bps.store(0, Ordering::Relaxed);
        return Ok(YtDlpAttemptOutcome::Paused);
    }

    let status = child.wait().await?;
    let stderr_lines = stderr_handle.await.unwrap_or_default();
    progress.override_speed_bps.store(0, Ordering::Relaxed);

    if status.success() {
        Ok(YtDlpAttemptOutcome::Completed { final_path })
    } else {
        Ok(YtDlpAttemptOutcome::Failed {
            code: status.code(),
            stderr_lines,
        })
    }
}

#[allow(clippy::too_many_arguments)]
pub async fn run_ytdlp_download<F>(
    http_client: Client,
    url: String,
    save_dir: PathBuf,
    preferred_name: String,
    quality: Option<String>,
    headers: HashMap<String, String>,
    settings: EngineSettings,
    data_dir: PathBuf,
    bundled_hint: Option<PathBuf>,
    progress: Arc<LiveSegmentProgress>,
    mut cancel_rx: watch::Receiver<bool>,
    on_status: F,
) -> Result<YtDlpRunOutcome>
where
    F: Fn(&str) + Send + Sync + 'static,
{
    if *cancel_rx.borrow() {
        return Ok(YtDlpRunOutcome::Paused);
    }

    tokio::fs::create_dir_all(&save_dir).await?;
    let cache_dir = settings.cache_dir.trim();
    if !cache_dir.is_empty() {
        tokio::fs::create_dir_all(cache_dir).await.ok();
    }

    let ytdlp_cache_dir = data_dir.join("ytdlp-cache");
    tokio::fs::create_dir_all(&ytdlp_cache_dir).await.ok();

    let toolchain = match ensure_ytdlp_toolchain(
        &http_client,
        &settings,
        &data_dir,
        bundled_hint.as_deref(),
        &progress,
        &mut cancel_rx,
        &on_status,
    )
    .await
    {
        Ok(tc) => tc,
        Err(e) if e.to_string() == "paused" => return Ok(YtDlpRunOutcome::Paused),
        Err(e) => return Err(e),
    };

    if *cancel_rx.borrow() {
        return Ok(YtDlpRunOutcome::Paused);
    }

    on_status("正在极速解析 YouTube 最高画质流...");

    let canonical_url = canonicalize_youtube_url(&url).unwrap_or_else(|| url.clone());
    let video_id = extract_youtube_video_id(&canonical_url).unwrap_or_else(|| "video".into());
    let output_tmpl = build_output_template(&preferred_name);

    let cookie_tmp_dir = if !cache_dir.is_empty() {
        PathBuf::from(cache_dir)
    } else {
        data_dir.join("tmp")
    };
    let (cookies_file, _cookie_guard) =
        resolve_youtube_cookies_file(&headers, &settings, &data_dir, &cookie_tmp_dir);

    let browser_pref = settings.youtube_cookies_browser.trim().to_ascii_lowercase();
    let explicit_browser = match browser_pref.as_str() {
        "firefox" | "edge" | "chrome" | "brave" | "chromium" => Some(browser_pref.clone()),
        _ => None,
    };

    // Fast Path: Resolve exact googlevideo.com Video+Audio stream URLs via cached `yt-dlp -J`,
    // then download them concurrently via PikRush's 16-thread Rust parallel HTTP engine
    // with 8 MiB anti-throttle chunking + dynamic work stealing + lossless ffmpeg merge!
    let qkey = normalize_quality_key(quality.as_deref());
    let cache_key: ResolveCacheKey = (video_id.clone(), qkey, toolchain.ffmpeg.is_some());

    match resolve_ytdlp_cached(
        &toolchain,
        &canonical_url,
        &video_id,
        &save_dir,
        quality.as_deref(),
        &settings,
        &ytdlp_cache_dir,
        cookies_file.clone(),
        explicit_browser.clone(),
        &browser_pref,
        &mut cancel_rx,
        &on_status,
    )
    .await
    {
        Ok(ResolvePipelineOutcome::Resolved(media)) => {
            match download_resolved_youtube_parallel(
                &media,
                &toolchain,
                &save_dir,
                &preferred_name,
                quality.as_deref(),
                &settings,
                &progress,
                &mut cancel_rx,
                &on_status,
            )
            .await
            {
                Ok(outcome) => {
                    if let YtDlpRunOutcome::Completed { ref file_path, .. } = outcome {
                        if settings.download_subtitles || settings.embed_thumbnail {
                            on_status("正在顺带获取字幕与高清封面...");
                            fetch_ytdlp_extras(
                                &toolchain,
                                &canonical_url,
                                file_path,
                                &settings,
                                &ytdlp_cache_dir,
                                cookies_file.as_deref(),
                                explicit_browser.as_deref(),
                            )
                            .await;
                        }
                    }
                    return Ok(outcome);
                }
                Err(e) => {
                    warn!(
                        video_id = %video_id,
                        err = %e,
                        "Parallel Rust YouTube download unavailable; seamlessly falling back to yt-dlp"
                    );
                    invalidate_cached_resolution(&cache_key).await;
                    progress.replace_segments(Vec::new(), 0);
                    progress.downloaded_bytes.store(0, Ordering::Relaxed);
                    on_status("正在切换兼容流媒体引擎继续下载...");
                }
            }
        }
        Ok(ResolvePipelineOutcome::Paused) => return Ok(YtDlpRunOutcome::Paused),
        Ok(ResolvePipelineOutcome::FatalError(friendly)) => return Err(anyhow!(friendly)),
        Ok(ResolvePipelineOutcome::NotJsonFallback) | Err(_) => {
            // Fall through cleanly to native yt-dlp execution
        }
    }

    // Fallback Path: Native yt-dlp download (with --force-ipv4, --http-chunk-size 8M, --concurrent-fragments 16)
    let primary = YtDlpStrategy {
        cookies_file: cookies_file.clone(),
        cookies_from_browser: if cookies_file.is_none() {
            explicit_browser.clone()
        } else {
            None
        },
        player_clients: None,
        remote_ejs: false,
    };

    let mut last_failure: Option<(Option<i32>, Vec<String>)> = None;
    let final_path = match execute_ytdlp_attempt(
        &toolchain,
        &canonical_url,
        &save_dir,
        &output_tmpl,
        quality.as_deref(),
        &settings,
        &ytdlp_cache_dir,
        &primary,
        &progress,
        &mut cancel_rx,
        &on_status,
    )
    .await?
    {
        YtDlpAttemptOutcome::Completed { final_path } => Some(final_path),
        YtDlpAttemptOutcome::Paused => return Ok(YtDlpRunOutcome::Paused),
        YtDlpAttemptOutcome::Failed { code, stderr_lines } => {
            let bot_gated = is_bot_gate_stderr(&stderr_lines);
            let format_err = is_recoverable_format_stderr(&stderr_lines);
            let ejs_err = is_ejs_challenge_stderr(&stderr_lines);
            last_failure = Some((code, stderr_lines));

            let mut recovered_path: Option<Option<PathBuf>> = None;

            if bot_gated || format_err || ejs_err {
                let stage2 = if ejs_err && !bot_gated {
                    on_status("正在同步最新 YouTube 解码脚本重试...");
                    YtDlpStrategy {
                        cookies_file: primary.cookies_file.clone(),
                        cookies_from_browser: primary.cookies_from_browser.clone(),
                        player_clients: None,
                        remote_ejs: true,
                    }
                } else if primary.cookies_file.is_some() || primary.cookies_from_browser.is_some() {
                    on_status("Cookie 校验异常，正在切换免登录高清线路重试...");
                    YtDlpStrategy {
                        cookies_file: None,
                        cookies_from_browser: None,
                        player_clients: Some("android_vr,tv_simply,web".to_string()),
                        remote_ejs: true,
                    }
                } else {
                    on_status("当前节点触发风控，正在自动切换抗验证解析线路...");
                    YtDlpStrategy {
                        cookies_file: None,
                        cookies_from_browser: None,
                        player_clients: Some("android_vr,tv_simply,ios".to_string()),
                        remote_ejs: true,
                    }
                };

                match execute_ytdlp_attempt(
                    &toolchain,
                    &canonical_url,
                    &save_dir,
                    &output_tmpl,
                    quality.as_deref(),
                    &settings,
                    &ytdlp_cache_dir,
                    &stage2,
                    &progress,
                    &mut cancel_rx,
                    &on_status,
                )
                .await?
                {
                    YtDlpAttemptOutcome::Completed { final_path } => {
                        recovered_path = Some(final_path);
                    }
                    YtDlpAttemptOutcome::Paused => return Ok(YtDlpRunOutcome::Paused),
                    YtDlpAttemptOutcome::Failed { code, stderr_lines } => {
                        if !last_failure
                            .as_ref()
                            .map(|(_, l)| is_bot_gate_stderr(l))
                            .unwrap_or(false)
                            || is_bot_gate_stderr(&stderr_lines)
                        {
                            last_failure = Some((code, stderr_lines));
                        }
                    }
                }
            }

            if recovered_path.is_none()
                && bot_gated
                && browser_pref == "auto"
                && primary.cookies_file.is_none()
                && has_firefox_profile()
            {
                on_status("正在尝试自动读取本机 Firefox 登录态解锁 YouTube...");
                let stage3 = YtDlpStrategy {
                    cookies_file: None,
                    cookies_from_browser: Some("firefox".to_string()),
                    player_clients: None,
                    remote_ejs: true,
                };
                match execute_ytdlp_attempt(
                    &toolchain,
                    &canonical_url,
                    &save_dir,
                    &output_tmpl,
                    quality.as_deref(),
                    &settings,
                    &ytdlp_cache_dir,
                    &stage3,
                    &progress,
                    &mut cancel_rx,
                    &on_status,
                )
                .await?
                {
                    YtDlpAttemptOutcome::Completed { final_path } => {
                        recovered_path = Some(final_path);
                    }
                    YtDlpAttemptOutcome::Paused => return Ok(YtDlpRunOutcome::Paused),
                    YtDlpAttemptOutcome::Failed { .. } => {}
                }
            }

            recovered_path
        }
    };

    let Some(final_path) = final_path else {
        let (code, stderr_lines) = last_failure.unwrap_or((None, Vec::new()));
        return Err(anyhow!("{}", friendly_ytdlp_error(&stderr_lines, code)));
    };

    let resolved_path = match final_path {
        Some(p) if p.exists() => p,
        _ => {
            let tag = format!("[{video_id}]");
            let mut candidate: Option<PathBuf> = None;
            if !video_id.is_empty() {
                if let Ok(mut rd) = tokio::fs::read_dir(&save_dir).await {
                    while let Ok(Some(entry)) = rd.next_entry().await {
                        let name = entry.file_name().to_string_lossy().to_string();
                        if name.contains(&tag) && !name.ends_with(".part") {
                            candidate = Some(entry.path());
                            break;
                        }
                    }
                }
            }
            candidate.ok_or_else(|| anyhow!("yt-dlp 完成执行但未找到输出文件"))?
        }
    };

    if settings.download_subtitles || settings.embed_thumbnail {
        on_status("正在顺带获取字幕与高清封面...");
        fetch_ytdlp_extras(
            &toolchain,
            &canonical_url,
            &resolved_path,
            &settings,
            &ytdlp_cache_dir,
            cookies_file.as_deref(),
            explicit_browser.as_deref(),
        )
        .await;
    }

    let total_bytes = tokio::fs::metadata(&resolved_path)
        .await
        .map(|m| m.len())
        .unwrap_or_else(|_| progress.downloaded_bytes.load(Ordering::Relaxed));
    progress.total_bytes.store(total_bytes, Ordering::Relaxed);
    progress.downloaded_bytes.store(total_bytes, Ordering::Relaxed);

    Ok(YtDlpRunOutcome::Completed {
        file_path: resolved_path,
        total_bytes,
    })
}

/// Fetches Chinese/English `.srt` subtitles and/or cover thumbnail alongside a downloaded video
/// using `yt-dlp --skip-download` so the main 32-thread video transfer runs at full line speed.
async fn fetch_ytdlp_extras(
    toolchain: &YtDlpToolchain,
    url: &str,
    video_file_path: &Path,
    settings: &EngineSettings,
    ytdlp_cache_dir: &Path,
    cookies_file: Option<&Path>,
    cookies_browser: Option<&str>,
) {
    let Some(parent) = video_file_path.parent() else {
        return;
    };
    let stem = video_file_path
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("video");
    let out_tmpl = parent.join(format!("{stem}.%(ext)s"));

    let mut cmd = tokio::process::Command::new(&toolchain.ytdlp);
    cmd.env("PYTHONUTF8", "1")
        .env("PYTHONIOENCODING", "utf-8")
        .arg("--encoding")
        .arg("utf-8")
        .arg("--skip-download")
        .arg("--no-playlist")
        .arg("--no-warnings")
        .arg("--cache-dir")
        .arg(ytdlp_cache_dir)
        .arg("-o")
        .arg(&out_tmpl);

    if let Some(ref ff) = toolchain.ffmpeg {
        if let Some(ff_dir) = ff.parent() {
            cmd.arg("--ffmpeg-location").arg(ff_dir);
        }
    }
    if settings.download_subtitles {
        cmd.arg("--write-subs")
            .arg("--write-auto-subs")
            .arg("--sub-langs")
            .arg("zh-Hans,zh-Hant,zh,en")
            .arg("--convert-subs")
            .arg("srt");
    }
    if settings.embed_thumbnail {
        cmd.arg("--write-thumbnail")
            .arg("--convert-thumbnails")
            .arg("jpg");
    }
    if !settings.bt_proxy_url.trim().is_empty() {
        cmd.arg("--proxy").arg(settings.bt_proxy_url.trim());
    }
    if let Some(cf) = cookies_file {
        cmd.arg("--cookies").arg(cf);
    } else if let Some(br) = cookies_browser {
        cmd.arg("--cookies-from-browser").arg(br);
    }
    cmd.arg(url)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(target_os = "windows")]
    {
        cmd.creation_flags(0x0800_0000);
    }

    let _ = tokio::time::timeout(Duration::from_secs(25), cmd.status()).await;
}

/// Rapidly inspects a YouTube / video-site playlist or channel collection via `yt-dlp --flat-playlist -J`
/// and returns selectable video entries for batch downloading.
pub async fn inspect_playlist(
    http_client: &Client,
    url: &str,
    settings: &EngineSettings,
    data_dir: &Path,
    bundled_hint: Option<&Path>,
) -> Result<crate::model::PlaylistInspectResponse> {
    let trimmed = url.trim();
    if !(trimmed.starts_with("http://") || trimmed.starts_with("https://")) {
        return Err(anyhow!("请输入有效的 HTTP/HTTPS 播放列表链接"));
    }

    let progress = Arc::new(LiveSegmentProgress::new(Vec::new(), 0));
    let (_tx, mut cancel_rx) = watch::channel(false);
    let toolchain = ensure_ytdlp_toolchain(
        http_client,
        settings,
        data_dir,
        bundled_hint,
        &progress,
        &mut cancel_rx,
        &|_: &str| {},
    )
    .await?;

    let ytdlp_cache_dir = data_dir.join("ytdlp-cache");
    tokio::fs::create_dir_all(&ytdlp_cache_dir).await.ok();

    let mut cmd = tokio::process::Command::new(&toolchain.ytdlp);
    cmd.env("PYTHONUTF8", "1")
        .env("PYTHONIOENCODING", "utf-8")
        .arg("--encoding")
        .arg("utf-8")
        .arg("--flat-playlist")
        .arg("--dump-single-json")
        .arg("--playlist-end")
        .arg("100")
        .arg("--no-warnings")
        .arg("--skip-download")
        .arg("--cache-dir")
        .arg(&ytdlp_cache_dir);

    if !settings.bt_proxy_url.trim().is_empty() {
        cmd.arg("--proxy").arg(settings.bt_proxy_url.trim());
    }
    let cookie_path = settings.youtube_cookies_path.trim();
    if !cookie_path.is_empty() && Path::new(cookie_path).exists() {
        cmd.arg("--cookies").arg(cookie_path);
    }
    cmd.arg(trimmed)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    #[cfg(target_os = "windows")]
    {
        cmd.creation_flags(0x0800_0000);
    }

    let output = tokio::time::timeout(Duration::from_secs(30), cmd.output())
        .await
        .map_err(|_| anyhow!("解析播放列表超时，请检查网络连接或代理设置"))?
        .context("启动 yt-dlp 解析播放列表失败")?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let lines: Vec<String> = stderr.lines().map(str::to_string).collect();
        return Err(anyhow!("{}", friendly_ytdlp_error(&lines, output.status.code())));
    }

    let json: serde_json::Value = serde_json::from_slice(&output.stdout)
        .context("解析播放列表 JSON 返回失败")?;

    let title = json
        .get("title")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("视频播放列表")
        .to_string();
    let uploader = json
        .get("uploader")
        .or_else(|| json.get("channel"))
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let webpage_url = json
        .get("webpage_url")
        .and_then(|v| v.as_str())
        .unwrap_or(trimmed)
        .to_string();

    let mut entries = Vec::new();
    if let Some(arr) = json.get("entries").and_then(|v| v.as_array()) {
        for (idx, item) in arr.iter().enumerate() {
            let id = item
                .get("id")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let entry_title = item
                .get("title")
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty() && *s != "[Deleted video]" && *s != "[Private video]")
                .map(str::to_string);
            let Some(entry_title) = entry_title else {
                continue;
            };
            let entry_url = item
                .get("url")
                .or_else(|| item.get("webpage_url"))
                .and_then(|v| v.as_str())
                .map(|u| {
                    if u.starts_with("http://") || u.starts_with("https://") {
                        u.to_string()
                    } else if !id.is_empty() {
                        format!("https://www.youtube.com/watch?v={id}")
                    } else {
                        u.to_string()
                    }
                })
                .unwrap_or_else(|| {
                    if !id.is_empty() {
                        format!("https://www.youtube.com/watch?v={id}")
                    } else {
                        String::new()
                    }
                });
            if entry_url.is_empty() {
                continue;
            }
            let duration_sec = item
                .get("duration")
                .and_then(|v| v.as_u64().or_else(|| v.as_f64().map(|f| f.max(0.0) as u64)));
            let entry_uploader = item
                .get("uploader")
                .or_else(|| item.get("channel"))
                .and_then(|v| v.as_str())
                .map(str::to_string);
            let thumbnail = item
                .get("thumbnail")
                .and_then(|v| v.as_str())
                .map(str::to_string)
                .or_else(|| {
                    item.get("thumbnails")
                        .and_then(|v| v.as_array())
                        .and_then(|t| t.first())
                        .and_then(|t| t.get("url"))
                        .and_then(|u| u.as_str())
                        .map(str::to_string)
                });

            entries.push(crate::model::PlaylistEntry {
                index: idx + 1,
                id,
                title: entry_title,
                url: entry_url,
                duration_sec,
                uploader: entry_uploader,
                thumbnail,
            });
        }
    } else if let Some(id) = json.get("id").and_then(|v| v.as_str()) {
        // Single video URL passed to inspect_playlist — still return a clean 1-entry list
        entries.push(crate::model::PlaylistEntry {
            index: 1,
            id: id.to_string(),
            title: title.clone(),
            url: webpage_url.clone(),
            duration_sec: json
                .get("duration")
                .and_then(|v| v.as_u64().or_else(|| v.as_f64().map(|f| f.max(0.0) as u64))),
            uploader: uploader.clone(),
            thumbnail: json
                .get("thumbnail")
                .and_then(|v| v.as_str())
                .map(str::to_string),
        });
    }

    if entries.is_empty() {
        return Err(anyhow!("未在该链接中解析到可下载的视频条目"));
    }

    Ok(crate::model::PlaylistInspectResponse {
        title,
        uploader,
        webpage_url,
        entries,
    })
}
