import React, { useEffect, useState } from "react";
import {
  AlertCircle,
  CheckCircle2,
  ChevronRight,
  Download,
  FolderOpen,
  Gauge,
  Globe,
  HardDrive,
  Magnet,
  RefreshCw,
  Save,
  Search,
  Sparkles,
} from "lucide-react";
import { api, formatBytes, formatSpeed, isTauriRuntime } from "../api";
import type {
  EngineSettings,
  GlobalStats,
  PanTestConnectionResponse,
  UpdateCheckResult,
  UpdateProgressEvent,
} from "../types";

interface SettingsViewProps {
  settings: EngineSettings | null;
  stats?: GlobalStats | null;
  onSaved: (next: EngineSettings) => void;
  onError: (msg: string) => void;
  updateInfo: UpdateCheckResult | null;
  updateProgress: UpdateProgressEvent | null;
  checkingUpdate: boolean;
  onCheckUpdates: () => void;
  onInstallUpdate: () => void;
}

export const SettingsView: React.FC<SettingsViewProps> = ({
  settings,
  stats,
  onSaved,
  onError,
  updateInfo,
  updateProgress,
  checkingUpdate,
  onCheckUpdates,
  onInstallUpdate,
}) => {
  const [form, setForm] = useState<EngineSettings | null>(settings);
  const [saving, setSaving] = useState(false);
  const [testingSearch, setTestingSearch] = useState(false);
  const [searchTestResult, setSearchTestResult] = useState<
    | { ok: true; data: PanTestConnectionResponse }
    | { ok: false; message: string }
    | null
  >(null);

  useEffect(() => {
    if (settings) setForm(settings);
  }, [settings]);

  if (!form) {
    return (
      <div className="settings-scroll">
        <p style={{ color: "var(--text-muted)" }}>正在加载引擎配置...</p>
      </div>
    );
  }

  const dlLimitMb = Math.round((form.max_download_speed_bps / (1024 * 1024)) * 10) / 10;
  const ulLimitMb = Math.round((form.max_upload_speed_bps / (1024 * 1024)) * 10) / 10;

  const handleSave = async (e: React.FormEvent) => {
    e.preventDefault();
    setSaving(true);
    try {
      const updated = await api.updateSettings(form);
      onSaved(updated);
    } catch (err) {
      onError(err instanceof Error ? err.message : String(err));
    } finally {
      setSaving(false);
    }
  };

  const handlePickDir = async () => {
    const dir = await api.pickDirectory(form.download_dir, "选择下载保存目录");
    if (dir) setForm({ ...form, download_dir: dir });
  };

  const handlePickCacheDir = async () => {
    const dir = await api.pickDirectory(
      form.cache_dir || form.download_dir,
      "选择临时下载缓存目录"
    );
    if (dir) setForm({ ...form, cache_dir: dir });
  };

  const handlePickCookieFile = async () => {
    const file = await api.pickCookieFile("选择 YouTube cookies.txt 文件");
    if (file) setForm({ ...form, youtube_cookies_path: file });
  };

  const handleTestSearchGateway = async () => {
    setTestingSearch(true);
    setSearchTestResult(null);
    try {
      const res = await api.testSearchGateway({
        api_url: (form.search_api_url || "").trim(),
        app_key: (form.search_app_key || "").trim(),
        timeout_secs: Math.max(5, Math.min(120, Number(form.search_timeout_secs) || 30)),
      });
      setSearchTestResult({ ok: true, data: res });
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      setSearchTestResult({ ok: false, message: msg });
      onError(msg);
    } finally {
      setTestingSearch(false);
    }
  };

  return (
    <div className="settings-scroll">
      <form className="settings-container" onSubmit={handleSave}>
        <section className="settings-card">
          <h3>
            <HardDrive size={17} color="var(--accent)" />
            <span>存储、临时缓存与写入加速</span>
          </h3>

          <div className="field-group">
            <label className="field-label" htmlFor="set-download-dir">
              <span>默认下载目录</span>
            </label>
            <div className="input-row">
              <input
                id="set-download-dir"
                className="text-input mono"
                value={form.download_dir}
                onChange={(e) => setForm({ ...form, download_dir: e.target.value })}
              />
              {isTauriRuntime() && (
                <button type="button" className="ghost-btn" onClick={handlePickDir}>
                  <FolderOpen size={15} />
                  <span>选择</span>
                </button>
              )}
            </div>
          </div>

          <div className="field-group">
            <label className="field-label" htmlFor="set-cache-dir">
              <span>临时缓存目录（.pikrush.part / 视频分片缓存，可选）</span>
              <span style={{ fontSize: 11.5, color: "var(--text-muted)" }}>
                留空则存在下载目录；可指向高速 SSD 分区，下完后自动跨盘移入下载目录
              </span>
            </label>
            <div className="input-row">
              <input
                id="set-cache-dir"
                className="text-input mono"
                value={form.cache_dir || ""}
                placeholder="留空默认保存在下载目录（支持断点续传）"
                onChange={(e) => setForm({ ...form, cache_dir: e.target.value })}
              />
              {form.cache_dir && (
                <button
                  type="button"
                  className="ghost-btn"
                  onClick={() => setForm({ ...form, cache_dir: "" })}
                >
                  <span>恢复默认</span>
                </button>
              )}
              {isTauriRuntime() && (
                <button type="button" className="ghost-btn" onClick={handlePickCacheDir}>
                  <FolderOpen size={15} />
                  <span>选择</span>
                </button>
              )}
            </div>
          </div>

          <div className="two-col">
            <div className="field-group">
              <label className="field-label" htmlFor="set-disk-cache-mb">
                <span>内存写入缓存（平衡下载速度与磁盘 I/O）</span>
                <span className="mono">{form.disk_cache_mb || 64} MB</span>
              </label>
              <select
                id="set-disk-cache-mb"
                className="text-input"
                value={form.disk_cache_mb || 64}
                onChange={(e) =>
                  setForm({
                    ...form,
                    disk_cache_mb: Number(e.target.value) || 64,
                  })
                }
              >
                <option value={16}>16 MB（低内存占用）</option>
                <option value={32}>32 MB（均衡模式）</option>
                <option value={64}>64 MB（推荐 · 满速合并大块写入）</option>
                <option value={128}>128 MB（千兆宽带 / 机械硬盘防卡顿）</option>
                <option value={256}>256 MB（极速大缓存 · 最大化吞吐）</option>
              </select>
            </div>

            <div className="field-group">
              <label className="field-label" htmlFor="set-http-threads">
                <span>默认 HTTP 分片并发线程（含动态分片窃取）</span>
                <span className="mono">{form.http_threads} 线程</span>
              </label>
              <input
                id="set-http-threads"
                className="text-input mono"
                type="number"
                min={1}
                max={64}
                value={form.http_threads}
                onChange={(e) =>
                  setForm({
                    ...form,
                    http_threads: Math.max(1, Math.min(64, Number(e.target.value) || 16)),
                  })
                }
              />
            </div>
          </div>

          <div className="two-col">
            <div className="field-group">
              <label className="field-label" htmlFor="set-max-concurrent">
                <span>最大同时下载任务数</span>
                <span className="mono">{form.max_concurrent_downloads}</span>
              </label>
              <input
                id="set-max-concurrent"
                className="text-input mono"
                type="number"
                min={1}
                max={32}
                value={form.max_concurrent_downloads}
                onChange={(e) =>
                  setForm({
                    ...form,
                    max_concurrent_downloads: Math.max(1, Math.min(32, Number(e.target.value) || 1)),
                  })
                }
              />
            </div>

            <div className="field-group">
              <label className="field-label" htmlFor="set-max-retries">
                <span>网络中断自动重试次数</span>
                <span className="mono">{form.max_retries} 次</span>
              </label>
              <input
                id="set-max-retries"
                className="text-input mono"
                type="number"
                min={0}
                max={20}
                value={form.max_retries}
                onChange={(e) =>
                  setForm({
                    ...form,
                    max_retries: Math.max(0, Math.min(20, Number(e.target.value) || 0)),
                  })
                }
              />
            </div>
          </div>
        </section>

        <section className="settings-card">
          <h3>
            <Gauge size={17} color="var(--accent)" />
            <span>带宽与速率控制（默认不限速）</span>
          </h3>

          <div className="two-col">
            <div className="field-group">
              <label className="field-label" htmlFor="set-dl-limit">
                <span>全局下载限速 (MB/s，0 为不限速)</span>
              </label>
              <input
                id="set-dl-limit"
                className="text-input mono"
                type="number"
                step="0.5"
                min={0}
                value={dlLimitMb}
                onChange={(e) => {
                  const mb = Math.max(0, Number(e.target.value) || 0);
                  setForm({
                    ...form,
                    max_download_speed_bps: Math.round(mb * 1024 * 1024),
                  });
                }}
              />
            </div>

            <div className="field-group">
              <label className="field-label" htmlFor="set-ul-limit">
                <span>全局上传限速 (MB/s，0 为不限速)</span>
              </label>
              <input
                id="set-ul-limit"
                className="text-input mono"
                type="number"
                step="0.5"
                min={0}
                value={ulLimitMb}
                onChange={(e) => {
                  const mb = Math.max(0, Number(e.target.value) || 0);
                  setForm({
                    ...form,
                    max_upload_speed_bps: Math.round(mb * 1024 * 1024),
                  });
                }}
              />
            </div>
          </div>
        </section>

        <section className="settings-card">
          <h3>
            <Magnet size={17} color="var(--accent)" />
            <span>BitTorrent 加密内核与 Mainline DHT 网络</span>
          </h3>

          <div className="setting-row">
            <div className="setting-desc">
              <strong>启用内置 aria2 强力 BT 引擎（Motrix 同款，推荐）</strong>
              <span>采用独立 aria2c 引擎处理磁力与种子，支持双栈 DHT、PEX、LPD 与协议加密（重启生效）</span>
            </div>
            <label className="switch">
              <input
                type="checkbox"
                checked={form.use_aria2_bt}
                onChange={(e) => setForm({ ...form, use_aria2_bt: e.target.checked })}
              />
              <span className="switch-slider" />
            </label>
          </div>

          <div className="setting-row">
            <div className="setting-desc">
              <strong>优先开启 BT 协议加密（高兼容 MSE/PE 混淆防限速）</strong>
              <span>优先加密 BT 握手与流量绕开运营商限速，同时兼容所有普通做种节点，不再拒连冷门磁力（重启生效）</span>
            </div>
            <label className="switch">
              <input
                type="checkbox"
                checked={form.bt_force_encryption}
                disabled={!form.use_aria2_bt}
                onChange={(e) => setForm({ ...form, bt_force_encryption: e.target.checked })}
              />
              <span className="switch-slider" />
            </label>
          </div>

          <div className="setting-row">
            <div className="setting-desc">
              <strong>云端仅拉取种子元数据（省流量加速解析）</strong>
              <span>
                提交磁力链时优先借道云端秒拉几十 KB 的 .torrent 种子目录，正文数据 100% 走本地宽带；未命中或超时自动静默切回本地 DHT 解析
              </span>
            </div>
            <label className="switch">
              <input
                type="checkbox"
                checked={form.cloud_torrent_meta ?? true}
                onChange={(e) =>
                  setForm({ ...form, cloud_torrent_meta: e.target.checked })
                }
              />
              <span className="switch-slider" />
            </label>
          </div>

          <div className="setting-row">
            <div className="setting-desc">
              <strong>启用 Mainline DHT 自动去中心化寻源</strong>
              <span>无需手动配置 Tracker，自动通过全球 DHT 网络与本地持久化路由表发现磁力/种子节点（重启后生效）</span>
            </div>
            <label className="switch">
              <input
                type="checkbox"
                checked={form.enable_dht}
                onChange={(e) => setForm({ ...form, enable_dht: e.target.checked })}
              />
              <span className="switch-slider" />
            </label>
          </div>

          <div className="setting-row">
            <div className="setting-desc">
              <strong>启用 UPnP 端口自动映射</strong>
              <span>
                自动为本地 BT 监听端口申请路由器 TCP/UDP 映射；若路由器不支持或处于运营商大内网则静默降级，不阻塞下载
                {stats?.upnp_status ? (
                  <>
                    {" · "}
                    <span
                      style={{
                        color: stats.upnp_mapped ? "var(--success)" : "var(--text-secondary)",
                        fontWeight: 600,
                      }}
                    >
                      当前状态：{stats.upnp_status}
                    </span>
                  </>
                ) : null}
              </span>
            </div>
            <label className="switch">
              <input
                type="checkbox"
                checked={form.enable_upnp}
                onChange={(e) => setForm({ ...form, enable_upnp: e.target.checked })}
              />
              <span className="switch-slider" />
            </label>
          </div>

          <div className="setting-row">
            <div className="setting-desc">
              <strong>后台自动同步公共加速节点（免手动维护）</strong>
              <span>启动时自动合并内置与云端实时高可用公共 Tracker，配合 IPv6 + DHT 双栈寻源</span>
            </div>
            <label className="switch">
              <input
                type="checkbox"
                checked={form.auto_sync_trackers}
                onChange={(e) =>
                  setForm({ ...form, auto_sync_trackers: e.target.checked })
                }
              />
              <span className="switch-slider" />
            </label>
          </div>

          <div className="field-group">
            <label className="field-label" htmlFor="set-bt-proxy">
              <span>网络代理地址（默认自动跟随系统代理，留空即可）</span>
              <span style={{ fontSize: 11.5, color: "var(--text-muted)" }}>
                HTTP / YouTube 默认自动读取 Windows/macOS 系统代理（Clash / v2rayN 免配置即加速）；填写后强制 HTTP / YouTube / BT 全部走该代理
              </span>
            </label>
            <input
              id="set-bt-proxy"
              className="text-input mono"
              type="text"
              placeholder="留空自动跟随系统代理；或填 http://127.0.0.1:7890"
              value={form.bt_proxy_url || ""}
              onChange={(e) => setForm({ ...form, bt_proxy_url: e.target.value })}
            />
          </div>

          <div className="setting-row">
            <div className="setting-desc">
              <strong>下载完成后继续做种</strong>
              <span>关闭后任务下完即自动停止上传，节省本地上行带宽</span>
            </div>
            <label className="switch">
              <input
                type="checkbox"
                checked={form.seed_after_complete}
                onChange={(e) =>
                  setForm({ ...form, seed_after_complete: e.target.checked })
                }
              />
              <span className="switch-slider" />
            </label>
          </div>
        </section>

        <section className="settings-card">
          <h3>
            <Globe size={17} color="var(--accent)" />
            <span>Cloudflare 免费海外直链加速（16 线程中转）</span>
          </h3>

          <div className="field-group">
            <label className="field-label" htmlFor="set-cf-url">
              <span>Cloudflare Worker 加速地址</span>
              <span style={{ fontSize: 11.5, color: "var(--text-muted)" }}>
                部署 cloudflare-worker/worker.js 后粘贴到此，留空不启用
              </span>
            </label>
            <input
              id="set-cf-url"
              className="text-input mono"
              type="url"
              placeholder="例如: https://pikrush-boost.your-subdomain.workers.dev"
              value={form.cf_worker_url || ""}
              onChange={(e) => setForm({ ...form, cf_worker_url: e.target.value })}
            />
          </div>

          <div className="two-col">
            <div className="field-group">
              <label className="field-label" htmlFor="set-cf-mode">
                <span>直链加速范围</span>
              </label>
              <select
                id="set-cf-mode"
                className="text-input"
                value={form.cf_worker_mode || "domains"}
                onChange={(e) =>
                  setForm({
                    ...form,
                    cf_worker_mode: e.target.value as "off" | "domains" | "all",
                  })
                }
              >
                <option value="domains">仅加速指定海外域名（推荐）</option>
                <option value="all">加速所有外部 HTTP/HTTPS 直链</option>
                <option value="off">暂时关闭加速</option>
              </select>
            </div>

            <div className="field-group">
              <label className="field-label" htmlFor="set-cf-token">
                <span>私密访问口令 AUTH_TOKEN（可选）</span>
              </label>
              <input
                id="set-cf-token"
                className="text-input mono"
                type="password"
                placeholder="与 Worker 环境变量 AUTH_TOKEN 一致"
                value={form.cf_worker_token || ""}
                onChange={(e) => setForm({ ...form, cf_worker_token: e.target.value })}
              />
            </div>
          </div>

          <div className="field-group">
            <label className="field-label" htmlFor="set-cf-domains">
              <span>海外加速域名列表（逗号分隔，自动匹配子域名）</span>
            </label>
            <textarea
              id="set-cf-domains"
              className="text-input mono"
              rows={3}
              style={{ resize: "vertical", minHeight: 68, paddingTop: 8, paddingBottom: 8 }}
              disabled={form.cf_worker_mode !== "domains"}
              value={form.cf_worker_domains || ""}
              onChange={(e) => setForm({ ...form, cf_worker_domains: e.target.value })}
            />
          </div>
        </section>

        <section className="settings-card">
          <h3>
            <FolderOpen size={17} color="var(--accent)" />
            <span>桌面常驻与剪贴板监听</span>
          </h3>

          <div className="setting-row">
            <div className="setting-desc">
              <strong>200ms 极速监听剪贴板下载链接 / 磁力链</strong>
              <span>复制直链（.exe/.zip/.mp4/驱动/GitHub 发行版）、magnet:?、40 位 InfoHash、.torrent 或迅雷链时毫秒级捕获</span>
            </div>
            <label className="switch">
              <input
                type="checkbox"
                checked={form.clipboard_monitor}
                onChange={(e) =>
                  setForm({ ...form, clipboard_monitor: e.target.checked })
                }
              />
              <span className="switch-slider" />
            </label>
          </div>

          <div className="setting-row">
            <div className="setting-desc">
              <strong>检测到链接时自动呼出窗口并弹窗</strong>
              <span>即使窗口隐藏在系统托盘中，复制磁力链也会自动弹出快速下载窗口</span>
            </div>
            <label className="switch">
              <input
                type="checkbox"
                checked={form.clipboard_auto_popup}
                disabled={!form.clipboard_monitor}
                onChange={(e) =>
                  setForm({ ...form, clipboard_auto_popup: e.target.checked })
                }
              />
              <span className="switch-slider" />
            </label>
          </div>

          <div className="setting-row">
            <div className="setting-desc">
              <strong>关闭主窗口时最小化到系统托盘常驻</strong>
              <span>点击窗口关闭按钮不中断下载，保持后台运行；可从托盘右键菜单彻底退出</span>
            </div>
            <label className="switch">
              <input
                type="checkbox"
                checked={form.minimize_to_tray_on_close}
                onChange={(e) =>
                  setForm({ ...form, minimize_to_tray_on_close: e.target.checked })
                }
              />
              <span className="switch-slider" />
            </label>
          </div>
        </section>

        <section className="settings-card">
          <h3>
            <Globe size={17} color="var(--accent)" />
            <span>YouTube 高清解析与登录态（解决代理节点人机验证）</span>
          </h3>

          <div className="field-group">
            <label className="field-label" htmlFor="set-yt-cookies">
              <span>YouTube cookies.txt 路径（可选）</span>
              <span style={{ fontSize: 11.5, color: "var(--text-muted)" }}>
                使用 PikRush 独立扩展或脚本猫时会自动同步完整登录态；若仍遇代理节点人机验证，可导入浏览器导出的 cookies.txt
              </span>
            </label>
            <div className="input-row">
              <input
                id="set-yt-cookies"
                className="text-input mono"
                type="text"
                placeholder="留空自动解析（如遇代理节点风控，点右侧选择 cookies.txt）"
                value={form.youtube_cookies_path || ""}
                onChange={(e) =>
                  setForm({ ...form, youtube_cookies_path: e.target.value })
                }
              />
              {isTauriRuntime() && (
                <button
                  type="button"
                  className="ghost-btn"
                  onClick={handlePickCookieFile}
                >
                  <FolderOpen size={15} />
                  <span>选择文件</span>
                </button>
              )}
              {form.youtube_cookies_path && (
                <button
                  type="button"
                  className="ghost-btn"
                  onClick={() => setForm({ ...form, youtube_cookies_path: "" })}
                >
                  <span>清除</span>
                </button>
              )}
            </div>
          </div>

          <div className="field-group">
            <label className="field-label" htmlFor="set-yt-browser">
              <span>浏览器登录态自动回退</span>
              <span style={{ fontSize: 11.5, color: "var(--text-muted)" }}>
                当代理节点被 YouTube 拦截时尝试读取指定浏览器 Cookie（Windows 下推荐 Firefox 或直接导入 cookies.txt）
              </span>
            </label>
            <select
              id="set-yt-browser"
              className="text-input"
              value={form.youtube_cookies_browser || "auto"}
              onChange={(e) =>
                setForm({
                  ...form,
                  youtube_cookies_browser: e.target.value as EngineSettings["youtube_cookies_browser"],
                })
              }
            >
              <option value="auto">自动（智能切换免验证线路 + 检测 Firefox）</option>
              <option value="none">不自动读取浏览器</option>
              <option value="firefox">Firefox</option>
              <option value="edge">Microsoft Edge</option>
              <option value="chrome">Google Chrome</option>
            </select>
          </div>
        </section>

        <section className="settings-card">
          <h3>
            <HardDrive size={17} color="var(--accent)" />
            <span>Windows 深度集成与下载后自动化</span>
          </h3>

          <div className="setting-row">
            <div className="setting-desc">
              <strong>开机静默自启到系统托盘（Windows）</strong>
              <span>开机后自动在右下角托盘静默待命，浏览器点下载直接毫秒接管（无需管理员权限）</span>
            </div>
            <label className="switch">
              <input
                type="checkbox"
                checked={Boolean(form.auto_start_windows)}
                onChange={(e) =>
                  setForm({ ...form, auto_start_windows: e.target.checked })
                }
              />
              <span className="switch-slider" />
            </label>
          </div>

          <div className="setting-row">
            <div className="setting-desc">
              <strong>关联系统 magnet: 磁力链接与 .torrent 双击打开</strong>
              <span>浏览器点磁力链或资源管理器双击 .torrent 时自动唤醒已有 PikRush 窗口并选文件下载</span>
            </div>
            <label className="switch">
              <input
                type="checkbox"
                checked={Boolean(form.register_bt_protocols)}
                onChange={(e) =>
                  setForm({ ...form, register_bt_protocols: e.target.checked })
                }
              />
              <span className="switch-slider" />
            </label>
          </div>

          <div className="setting-row">
            <div className="setting-desc">
              <strong>按文件类型自动分类存放（IDM 同款）</strong>
              <span>自动按后缀归档到 安装包/、视频/、音频/、压缩包/、文档/、图片/ 子目录</span>
            </div>
            <label className="switch">
              <input
                type="checkbox"
                checked={Boolean(form.auto_categorize)}
                onChange={(e) =>
                  setForm({ ...form, auto_categorize: e.target.checked })
                }
              />
              <span className="switch-slider" />
            </label>
          </div>

          <div className="setting-row">
            <div className="setting-desc">
              <strong>下载前自动检查磁盘剩余空间</strong>
              <span>开始大文件/种子前预检目标盘与缓存盘剩余空间，不足时提前预警拦截</span>
            </div>
            <label className="switch">
              <input
                type="checkbox"
                checked={form.disk_space_check !== false}
                onChange={(e) =>
                  setForm({ ...form, disk_space_check: e.target.checked })
                }
              />
              <span className="switch-slider" />
            </label>
          </div>

          <div className="setting-row">
            <div className="setting-desc">
              <strong>ZIP 压缩包下载完成后自动安全解压</strong>
              <span>自动将下载完成的 .zip 解压到同名文件夹（内置 Zip-Slip 路径安全防护）</span>
            </div>
            <label className="switch">
              <input
                type="checkbox"
                checked={Boolean(form.auto_extract_zip)}
                onChange={(e) =>
                  setForm({ ...form, auto_extract_zip: e.target.checked })
                }
              />
              <span className="switch-slider" />
            </label>
          </div>

          <div className="setting-row">
            <div className="setting-desc">
              <strong>下载完成桌面通知与清脆提示音</strong>
              <span>文件下完后触发系统提醒并播放轻柔提示音</span>
            </div>
            <div style={{ display: "flex", alignItems: "center", gap: 14 }}>
              <label style={{ display: "inline-flex", alignItems: "center", gap: 5, fontSize: 12 }}>
                <input
                  type="checkbox"
                  checked={form.notify_on_complete !== false}
                  onChange={(e) =>
                    setForm({ ...form, notify_on_complete: e.target.checked })
                  }
                  style={{ accentColor: "var(--accent)" }}
                />
                <span>通知</span>
              </label>
              <label style={{ display: "inline-flex", alignItems: "center", gap: 5, fontSize: 12 }}>
                <input
                  type="checkbox"
                  checked={form.sound_on_complete !== false}
                  onChange={(e) =>
                    setForm({ ...form, sound_on_complete: e.target.checked })
                  }
                  style={{ accentColor: "var(--accent)" }}
                />
                <span>提示音</span>
              </label>
            </div>
          </div>

          <div className="setting-row">
            <div className="setting-desc">
              <strong>YouTube 默认顺带下载中英字幕（.srt）与封面图</strong>
              <span>新建视频任务时默认勾选字幕与封面（也可在新建弹窗按单任务随时开关）</span>
            </div>
            <div style={{ display: "flex", alignItems: "center", gap: 14 }}>
              <label style={{ display: "inline-flex", alignItems: "center", gap: 5, fontSize: 12 }}>
                <input
                  type="checkbox"
                  checked={Boolean(form.download_subtitles)}
                  onChange={(e) =>
                    setForm({ ...form, download_subtitles: e.target.checked })
                  }
                  style={{ accentColor: "var(--accent)" }}
                />
                <span>中英字幕</span>
              </label>
              <label style={{ display: "inline-flex", alignItems: "center", gap: 5, fontSize: 12 }}>
                <input
                  type="checkbox"
                  checked={Boolean(form.embed_thumbnail)}
                  onChange={(e) =>
                    setForm({ ...form, embed_thumbnail: e.target.checked })
                  }
                  style={{ accentColor: "var(--accent)" }}
                />
                <span>封面图</span>
              </label>
            </div>
          </div>

          <div className="settings-two-col">
            <div className="field-group">
              <label className="field-label" htmlFor="set-quiet-mb">
                <span>顶栏「低干扰限速」目标速率（MB/s）</span>
              </label>
              <input
                id="set-quiet-mb"
                className="text-input mono"
                type="number"
                min={0.5}
                max={200}
                step={0.5}
                value={Number(((form.quiet_mode_speed_bps || 2 * 1024 * 1024) / (1024 * 1024)).toFixed(1))}
                onChange={(e) => {
                  const mb = Math.max(0.5, Number(e.target.value) || 2);
                  setForm({ ...form, quiet_mode_speed_bps: Math.round(mb * 1024 * 1024) });
                }}
              />
            </div>

            <div className="field-group">
              <label className="field-label" htmlFor="set-post-action">
                <span>全部任务完成后默认动作</span>
              </label>
              <select
                id="set-post-action"
                className="text-input"
                value={form.post_complete_action || "none"}
                onChange={(e) =>
                  setForm({
                    ...form,
                    post_complete_action: e.target.value as "none" | "sleep" | "shutdown",
                  })
                }
              >
                <option value="none">无操作（仅通知）</option>
                <option value="sleep">60 秒倒计时后自动睡眠</option>
                <option value="shutdown">60 秒倒计时后自动关机</option>
              </select>
            </div>
          </div>
        </section>

        <section className="settings-card">
          <h3>
            <Sparkles size={17} color="var(--accent)" />
            <span>在线热更新与版本管理（当前 v1.0.5）</span>
          </h3>

          <div className="setting-row">
            <div className="setting-desc">
              <strong>启动时自动检查 GitHub Releases 新版本</strong>
              <span>发现新版本后在顶部提示，支持应用内多线程高速下载并一键覆盖升级</span>
            </div>
            <label className="switch">
              <input
                type="checkbox"
                checked={form.auto_check_updates !== false}
                onChange={(e) =>
                  setForm({ ...form, auto_check_updates: e.target.checked })
                }
              />
              <span className="switch-slider" />
            </label>
          </div>

          <div className="field-group">
            <label className="field-label" htmlFor="set-update-repo">
              <span>在线更新源仓库（GitHub owner/repo）</span>
              <span style={{ fontSize: 11.5, color: "var(--text-muted)" }}>
                如已配置 Cloudflare Worker，检查与拉取更新包会自动走加速线路
              </span>
            </label>
            <input
              id="set-update-repo"
              className="text-input mono"
              type="text"
              placeholder="kaiyang-gif/pikrush"
              value={form.update_repo || "kaiyang-gif/pikrush"}
              onChange={(e) => setForm({ ...form, update_repo: e.target.value })}
            />
          </div>

          <div
            style={{
              display: "flex",
              alignItems: "center",
              justifyContent: "space-between",
              gap: 12,
              flexWrap: "wrap",
              padding: "10px 12px",
              borderRadius: 10,
              background: "var(--bg-app)",
              border: "1px solid var(--border)",
            }}
          >
            <div style={{ fontSize: 12.5, color: "var(--text-secondary)" }}>
              {updateProgress ? (
                <span style={{ color: "var(--accent-bright)" }}>
                  {updateProgress.message}
                  {updateProgress.speed_bps > 0
                    ? ` · ${formatSpeed(updateProgress.speed_bps)}`
                    : ""}
                </span>
              ) : updateInfo ? (
                updateInfo.has_update ? (
                  <span>
                    发现新版本{" "}
                    <strong style={{ color: "var(--accent-bright)" }}>
                      v{updateInfo.latest_version}
                    </strong>
                    {updateInfo.asset_size > 0
                      ? `（${formatBytes(updateInfo.asset_size)}）`
                      : ""}
                  </span>
                ) : (
                  <span>当前已是最新版本（v{updateInfo.current_version}）</span>
                )
              ) : (
                <span>点击右侧按钮检查在线最新版本</span>
              )}
            </div>

            <div style={{ display: "flex", alignItems: "center", gap: 8 }}>
              <button
                type="button"
                className="ghost-btn"
                disabled={checkingUpdate || Boolean(updateProgress && updateProgress.stage === "downloading")}
                onClick={onCheckUpdates}
              >
                <RefreshCw size={14} />
                <span>{checkingUpdate ? "检查中..." : "检查更新"}</span>
              </button>
              {updateInfo?.has_update && updateInfo.download_url && isTauriRuntime() && (
                <button
                  type="button"
                  className="primary-btn"
                  disabled={Boolean(updateProgress && updateProgress.stage === "downloading")}
                  onClick={onInstallUpdate}
                >
                  <Download size={14} />
                  <span>立即在线升级</span>
                </button>
              )}
            </div>
          </div>
        </section>

        <details className="settings-card adv-details">
          <summary className="adv-summary">
            <span className="adv-summary-left">
              <Search size={16} color="var(--accent)" />
              <span>高级：自定义搜索 API</span>
              <span className="adv-summary-hint">默认开箱即用，无需配置</span>
            </span>
            <ChevronRight size={16} className="adv-chevron" />
          </summary>

          <div className="adv-body">
            <div className="field-group">
              <label className="field-label" htmlFor="set-search-api-url">
                <span>自定义搜索网关地址（可选）</span>
                <span style={{ fontSize: 11.5, color: "var(--text-muted)" }}>
                  留空则使用内置默认网关；如自建网关可在此填写完整 POST 搜索地址
                </span>
              </label>
              <input
                id="set-search-api-url"
                className="text-input mono"
                type="url"
                placeholder="留空使用默认搜索网关"
                value={form.search_api_url ?? ""}
                onChange={(e) => {
                  setSearchTestResult(null);
                  setForm({ ...form, search_api_url: e.target.value });
                }}
              />
            </div>

            <div className="two-col">
              <div className="field-group">
                <label className="field-label" htmlFor="set-search-app-key">
                  <span>自定义 App Key（可选）</span>
                  <span style={{ fontSize: 11.5, color: "var(--text-muted)" }}>
                    留空使用内置密钥，绝不在日志或报错中回显
                  </span>
                </label>
                <input
                  id="set-search-app-key"
                  className="text-input mono"
                  type="password"
                  autoComplete="off"
                  placeholder="留空使用内置客户端 Key"
                  value={form.search_app_key ?? ""}
                  onChange={(e) => {
                    setSearchTestResult(null);
                    setForm({ ...form, search_app_key: e.target.value });
                  }}
                />
              </div>

              <div className="field-group">
                <label className="field-label" htmlFor="set-search-timeout">
                  <span>请求超时时间（秒）</span>
                  <span className="mono">{form.search_timeout_secs || 30} 秒</span>
                </label>
                <input
                  id="set-search-timeout"
                  className="text-input mono"
                  type="number"
                  min={5}
                  max={120}
                  value={form.search_timeout_secs ?? 30}
                  onChange={(e) =>
                    setForm({
                      ...form,
                      search_timeout_secs: Math.max(
                        5,
                        Math.min(120, Number(e.target.value) || 30)
                      ),
                    })
                  }
                />
              </div>
            </div>

            <div style={{ display: "flex", alignItems: "center", justifyContent: "space-between", gap: 10, flexWrap: "wrap" }}>
              <span style={{ fontSize: 12, color: "var(--text-muted)" }}>
                可使用当前表单参数验证网关连通性（测试不会暴露密钥）
              </span>
              <button
                id="btn-test-search-gateway"
                type="button"
                className="ghost-btn"
                disabled={testingSearch}
                onClick={() => void handleTestSearchGateway()}
              >
                <RefreshCw size={14} className={testingSearch ? "spin" : ""} />
                <span>{testingSearch ? "测试连接中..." : "测试连接"}</span>
              </button>
            </div>

            {searchTestResult && (
              <div
                className={`ps-test-feedback ${searchTestResult.ok ? "ok" : "err"}`}
                role="status"
              >
                {searchTestResult.ok ? (
                  <>
                    <CheckCircle2 size={15} />
                    <span>
                      {searchTestResult.data.message}（耗时 {searchTestResult.data.elapsed_ms} ms）
                    </span>
                  </>
                ) : (
                  <>
                    <AlertCircle size={15} />
                    <span>{searchTestResult.message}</span>
                  </>
                )}
              </div>
            )}
          </div>
        </details>

        <div style={{ display: "flex", justifyContent: "flex-end" }}>
          <button id="btn-save-settings" type="submit" className="primary-btn" disabled={saving}>
            <Save size={15} />
            <span>{saving ? "保存中..." : "保存并立即应用"}</span>
          </button>
        </div>
      </form>
    </div>
  );
};
