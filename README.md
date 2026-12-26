# PikRush v0.6.0 — 黑金全能高速下载器

基于 **Rust + Tokio + HTTP/2 + 内置 aria2 加密内核 + Tauri 2 + React** 构建的跨平台黑金桌面下载客户端，融合多线程直链、Cloudflare 免费海外加速、一键在线热更新、强力加密 BT/磁力下载与精准锁定当前视频的浏览器嗅探助手。

## 核心特性

- **HTTP/2 多线程高速引擎（抗 403 + 256 KB 缓冲写入）**
  - 启用 HTTP/2 自适应流控 + 无锁原子分片计数 + 每线程 256 KB 磁盘写缓冲，降低 NTFS 系统调用开销与卡顿
  - 内置 4 级防 403 自动恢复机制：自动解包英伟达 `confirmation.php` 驱动链接、自动跨区镜像容灾、跨站 Cookie/Origin 清理、Cloudflare Worker 403 自动直连回退
  - 25 秒空闲连接超时自动重连续传，拒绝假死 0 B/s
- **应用内一键在线升级（热更新）**
  - 自动检测 GitHub Releases 新版本并在顶部弹出黑金升级横幅，支持在客户端内 8 线程高速拉取新版安装包并一键平滑覆盖升级
  - GitHub Actions 每次提交 `main` 自动发布 Release，后续版本无需手动下载 Artifacts
- **内置 aria2 强力加密 BT / 磁力内核（Motrix 同款）**
  - 默认启用 **BT 协议强制加密**（`--bt-force-encryption=true --bt-min-crypto-level=arc4`），绕开运营商对明文 BitTorrent 的限速与掐断
  - IPv4 + IPv6 双栈 **Mainline DHT** + **PEX** + **LPD** + 后台自动同步云端高可用公共 Tracker（免手动维护）
  - **种子内按需勾选部分文件**：导入 `.torrent` 时实时预览文件列表，支持下载中动态勾选/取消
- **精准锁定当前播放视频的浏览器嗅探（独立扩展 + 油猴脚本）**
  - 5 层精准视频锁定（`aweme_id`/`modal_id`/`BV号` + 播放中 `<video>` 跟踪 + 标题/时长匹配），彻底杜绝推荐流混入其他视频
  - [browser-extension/](browser-extension/)：完整独立 Manifest V3 扩展包（附微软 Edge 商店免费 \$0 隐藏签名教程，免开发者模式永久运行）
  - [userscript/pikrush-helper.user.js](userscript/pikrush-helper.user.js)：配合正版「篡改猴/脚本猫」免开发者模式即装即用，支持自动在线更新脚本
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
