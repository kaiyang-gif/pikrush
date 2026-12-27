use crate::model::{ExtractArchiveResult, FileChecksumResult};
use anyhow::{anyhow, Context, Result};
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::Instant;

/// Returns available free bytes on the filesystem containing `path` (walking up to the nearest
/// existing ancestor directory if `path` does not exist yet).
pub fn available_disk_space(path: &Path) -> Option<u64> {
    let mut cur = path;
    while !cur.exists() {
        cur = cur.parent()?;
    }
    available_disk_space_existing(cur)
}

#[cfg(target_os = "windows")]
fn available_disk_space_existing(dir: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;

    #[link(name = "kernel32")]
    extern "system" {
        fn GetDiskFreeSpaceExW(
            lp_directory_name: *const u16,
            lp_free_bytes_available_to_caller: *mut u64,
            lp_total_number_of_bytes: *mut u64,
            lp_total_number_of_free_bytes: *mut u64,
        ) -> i32;
    }

    let wide: Vec<u16> = dir
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut avail: u64 = 0;
    let mut total: u64 = 0;
    let mut total_free: u64 = 0;
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut avail as *mut u64,
            &mut total as *mut u64,
            &mut total_free as *mut u64,
        )
    };
    if ok != 0 {
        Some(avail)
    } else {
        None
    }
}

#[cfg(not(target_os = "windows"))]
fn available_disk_space_existing(dir: &Path) -> Option<u64> {
    let out = std::process::Command::new("df")
        .arg("-Pk")
        .arg(dir)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let data_line = text.lines().nth(1)?;
    let cols: Vec<&str> = data_line.split_whitespace().collect();
    // POSIX `df -Pk`: Filesystem 1024-blocks Used Available Capacity Mounted
    if cols.len() >= 4 {
        let kb: u64 = cols[3].parse().ok()?;
        Some(kb.saturating_mul(1024))
    } else {
        None
    }
}

/// Checks whether `dir` has at least `needed_bytes + safety_margin` free disk space.
pub fn check_disk_space_for(dir: &Path, needed_bytes: u64, label: &str) -> Result<()> {
    if needed_bytes == 0 {
        return Ok(());
    }
    let Some(avail) = available_disk_space(dir) else {
        return Ok(());
    };
    let margin: u64 = 64 * 1024 * 1024; // 64 MiB headroom for OS & metadata
    let required = needed_bytes.saturating_add(margin);
    if avail < required {
        return Err(anyhow!(
            "{label}剩余空间不足：本次需要约 {}，当前仅剩 {}（{}）",
            format_bytes_human(needed_bytes),
            format_bytes_human(avail),
            dir.display()
        ));
    }
    Ok(())
}

pub fn format_bytes_human(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    const TIB: f64 = 1024.0 * 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= TIB {
        format!("{:.2} TB", b / TIB)
    } else if b >= GIB {
        format!("{:.2} GB", b / GIB)
    } else if b >= MIB {
        format!("{:.1} MB", b / MIB)
    } else if b >= KIB {
        format!("{:.1} KB", b / KIB)
    } else {
        format!("{bytes} B")
    }
}

/// Maps a file name's extension into a clean subfolder category name (IDM-style smart auto-sort).
pub fn categorize_filename(filename: &str) -> Option<&'static str> {
    let ext = Path::new(filename)
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())?;
    match ext.as_str() {
        "exe" | "msi" | "msix" | "msixbundle" | "appx" | "dmg" | "pkg" | "deb" | "rpm"
        | "appimage" | "apk" | "iso" | "img" => Some("安装包"),
        "mp4" | "mkv" | "webm" | "avi" | "mov" | "flv" | "ts" | "m4v" | "wmv" | "rmvb"
        | "mpg" | "mpeg" => Some("视频"),
        "mp3" | "m4a" | "flac" | "wav" | "ogg" | "aac" | "opus" | "wma" | "ape" => Some("音频"),
        "zip" | "rar" | "7z" | "tar" | "gz" | "tgz" | "xz" | "bz2" | "zst" | "cab" => {
            Some("压缩包")
        }
        "pdf" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "epub" | "mobi" | "txt"
        | "md" | "csv" | "chm" => Some("文档"),
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "svg" | "bmp" | "ico" | "psd" | "avif"
        | "heic" => Some("图片"),
        _ => None,
    }
}

// ============================================================================
// Pure-Rust Streaming SHA-256 (FIPS 180-4) & MD5 (RFC 1321) File Integrity Check
// ============================================================================

struct Sha256State {
    h: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_bits: u64,
}

impl Sha256State {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];

    fn new() -> Self {
        Self {
            h: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
                0x5be0cd19,
            ],
            buf: [0u8; 64],
            buf_len: 0,
            total_bits: 0,
        }
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(Self::K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        self.h[0] = self.h[0].wrapping_add(a);
        self.h[1] = self.h[1].wrapping_add(b);
        self.h[2] = self.h[2].wrapping_add(c);
        self.h[3] = self.h[3].wrapping_add(d);
        self.h[4] = self.h[4].wrapping_add(e);
        self.h[5] = self.h[5].wrapping_add(f);
        self.h[6] = self.h[6].wrapping_add(g);
        self.h[7] = self.h[7].wrapping_add(h);
    }

    fn update(&mut self, mut data: &[u8]) {
        self.total_bits = self.total_bits.wrapping_add((data.len() as u64) * 8);
        if self.buf_len > 0 {
            let need = 64 - self.buf_len;
            let take = need.min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                let block = self.buf;
                self.compress(&block);
                self.buf_len = 0;
            }
        }
        while data.len() >= 64 {
            let mut block = [0u8; 64];
            block.copy_from_slice(&data[..64]);
            self.compress(&block);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    fn finalize_hex(mut self) -> String {
        let bit_len = self.total_bits;
        self.buf[self.buf_len] = 0x80;
        self.buf_len += 1;
        if self.buf_len > 56 {
            self.buf[self.buf_len..64].fill(0);
            let block = self.buf;
            self.compress(&block);
            self.buf_len = 0;
        }
        self.buf[self.buf_len..56].fill(0);
        self.buf[56..64].copy_from_slice(&bit_len.to_be_bytes());
        let block = self.buf;
        self.compress(&block);

        let mut out = String::with_capacity(64);
        for word in self.h {
            use std::fmt::Write;
            let _ = write!(&mut out, "{word:08x}");
        }
        out
    }
}

struct Md5State {
    a: u32,
    b: u32,
    c: u32,
    d: u32,
    buf: [u8; 64],
    buf_len: usize,
    total_bits: u64,
}

impl Md5State {
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5,
        9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10,
        15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    const K: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613,
        0xfd469501, 0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193,
        0xa679438e, 0x49b40821, 0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d,
        0x02441453, 0xd8a1e681, 0xe7d3fbc8, 0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed,
        0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a, 0xfffa3942, 0x8771f681, 0x6d9d6122,
        0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70, 0x289b7ec6, 0xeaa127fa,
        0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665, 0xf4292244,
        0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
        0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb,
        0xeb86d391,
    ];

    fn new() -> Self {
        Self {
            a: 0x67452301,
            b: 0xefcdab89,
            c: 0x98badcfe,
            d: 0x10325476,
            buf: [0u8; 64],
            buf_len: 0,
            total_bits: 0,
        }
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut m = [0u32; 16];
        for i in 0..16 {
            m[i] = u32::from_le_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        let (mut a, mut b, mut c, mut d) = (self.a, self.b, self.c, self.d);
        for i in 0..64 {
            let (f, g) = if i < 16 {
                ((b & c) | ((!b) & d), i)
            } else if i < 32 {
                ((d & b) | ((!d) & c), (5 * i + 1) % 16)
            } else if i < 48 {
                (b ^ c ^ d, (3 * i + 5) % 16)
            } else {
                (c ^ (b | (!d)), (7 * i) % 16)
            };
            let f_sum = f
                .wrapping_add(a)
                .wrapping_add(Self::K[i])
                .wrapping_add(m[g]);
            a = d;
            d = c;
            c = b;
            b = b.wrapping_add(f_sum.rotate_left(Self::S[i]));
        }
        self.a = self.a.wrapping_add(a);
        self.b = self.b.wrapping_add(b);
        self.c = self.c.wrapping_add(c);
        self.d = self.d.wrapping_add(d);
    }

    fn update(&mut self, mut data: &[u8]) {
        self.total_bits = self.total_bits.wrapping_add((data.len() as u64) * 8);
        if self.buf_len > 0 {
            let need = 64 - self.buf_len;
            let take = need.min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                let block = self.buf;
                self.compress(&block);
                self.buf_len = 0;
            }
        }
        while data.len() >= 64 {
            let mut block = [0u8; 64];
            block.copy_from_slice(&data[..64]);
            self.compress(&block);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    fn finalize_hex(mut self) -> String {
        let bit_len = self.total_bits;
        self.buf[self.buf_len] = 0x80;
        self.buf_len += 1;
        if self.buf_len > 56 {
            self.buf[self.buf_len..64].fill(0);
            let block = self.buf;
            self.compress(&block);
            self.buf_len = 0;
        }
        self.buf[self.buf_len..56].fill(0);
        self.buf[56..64].copy_from_slice(&bit_len.to_le_bytes());
        let block = self.buf;
        self.compress(&block);

        let mut out = String::with_capacity(32);
        for word in [self.a, self.b, self.c, self.d] {
            for b in word.to_le_bytes() {
                use std::fmt::Write;
                let _ = write!(&mut out, "{b:02x}");
            }
        }
        out
    }
}

/// Computes SHA-256 and MD5 of a local file in a single buffered streaming pass (256 KiB buffer)
/// and optionally compares against a user-pasted expected hash (auto-detecting SHA-256 or MD5).
pub async fn compute_file_checksums(
    path: PathBuf,
    expected: Option<String>,
) -> Result<FileChecksumResult> {
    tokio::task::spawn_blocking(move || {
        let started = Instant::now();
        let meta = fs::metadata(&path)
            .with_context(|| format!("文件不存在或无法读取: {}", path.display()))?;
        if !meta.is_file() {
            return Err(anyhow!("目标路径是目录，无法直接计算单文件哈希: {}", path.display()));
        }
        let mut f = File::open(&path)
            .with_context(|| format!("打开文件失败: {}", path.display()))?;
        let mut sha = Sha256State::new();
        let mut md5 = Md5State::new();
        let mut buf = vec![0u8; 256 * 1024];
        loop {
            let n = f.read(&mut buf)?;
            if n == 0 {
                break;
            }
            sha.update(&buf[..n]);
            md5.update(&buf[..n]);
        }
        let sha256 = sha.finalize_hex();
        let md5_hex = md5.finalize_hex();

        let cleaned_expected = expected.and_then(|raw| {
            let trimmed = raw
                .trim()
                .trim_start_matches("sha256:")
                .trim_start_matches("SHA256:")
                .trim_start_matches("md5:")
                .trim_start_matches("MD5:")
                .trim()
                .replace([' ', '-', '\n', '\r'], "")
                .to_ascii_lowercase();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed)
            }
        });

        let (matched, matched_algorithm) = match cleaned_expected.as_deref() {
            Some(exp) if exp.len() == 64 => {
                (Some(exp == sha256), Some("SHA-256".to_string()))
            }
            Some(exp) if exp.len() == 32 => {
                (Some(exp == md5_hex), Some("MD5".to_string()))
            }
            Some(exp) => {
                let m = exp == sha256 || exp == md5_hex;
                (Some(m), None)
            }
            None => (None, None),
        };

        Ok(FileChecksumResult {
            file_path: path.to_string_lossy().to_string(),
            file_size: meta.len(),
            sha256,
            md5: md5_hex,
            expected: cleaned_expected,
            matched,
            matched_algorithm,
            elapsed_ms: started.elapsed().as_millis() as u64,
        })
    })
    .await
    .context("checksum worker panicked")?
}

/// Safely extracts a `.zip` archive into a sibling directory `<stem>/` with Zip-Slip path protection.
pub async fn extract_zip_archive(zip_path: PathBuf) -> Result<ExtractArchiveResult> {
    tokio::task::spawn_blocking(move || {
        let lower = zip_path
            .extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();
        if lower != "zip" {
            return Err(anyhow!("当前内置一键解压仅支持 .zip 压缩包"));
        }

        let file = File::open(&zip_path)
            .with_context(|| format!("无法打开压缩包: {}", zip_path.display()))?;
        let mut archive = zip::ZipArchive::new(file)
            .with_context(|| format!("解析 ZIP 压缩包失败: {}", zip_path.display()))?;

        let parent = zip_path
            .parent()
            .ok_or_else(|| anyhow!("无法定位目标目录"))?;
        let stem = zip_path
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("extracted");

        let mut output_dir = parent.join(stem);
        if output_dir.exists() {
            for idx in 1..1000 {
                let cand = parent.join(format!("{stem} ({idx})"));
                if !cand.exists() {
                    output_dir = cand;
                    break;
                }
            }
        }
        fs::create_dir_all(&output_dir)
            .with_context(|| format!("创建解压目录失败: {}", output_dir.display()))?;

        let mut extracted_files = 0usize;
        let mut total_bytes = 0u64;

        for i in 0..archive.len() {
            let mut entry = archive.by_index(i)?;
            let Some(enclosed) = entry.enclosed_name().map(|p| p.to_path_buf()) else {
                // Skip malicious Zip-Slip entry (`../...`)
                continue;
            };
            let out_path = output_dir.join(&enclosed);
            if entry.is_dir() {
                fs::create_dir_all(&out_path)?;
            } else {
                if let Some(p) = out_path.parent() {
                    fs::create_dir_all(p)?;
                }
                let mut out_file = File::create(&out_path)?;
                let copied = io::copy(&mut entry, &mut out_file)?;
                extracted_files += 1;
                total_bytes = total_bytes.saturating_add(copied);
            }
        }

        Ok(ExtractArchiveResult {
            archive_path: zip_path.to_string_lossy().to_string(),
            output_dir: output_dir.to_string_lossy().to_string(),
            extracted_files,
            total_bytes,
        })
    })
    .await
    .context("zip extraction worker panicked")?
}

// ============================================================================
// Windows Native OS Integration (HKCU Autostart, magnet:/.torrent, Power Action)
// ============================================================================

#[cfg(target_os = "windows")]
fn run_hidden_cmd(program: &str, args: &[&str]) -> Result<()> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let status = std::process::Command::new(program)
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .status()
        .with_context(|| format!("failed to execute {program}"))?;
    if !status.success() {
        return Err(anyhow!("{program} exited with status {status}"));
    }
    Ok(())
}

/// Registers or removes Windows current-user silent autostart (`HKCU\...\Run`, no UAC prompt).
pub fn apply_windows_autostart(enabled: bool, exe_path: &Path) -> Result<()> {
    #[cfg(target_os = "windows")]
    {
        let key = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
        if enabled {
            let val = format!("\"{}\" --silent", exe_path.display());
            run_hidden_cmd("reg", &["add", key, "/v", "PikRush", "/t", "REG_SZ", "/d", &val, "/f"])?;
        } else {
            let _ = run_hidden_cmd("reg", &["delete", key, "/v", "PikRush", "/f"]);
        }
        Ok(())
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (enabled, exe_path);
        Ok(())
    }
}

/// Registers or removes Windows per-user `magnet:` URI handler & `.torrent` double-click handler
/// under `HKCU\Software\Classes` (zero admin/UAC requirement).
pub fn apply_windows_protocol_associations(enabled: bool, exe_path: &Path) -> Result<()> {
    #[cfg(target_os = "windows")]
    {
        let exe_str = exe_path.display().to_string();
        let open_cmd = format!("\"{exe_str}\" \"%1\"");
        let icon_val = format!("\"{exe_str}\",0");
        if enabled {
            // 1. magnet: URI scheme
            run_hidden_cmd(
                "reg",
                &["add", r"HKCU\Software\Classes\magnet", "/ve", "/t", "REG_SZ", "/d", "URL:Magnet Protocol (PikRush)", "/f"],
            )?;
            run_hidden_cmd(
                "reg",
                &["add", r"HKCU\Software\Classes\magnet", "/v", "URL Protocol", "/t", "REG_SZ", "/d", "", "/f"],
            )?;
            run_hidden_cmd(
                "reg",
                &["add", r"HKCU\Software\Classes\magnet\DefaultIcon", "/ve", "/t", "REG_SZ", "/d", &icon_val, "/f"],
            )?;
            run_hidden_cmd(
                "reg",
                &["add", r"HKCU\Software\Classes\magnet\shell\open\command", "/ve", "/t", "REG_SZ", "/d", &open_cmd, "/f"],
            )?;
            // 2. .torrent file association
            run_hidden_cmd(
                "reg",
                &["add", r"HKCU\Software\Classes\.torrent", "/ve", "/t", "REG_SZ", "/d", "PikRush.TorrentFile", "/f"],
            )?;
            run_hidden_cmd(
                "reg",
                &["add", r"HKCU\Software\Classes\PikRush.TorrentFile", "/ve", "/t", "REG_SZ", "/d", "BitTorrent 种子文件 (PikRush)", "/f"],
            )?;
            run_hidden_cmd(
                "reg",
                &["add", r"HKCU\Software\Classes\PikRush.TorrentFile\DefaultIcon", "/ve", "/t", "REG_SZ", "/d", &icon_val, "/f"],
            )?;
            run_hidden_cmd(
                "reg",
                &["add", r"HKCU\Software\Classes\PikRush.TorrentFile\shell\open\command", "/ve", "/t", "REG_SZ", "/d", &open_cmd, "/f"],
            )?;
        } else {
            let _ = run_hidden_cmd("reg", &["delete", r"HKCU\Software\Classes\magnet", "/f"]);
            let _ = run_hidden_cmd("reg", &["delete", r"HKCU\Software\Classes\.torrent", "/f"]);
            let _ = run_hidden_cmd("reg", &["delete", r"HKCU\Software\Classes\PikRush.TorrentFile", "/f"]);
        }
        Ok(())
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = (enabled, exe_path);
        Ok(())
    }
}

/// Executes the configured post-download power action (`"shutdown"` or `"sleep"`).
pub fn execute_system_power_action(action: &str) -> Result<()> {
    match action.trim().to_ascii_lowercase().as_str() {
        "shutdown" => {
            #[cfg(target_os = "windows")]
            {
                run_hidden_cmd(
                    "shutdown",
                    &["/s", "/t", "15", "/c", "PikRush 所有下载任务已完成，电脑将在 15 秒后自动关机"],
                )?;
                Ok(())
            }
            #[cfg(not(target_os = "windows"))]
            {
                Err(anyhow!("自动关机仅支持 Windows 桌面端"))
            }
        }
        "sleep" => {
            #[cfg(target_os = "windows")]
            {
                run_hidden_cmd("rundll32.exe", &["powrprof.dll,SetSuspendState", "0,1,0"])?;
                Ok(())
            }
            #[cfg(not(target_os = "windows"))]
            {
                Err(anyhow!("自动睡眠仅支持 Windows 桌面端"))
            }
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_sha256_md5_rfc_vectors() {
        let mut s = Sha256State::new();
        s.update(b"");
        assert_eq!(
            s.finalize_hex(),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );

        let mut s2 = Sha256State::new();
        s2.update(b"abc");
        assert_eq!(
            s2.finalize_hex(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );

        let mut m = Md5State::new();
        m.update(b"");
        assert_eq!(m.finalize_hex(), "d41d8cd98f00b204e9800998ecf8427e");

        let mut m2 = Md5State::new();
        m2.update(b"The quick brown fox jumps over the lazy dog");
        assert_eq!(m2.finalize_hex(), "9e107d9d372bb6826bd81d3542a419d6");
    }

    #[test]
    fn test_categorize_filename() {
        assert_eq!(categorize_filename("setup.exe"), Some("安装包"));
        assert_eq!(categorize_filename("movie.MKV"), Some("视频"));
        assert_eq!(categorize_filename("archive.zip"), Some("压缩包"));
        assert_eq!(categorize_filename("manual.pdf"), Some("文档"));
        assert_eq!(categorize_filename("song.flac"), Some("音频"));
        assert_eq!(categorize_filename("banner.png"), Some("图片"));
        assert_eq!(categorize_filename("README"), None);
    }
}
