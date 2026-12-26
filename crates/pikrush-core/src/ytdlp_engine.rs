use crate::http_engine::{
    apply_custom_headers, build_parallel_download_client, build_segments, probe_http_target,
    resolve_accelerated_url, run_http_download, sanitize_filename, HttpRunOutcome,
    LiveSegmentProgress,
};
use crate::model::EngineSettings;
use crate::ratelimit::RateLimiter;
use anyhow::{anyhow, Context, Result};
use flate2::read::GzDecoder;
use futures_util::StreamExt;
use reqwest::Client;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::Ordering;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::{watch, Mutex};
use tracing::{info, warn};
use url::Url;

static TOOLCHAIN_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

#[derive(Debug, Clone)]
pub struct YtDlpToolchain {
    pub ytdlp: PathBuf,
    pub ffmpeg: Option<PathBuf>,
    pub js_runtime: Option<(String, PathBuf)>,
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

/// Ensures `yt-dlp` (and JS runtime `deno`/`node` + lightweight 29MB Windows `ffmpeg`) are available.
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

    // 1. yt-dlp binary (~23 MB, 8-thread download)
    let ytdlp = if let Some(found) = find_binary("yt-dlp", bundled_hint, data_dir) {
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

fn build_format_args(quality: Option<&str>, has_ffmpeg: bool) -> Vec<String> {
    let q = quality
        .unwrap_or("best")
        .trim()
        .to_ascii_lowercase();

    match q.as_str() {
        "audio" | "m4a" | "mp3" => {
            if has_ffmpeg {
                vec![
                    "-f".into(),
                    "bestaudio[ext=m4a]/bestaudio/best".into(),
                    "-x".into(),
                    "--audio-format".into(),
                    "m4a".into(),
                ]
            } else {
                vec!["-f".into(), "bestaudio[ext=m4a]/bestaudio/best".into()]
            }
        }
        "2160p" | "4k" => build_video_height_args(Some(2160), has_ffmpeg),
        "1440p" | "2k" => build_video_height_args(Some(1440), has_ffmpeg),
        "1080p" => build_video_height_args(Some(1080), has_ffmpeg),
        "720p" => build_video_height_args(Some(720), has_ffmpeg),
        "480p" => build_video_height_args(Some(480), has_ffmpeg),
        _ => build_video_height_args(None, has_ffmpeg),
    }
}

fn build_video_height_args(max_height: Option<u32>, has_ffmpeg: bool) -> Vec<String> {
    if has_ffmpeg {
        let fmt = match max_height {
            Some(h) => format!(
                "bestvideo[height<={h}][ext=mp4]+bestaudio[ext=m4a]/bestvideo[height<={h}]+bestaudio/best[height<={h}]/best"
            ),
            None => {
                "bestvideo[ext=mp4]+bestaudio[ext=m4a]/bestvideo+bestaudio/best".to_string()
            }
        };
        vec![
            "-f".into(),
            fmt,
            "--merge-output-format".into(),
            "mp4".into(),
        ]
    } else {
        let fmt = match max_height {
            Some(h) => format!("best[height<={h}][ext=mp4]/best[height<={h}]/best"),
            None => "best[ext=mp4]/best".to_string(),
        };
        vec!["-f".into(), fmt]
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

#[derive(Debug, Clone)]
struct YtDlpStrategy {
    cookies_file: Option<PathBuf>,
    cookies_from_browser: Option<String>,
    player_clients: Option<String>,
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
        "--encoding".into(),
        "utf-8".into(),
        "--progress".into(),
        "--newline".into(),
        "--no-playlist".into(),
        "--continue".into(),
        "--concurrent-fragments".into(),
        "8".into(),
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

    if let Some((ref runtime_name, ref runtime_path)) = toolchain.js_runtime {
        args.push("--js-runtimes".into());
        args.push(format!("{runtime_name}:{}", runtime_path.to_string_lossy()));
        args.push("--remote-components".into());
        args.push("ejs:github".into());
    }

    if let Some(ref clients) = strategy.player_clients {
        args.push("--extractor-args".into());
        args.push(format!("youtube:player_client={clients}"));
    }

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
        "Starting yt-dlp attempt"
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

    // Stage 1: Primary clean run (with verified full HttpOnly cookies if available, else clean unauthenticated)
    let primary = YtDlpStrategy {
        cookies_file: cookies_file.clone(),
        cookies_from_browser: if cookies_file.is_none() {
            explicit_browser.clone()
        } else {
            None
        },
        player_clients: None,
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
            last_failure = Some((code, stderr_lines));

            let mut recovered_path: Option<Option<PathBuf>> = None;

            // Stage 2: Automatic alternate player-client recovery (or stale-cookie bypass)
            if bot_gated || format_err {
                let stage2 = if primary.cookies_file.is_some() || primary.cookies_from_browser.is_some()
                {
                    on_status("Cookie 校验异常，正在切换免登录高清线路重试...");
                    YtDlpStrategy {
                        cookies_file: None,
                        cookies_from_browser: None,
                        player_clients: Some("android_vr,tv_simply,web".to_string()),
                    }
                } else {
                    on_status("当前节点触发风控，正在自动切换抗验证解析线路...");
                    YtDlpStrategy {
                        cookies_file: None,
                        cookies_from_browser: None,
                        player_clients: Some("android_vr,tv_simply,ios".to_string()),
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
                        // Preserve earlier bot-gate diagnosis if stage 2 failed with a generic error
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

            // Stage 3: Auto Firefox cookie fallback (Firefox never suffers Windows DPAPI lock!)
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
            let vid = extract_youtube_video_id(&canonical_url).unwrap_or_default();
            let tag = format!("[{vid}]");
            let mut candidate: Option<PathBuf> = None;
            if !vid.is_empty() {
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
