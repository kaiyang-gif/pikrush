# PikRush v0.5.0 — 黑金全能高速下载器

基于 **Rust + Tokio + 内置 aria2 加密内核 + Tauri 2 + React** 构建的跨平台黑金桌面下载客户端，融合多线程直链、Cloudflare 免费海外加速、强力加密 BT/磁力下载与免开发者模式浏览器视频嗅探。

## 核心特性

- **内置 aria2 强力加密 BT / 磁力内核（Motrix 同款）**
  - 默认启用 **BT 协议强制加密**（`--bt-force-encryption=true --bt-min-crypto-level=arc4`），绕开运营商对明文 BitTorrent 的限速与掐断
  - IPv4 + IPv6 双栈 **Mainline DHT** + **PEX** + **LPD** + 后台自动同步云端高可用公共 Tracker（免手动维护）
  - **种子内按需勾选部分文件**：导入 `.torrent` 时实时预览文件列表，支持下载中动态勾选/取消
  - 若目标环境未检测到 `aria2c`，自动无缝回退至纯 Rust `librqbit` DHT 内核
- **Cloudflare 免费海外直链加速 + 16 线程 HTTP 分片引擎**
  - 自带零服务器成本的 [cloudflare-worker/worker.js](cloudflare-worker/worker.js)，支持全流式 Range 206 透传与 `AUTH_TOKEN` 防盗刷
  - 在「引擎设置」填入 Worker 地址后，GitHub / HuggingFace / NVIDIA 等海外链接自动走 Cloudflare + 16 线程并发拉满宽带
  - 内置 Chrome 134 浏览器指纹防 403，支持分片级断点续传（SQLite 持久化）与 HLS `.m3u8` / DASH 音画自动最高画质合并
- **免开发者模式浏览器嗅探（油猴/脚本猫脚本 + Edge/Chrome 扩展）**
  - [userscript/pikrush-helper.user.js](userscript/pikrush-helper.user.js)：配合官方商店版「篡改猴 Tampermonkey / 脚本猫 ScriptCat」，**无需开启浏览器开发者模式**即可在抖音/B站/网页视频上悬浮黑金下载条并接管磁力与文件链接
  - [browser-extension/](browser-extension/)：完整 Manifest V3 扩展包（可免费提交至 Microsoft Edge Add-ons 商店免开发者模式使用）
- **黑金桌面原生体验**
  - 无边框黑金 UI + 自定义黑金图标、系统托盘常驻、剪贴板自动捕获 `magnet:?` / 40 位 InfoHash / `.torrent` / `thunder://` 弹窗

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
