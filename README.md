# PikRush — Rust 全能本地高速下载器

基于 **Rust + Tokio + librqbit + Tauri 2 + React** 构建的跨平台桌面下载客户端，融合类 PikPak / Motrix 的清爽交互体验与原生高性能多线程内核。

## 核心特性

- **HTTP / HTTPS 多线程分片引擎**
  - 自动探测服务端 `Accept-Ranges` 与 `Content-Disposition` 真实文件名
  - 支持 1–64 线程并发分片写入同一目标文件，默认 **不限带宽（0 限速）**
  - 分片级断点续传：进度持久化到 SQLite，暂停或重启软件后从精确字节偏移续传
  - 断网/异常指数退避自动重试，不支持 Range 的直链自动平滑降级为单流下载
- **纯 Rust BitTorrent / 磁力引擎（免手动加 Tracker）**
  - 内置完整 **Mainline DHT**（去中心化节点发现）+ **PEX** + **LSD** + **TCP/uTP 双栈监听** + **UPnP 端口自动映射**
  - 直接粘贴 `magnet:?xt=...`、40 位 InfoHash、`.torrent` 链接，或拖入本地 `.torrent` 文件即可自动寻源拉取
  - **种子内按需勾选部分文件**：导入 `.torrent` 时实时预览全部文件（支持「全选 / 仅选视频 / 反选」），也可在任务详情栏中对已有 BT/磁力任务动态增减下载文件
  - 支持实时查看活跃/累计节点数、上传下载速率、种子内文件列表与进度
- **桌面原生体验（剪贴板监听 & 系统托盘常驻）**
  - **剪贴板自动监听弹窗**：后台自动捕获复制的 `magnet:?`、40 位 InfoHash、`.torrent` 链接和迅雷 `thunder://` 链接（忽略普通网页链接防打扰），自动呼出窗口并一键开下
  - **系统托盘常驻**：点击关闭按钮默认最小化到托盘继续下载，托盘悬停显示实时下载速率，右键支持显示/隐藏窗口、全部开始/暂停与安全退出
- **链接兼容与批量管理**
  - 支持多行批量粘贴添加，支持自动解码迅雷 `thunder://` 链接
  - 任务队列并发调度、全局/单任务暂停继续、随时切换限速档位、深浅色主题切换

> **客观说明**：PikRush 是纯本地开源下载器，无带宽上限且免手动配置 Tracker；只要公网 DHT / BT 网络存在活跃节点或 HTTP 源站可达即可满速下载。对于全网 0 做种的“死种”，由于不存在商业私有云缓存集群，纯本地客户端无法凭空还原数据。

## 项目结构

```text
pikrush/
├── crates/
│   ├── pikrush-core/      # 纯 Rust 下载核心（HTTP 分片引擎、librqbit DHT BT 引擎、SQLite 持久化、队列调度）
│   └── pikrush-server/    # 可选的本地 HTTP + WebSocket 预览/守护进程模式
├── src-tauri/             # Tauri 2 原生桌面端封装（IPC 命令、实时事件流、原生文件夹选择器）
└── src/                   # React + TypeScript 桌面界面（同时兼容 Tauri 原生 IPC 与浏览器预览）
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
