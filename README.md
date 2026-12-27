# PikRush v0.7.0 — 黑金全能高速下载器

基于 **Rust + Tokio + 单句柄双缓冲异步写盘 + HTTP/1.1 Keep-Alive 独立多 TCP + 链接过期续传 + Windows 深度桌面集成 + 内置 WebDAV/Alist 网盘挂载 + 播放列表批量下载 + 内置全网种子搜索与实时活种过滤 + 内置 aria2 智能加密 BT 内核 + 自动托管 yt-dlp/ffmpeg + Tauri 2 + React** 构建的跨平台黑金桌面下载客户端，融合 IDM/MDM 同款浏览器后置接管、网页黑金文件/视频悬浮窗、零 RTT / 单 RTT 极速起速、YouTube 最高 32 线程并行加速、HLS 零碎文件流式拼装、磁力搜源验活一键秒下、Cloudflare 免费海外加速与一键在线热更新。

## 核心特性

- **全能工作流与 Windows 深度桌面集成（v0.7.0 新增）**
  - **链接过期续传（更新下载地址）**：网盘直链/临时签名链接过期报错（403/410）时，无需重下，在任务详情抽屉粘贴新链接一键「校验并续传」，校验大小与 Range 一致后自动沿用已下载的 `.pikrush.part` 与分片断点接着下完
  - **Windows 深度桌面集成**：单实例守护防多开（双击 `.torrent` 或点击 `magnet:` 自动唤起并传参给已运行实例）、零 UAC 用户级 `magnet:` / `.torrent` 协议关联、开机静默最小化到托盘（`--silent`）、Windows 任务栏实时进度条与完成清脆提示音
  - **磁盘余量预检 + 文件自动分类 + 下载后自动化**：侧边栏实时显示下载盘剩余空间，新建任务前自动校验缓存盘与目标盘容量；支持按类型自动归档至 `安装包/`、`视频/`、`音频/`、`压缩包/`、`文档/`、`图片/`；支持全部完成后 60 秒可取消安全倒计时休眠/关机、纯 Rust 单遍流式 **SHA-256 / MD5 哈希校验** 与 Zip-Slip 防护的一键/自动 `.zip` 解压
  - **顶部快捷控制 + 优先级置顶 + 批量多选 + 拖放导入 + 实时速度波形图**：顶栏一键切换「静音模式」低速档与「全部完成后」电源动作；任务列表支持「优先置顶」插队调度、多选批量暂停/恢复/删除，支持拖入 `.torrent` 文件或链接文本；任务详情抽屉内置 60 秒黑金实时速度波形图（当前/峰值/均速）
  - **内置 WebDAV / Alist / NAS / 坚果云网盘挂载**：原生 RFC 4918 `PROPFIND` 浏览与多配置管理，勾选多个云端文件一键推送至 16 线程高速下载引擎
  - **YouTube / 视频播放列表批量解析 + 字幕与封面**：支持识别播放列表并勾选所需集数一键批量入队，支持同时保存中英双语 `.srt` 字幕与 `.jpg` 封面图
- **内置种子聚合搜索 + 实时 Tracker 活种过滤与磁力验活（v0.6.10 新增）**
  - 新增黑金 **「磁力搜索」** 页面：输入关键词一键并发搜索内置公开合规档案库（Internet Archive / Academic Torrents / FOSS Torrents）以及你自定义接入的 **Torznab（Jackett / Prowlarr）/ RSS / JSON** 规则源，自动按 `info_hash` 去重合并
  - 内置纯 Rust **BEP-15 UDP（单包 64 哈希批量探测）+ BEP-48 HTTP/HTTPS `/scrape`** 实时 Tracker 验活引擎，自动检测每个磁力的真实在线做种数、**一键屏蔽 0 做种死种**，点击「一键高速下载」时自动注入最快响应 Tracker 秒速起跑；另附「磁力批量验活」面板
- **全局极限吞吐架构升级（v0.6.8 核心提速）**
  - **单句柄双缓冲异步位置写盘**：全局仅打开 1 个操作系统文件句柄（彻底消除每 8 MiB 分片反复开关句柄导致的 Windows Defender 扫描风暴），后台独立位置写盘线程（`seek_write` / `pwrite`）与内存缓冲区复用池让网络收包永不等待磁盘回写，默认写盘缓存提升至 128 MiB
  - **HTTP/1.1 Keep-Alive 零慢启动复用**：在 8 MiB 防限速子分片读满后主动排空 EOF，让 hyper 将已拉满拥塞窗口（cwnd）的热 TCP+TLS 连接直接归还连接池，彻底消除每 8 MiB 重新握手与 TCP 慢启动；尾部动态窃取收紧至 512 KiB，宽带慢连接换线提速至 9 秒触发（阈值升至 512 KB/s）
  - **YouTube 0ms 零 RTT 直连起速 + 浏览自动预热 + 最高 32 线程**：已知大小的 `googlevideo.com` 流跳过二次探测直接并发拉取，浏览 YouTube 视频停留 1.4 秒即自动静默后台预解析，点击下载即刻满速起跑
  - **HLS 零碎文件流式顺序拼装 + DASH 音画双轨同步 + `aria2c` 千兆调优**：HLS 改为 32 并发工作池 + 12 秒单分片超时快切 + 内存有序流式直写单文件（告别上千临时碎文件）；B站/DASH 音频轨与视频轨同步并行下载；`aria2c` peer 提速上限升至 100M 并开启 BEP-19 16 线程 WebSeed 与 Release Thin-LTO 编译优化
- **磁力/BT 极速解析 + `InfoHash is already registered` 彻底根治（v0.6.7 核心修复）**
  - 修复 `aria2.unpause` 活跃误判、`aria2.session` 启动残留孤儿 GID 与删除任务漏清子 GID 导致的 `InfoHash ... is already registered.` 死锁报错，重复添加/重试/重启全面自愈零冲突（兼容 40 位十六进制与 32 位 Base32 磁力哈希）
  - 放宽 BT 协议握手为高兼容 MSE/PE 优先加密（不再因强制 RC4 拒连 50%~80% 普通节点），新增多源 HTTPS 加密 `.torrent` 元数据缓存并发竞速（自动走系统代理并校验 `info_hash`，热门磁力 1 秒出目录）+ 每次任务显式注入全部 60+ 实时公共 Tracker + `router.bittorrent.com` DHT 引导
- **YouTube 极速解析 + 并行直链加速引擎（v0.6.6 核心提速）**
  - 自动升级 Windows 免解压高速版 `yt-dlp_win.zip`（消除 PyInstaller 每次冷启动解压与 Defender 扫描，启动从 ~5 秒降至 ~0.3 秒）+ 10 分钟解析缓存去重秒开 + `--force-ipv4` / 跳过冗余多语言字幕
  - 解析出真实 `googlevideo.com` 音视频流后，直接交由 PikRush **Rust 并行 HTTP/1.1 独立多 TCP 引擎**同时拉取视频 + 音频，**每个分片请求严格限流在 8 MiB 内**（精准规避 YouTube 10 MiB 单请求限速悬崖），支持动态偷取、慢连踢换、分段黑金进度条、断点续传与 `ffmpeg` 无损音画封装
- **IDM/MDM 同款后置接管 + 网页跳转页防误下护盾**
  - 独立扩展完全对齐 IDM/MDM 原理：不提前劫持蓝奏云 `developer4.lanrar.com/file/?...` 等 HTML/JS 跳转页，等浏览器执行完跳转到达真实大文件 CDN（如 45.4 MB `webgetstore.com/...exe?fn=...`）后，在 `chrome.downloads.onDeterminingFilename` 精准接管并自动关闭多余跳转标签页，黑金确认弹窗直接显示真实文件大小与文件名
  - Rust 下载核心新增 `Content-Type: text/html` 误下拦截护盾，杜绝把几 KB 的中转 HTML 网页误保存成 `.exe`
- **YouTube 4K/1080P/M4A 抗风控解析 + 中文 Windows 零乱码修复**
  - 强制 `PYTHONUTF8=1` + `--encoding utf-8` + 无损字节行读取，彻底兼容中文路径与弯引号；过滤油猴不完整 `document.cookie`，支持脚本猫 `GM_cookie` / 独立扩展自动同步完整 HttpOnly Cookie，内置多线路抗风控回退与「引擎设置」导入 `cookies.txt`
  - 首次配置 YouTube 引擎时 Windows `ffmpeg` 仅 29.5 MB（8 线程下载并实时显示 MB/%），持久化 `--cache-dir` 让后续解析提速 3×
- **单 RTT 极速解析 + IDM/MDM 同款 HTTP/1.1 独立多 TCP 并发引擎**
  - 探测阶段跳过冗余 `HEAD`，单次 `GET Range: bytes=0-0` 完成大小/断点/文件名解析并复用热连接直入首分片
  - 强制独立多 TCP 管道（16～32 线程 = 16～32 条独立 TCP 连接），消除 HTTP/2 单连接复用在高延迟跨境链路下的队头阻塞；Windows NTFS 自动启用 `FSCTL_SET_SPARSE` 稀疏文件标记 + 慢连接换线 + 动态窃取
  - 内置 4 级防 403 自动恢复机制（含国内英伟达 `cn.download.nvidia.cn` 403 根治）+ 自动跟随系统代理 + 重复链接智能弹窗
- **应用内一键在线升级（热更新） & 内置 aria2 强力 BT 内核**
  - 默认启用智能优先 MSE/PE 加密 + 在线 `.torrent` 秒解缓存 + 双栈 DHT + 自动同步公共 Tracker + 种子内勾选部分文件
- **浏览器嗅探与接管（独立扩展 + 油猴脚本）**
  - [browser-extension/](browser-extension/)：完整独立 Manifest V3 扩展包（v0.7.0，推荐——支持与 IDM/MDM 同款的蓝奏云/网盘 302 后置真实直链接管 + YouTube 自动预热）
  - [userscript/pikrush-helper.user.js](userscript/pikrush-helper.user.js)：配合正版「篡改猴/脚本猫」免开发者模式即装即用（v0.7.0，专攻视频嗅探 + 自动预热 + 真实直链/磁力接管）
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
