# PikRush v0.6.7 — 黑金全能高速下载器

基于 **Rust + Tokio + HTTP/1.1 独立多 TCP + 内置 aria2 智能加密 BT 内核 + 自动托管 yt-dlp/ffmpeg + Tauri 2 + React** 构建的跨平台黑金桌面下载客户端，融合 IDM/MDM 同款浏览器后置接管（绝不误抓 2.65 KB 网盘 HTML 跳转页）、网页黑金文件/视频悬浮窗、单 RTT 极速解析、动态偷取多线程直链、YouTube 16 线程并行加速与音画合并、磁力在线缓存秒解零冲突、Cloudflare 免费海外加速与一键在线热更新。

## 核心特性

- **磁力/BT 极速解析 + `InfoHash is already registered` 彻底根治（v0.6.7 核心修复）**
  - 修复 `aria2.unpause` 活跃误判、`aria2.session` 启动残留孤儿 GID 与删除任务漏清子 GID 导致的 `InfoHash ... is already registered.` 死锁报错，重复添加/重试/重启全面自愈零冲突（兼容 40 位十六进制与 32 位 Base32 磁力哈希）
  - 放宽 BT 协议握手为高兼容 MSE/PE 优先加密（不再因强制 RC4 拒连 50%~80% 普通节点），新增多源 HTTPS 加密 `.torrent` 元数据缓存并发竞速（自动走系统代理并校验 `info_hash`，热门磁力 1 秒出目录）+ 每次任务显式注入全部 60+ 实时公共 Tracker + `router.bittorrent.com` DHT 引导
- **YouTube 极速解析 + 16 线程并行直链加速引擎（v0.6.6 核心提速）**
  - 自动升级 Windows 免解压高速版 `yt-dlp_win.zip`（消除 PyInstaller 每次冷启动解压与 Defender 扫描，启动从 ~5 秒降至 ~0.3 秒）+ 鼠标悬停悬浮窗预解析缓存（10 分钟去重秒开）+ `--force-ipv4` / 跳过冗余多语言字幕
  - 解析出真实 `googlevideo.com` 音视频流后，直接交由 PikRush **Rust 16 线程 HTTP/1.1 独立多 TCP 引擎**并行拉取视频 + 音频，**每个分片请求严格限流在 8 MiB 内**（精准规避 YouTube 10 MiB 单请求限速悬崖），支持动态偷取、慢连踢换、16 分片黑金进度条、断点续传与 `ffmpeg` 无损音画封装
- **IDM/MDM 同款后置接管 + 网页跳转页防误下护盾**
  - 独立扩展完全对齐 IDM/MDM 原理：不提前劫持蓝奏云 `developer4.lanrar.com/file/?...` 等 HTML/JS 跳转页，等浏览器执行完跳转到达真实大文件 CDN（如 45.4 MB `webgetstore.com/...exe?fn=...`）后，在 `chrome.downloads.onDeterminingFilename` 精准接管并自动关闭多余跳转标签页，黑金确认弹窗直接显示真实文件大小与文件名
  - Rust 下载核心新增 `Content-Type: text/html` 误下拦截护盾，杜绝把几 KB 的中转 HTML 网页误保存成 `.exe`
- **YouTube 4K/1080P/M4A 抗风控解析 + 中文 Windows 零乱码修复**
  - 强制 `PYTHONUTF8=1` + `--encoding utf-8` + 无损字节行读取，彻底兼容中文路径与弯引号；过滤油猴不完整 `document.cookie`，支持脚本猫 `GM_cookie` / 独立扩展自动同步完整 HttpOnly Cookie，内置多线路抗风控回退与「引擎设置」导入 `cookies.txt`
  - 首次配置 YouTube 引擎时 Windows `ffmpeg` 仅 29.5 MB（8 线程下载并实时显示 MB/%），持久化 `--cache-dir` 让后续解析提速 3×
- **单 RTT 极速解析 + IDM/MDM 同款 HTTP/1.1 独立多 TCP 并发引擎**
  - 探测阶段跳过冗余 `HEAD`，单次 `GET Range: bytes=0-0` 完成大小/断点/文件名解析并复用热连接直入首分片
  - 强制独立多 TCP 管道（16 线程 = 16 条独立 TCP 连接），消除 HTTP/2 单连接复用在高延迟跨境链路下的队头阻塞；Windows NTFS 自动启用 `FSCTL_SET_SPARSE` 稀疏文件标记 + 慢连接换线 + 动态窃取
  - 内置 4 级防 403 自动恢复机制（含国内英伟达 `cn.download.nvidia.cn` 403 根治）+ 自动跟随系统代理 + 重复链接智能弹窗
- **应用内一键在线升级（热更新） & 内置 aria2 强力 BT 内核**
  - 默认启用智能优先 MSE/PE 加密 + 在线 `.torrent` 秒解缓存 + 双栈 DHT + 自动同步公共 Tracker + 种子内勾选部分文件
- **浏览器嗅探与接管（独立扩展 + 油猴脚本）**
  - [browser-extension/](browser-extension/)：完整独立 Manifest V3 扩展包（v0.6.7，推荐——支持与 IDM/MDM 同款的蓝奏云/网盘 302 后置真实直链接管）
  - [userscript/pikrush-helper.user.js](userscript/pikrush-helper.user.js)：配合正版「篡改猴/脚本猫」免开发者模式即装即用（v0.6.7，专攻视频嗅探 + 真实直链/磁力接管）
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
