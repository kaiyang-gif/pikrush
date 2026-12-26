# PikRush v0.6.3 — 黑金全能高速下载器

基于 **Rust + Tokio + HTTP/1.1 独立多 TCP + 内置 aria2 加密内核 + 自动托管 yt-dlp/ffmpeg + Tauri 2 + React** 构建的跨平台黑金桌面下载客户端，融合蓝奏云/网盘一键弹窗接管、网页黑金文件/视频悬浮窗、单 RTT 极速解析、动态偷取多线程直链、YouTube 4K/1080P/M4A 音画合并、Cloudflare 免费海外加速、一键在线热更新与强力加密 BT/磁力下载。

## 核心特性

- **零复制蓝奏云/网盘/软件站接管 + 网页黑金下载悬浮窗（v0.6.3 全新升级）**
  - 点击蓝奏云 `极速下载`/`备用下载`/`普通下载` 或任意网盘/软件直链，`window.open` / iframe / 302 跳转全自动拦截，直接弹出 PikRush 黑金确认下载窗（自动识别 `?fn=` 中文文件名，按 `Enter` 立即满速开下）
  - 独立扩展新增 `chrome.downloads.onDeterminingFilename` 302 后置全量接管（同 IDM/MDM 机制）；油猴脚本与独立扩展均自带右下角黑金文件悬浮胶囊（跨 iframe 嗅探 + 100% 零 `innerHTML` Trusted Types 兼容）
- **单 RTT 极速解析 + IDM/MDM 同款 HTTP/1.1 独立多 TCP 并发引擎**
  - 探测阶段跳过冗余 `HEAD`，单次 `GET Range: bytes=0-0` 完成大小/断点/文件名解析并复用热连接直入首分片，响应速度翻倍
  - 强制独立多 TCP 管道（16 线程 = 16 条独立 TCP 连接），消除 HTTP/2 单连接复用在高延迟跨境链路下的队头阻塞，实测跨境速度追平 IDM/MDM
  - Windows NTFS 自动启用 `FSCTL_SET_SPARSE` 稀疏文件标记，秒开 6GB+ 大文件零卡顿；自动检测拥堵慢连接并主动重连换线 + 动态分片窃取（Work Stealing）
  - 内置 4 级防 403 自动恢复机制：禁用 301 跳转覆盖 `Referer`（根治国内英伟达 `cn.download.nvidia.cn` 403）、自动解包 `confirmation.php`、跨区镜像容灾、Cloudflare Worker 403 自动直连回退
  - 自动跟随 Windows/macOS 系统代理（切换 Clash/v2rayN 无需重启即生效）+ 10 秒空闲重连续传 + 重复链接智能弹窗（覆盖 / 续传 / 另存 / 跳过）
- **YouTube 原生黑金悬浮窗 + 极速引擎配置（7× 体积瘦身 + 8 线程下载）**
  - 浏览器油猴脚本 & 独立扩展 100% 兼容 YouTube Trusted Types CSP（零 `innerHTML`），在 YouTube 视频播放器右上角实时显示黑金悬浮下载条，支持 `最高画质` / `4K` / `2K` / `1080P` / `720P` / `仅音频 M4A` 一键发送到客户端
  - 首次配置 YouTube 引擎时 Windows `ffmpeg` 由 208 MB 瘦身至 29.5 MB（7× 提速），全工具链改用 8 线程并发下载并实时显示 MB/% 进度，且持久化 `--cache-dir` 让后续解析提速 3×
- **应用内一键在线升级（热更新）**
  - 自动检测 GitHub Releases 新版本并在顶部弹出黑金升级横幅，支持在客户端内多线程拉取新版安装包并一键平滑覆盖升级
- **内置 aria2 强力加密 BT / 磁力内核（Motrix 同款）**
  - 默认启用 **BT 协议强制加密**（`--bt-force-encryption=true --bt-min-crypto-level=arc4`）+ IPv4/IPv6 双栈 DHT + 自动同步公共 Tracker + 种子内勾选部分文件
- **精准锁定当前播放视频的浏览器嗅探（独立扩展 + 油猴脚本）**
  - 精准视频锁定（YouTube / 抖音无水印 / B站 4K DASH / HLS / MP4），彻底过滤推荐流杂音
  - [browser-extension/](browser-extension/)：完整独立 Manifest V3 扩展包（v0.6.3）
  - [userscript/pikrush-helper.user.js](userscript/pikrush-helper.user.js)：配合正版「篡改猴/脚本猫」免开发者模式即装即用（v0.6.3）
- **Cloudflare 免费海外直链加速**
  - 自带零服务器成本的 [cloudflare-worker/worker.js](cloudflare-worker/worker.js)，支持全流式 Range 206 透传与 `AUTH_TOKEN` 防盗刷

## 项目结构

```text
pikrush/
├── crates/
│   ├── pikrush-core/      # Rust 核心引擎（HTTP 多线程、CF Worker 加速、aria2 加密侧车、librqbit、HLS）
│   └── pikrush-server/    # 可选本地 Web 守护进程模式
├── src-tauri/             # Tauri 2 原生桌面封装（系统托盘、剪贴板监听、127.0.0.1:16889 桥接服务）
├── src/                   # React + TypeScript 黑金桌面界面
├── cloudflare-worker/     # 免费 Cloudflare Worker 海外直链加速节点
├── userscript/            # 免开发者模式油猴/脚本猫黑金嗅探脚本
└── browser-extension/     # Manifest V3 Chrome/Edge 嗅探扩展
```

## 快速运行与安装

### 方式 1：免本地环境 — 使用 GitHub Actions 云端自动打包（最省事）

本仓库已内置 [.github/workflows/build.yml](.github/workflows/build.yml)：
1. 在 GitHub 新建一个仓库（公开或私有均可），将本项目所有文件推送/上传到 `main` 分支；
2. 打开仓库顶部的 **Actions** 标签页，等待 `Build PikRush Installers` 自动运行完成（约 5–10 分钟）；
3. 点击该次运行记录底部的 **Artifacts**，直接下载对应系统的安装包：
   - **Windows**：`pikrush-windows-x64`（解压后双击 `.exe` 或 `.msi` 安装）
   - **macOS**：`pikrush-macos-apple-silicon`（打开 `.dmg` 拖入「应用程序」）
   - **Linux**：`pikrush-linux-x64`（`.deb` 或 `.AppImage`）
4. 如需发布到 GitHub Releases，只需推送一个 `v*` 标签（例如 `git tag v0.1.0 && git push origin v0.1.0`）。

### 方式 2：在本地运行 / 打包 Tauri 2 原生桌面客户端

需要安装 Rust (`>= 1.85`) 和 Node.js (`>= 20`)：

```bash
npm install
npm run tauri dev
```

打包为本机安装包（`.exe` / `.msi` / `.dmg` / `.deb` / `.AppImage`）：

```bash
npm run tauri build
```

### 方式 3：以本地 Web 守护进程模式运行（适合服务器 / NAS / 浏览器预览）

```bash
npm run build
cargo run --release -p pikrush-server
# 浏览器打开 http://127.0.0.1:16888
```

### 运行 Rust 核心单元测试与多线程集成测试

```bash
cargo test -p pikrush-core -- --nocapture
```
