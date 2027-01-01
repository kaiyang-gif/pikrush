import React from "react";
import {
  AlertTriangle,
  ArrowDown,
  ArrowUp,
  CheckCircle2,
  Cloud,
  Compass,
  Download,
  HardDrive,
  Layers,
  PauseCircle,
  Plus,
  Settings,
} from "lucide-react";
import { formatBytes, formatSpeed } from "../api";
import logoImg from "../assets/logo.png";
import type { GlobalStats, NavFilter } from "../types";

interface SidebarProps {
  activeNav: NavFilter;
  onSelectNav: (nav: NavFilter) => void;
  onOpenNewTask: () => void;
  stats: GlobalStats;
  totalTasks: number;
  speedHistory: number[];
}

export const Sidebar: React.FC<SidebarProps> = React.memo(({
  activeNav,
  onSelectNav,
  onOpenNewTask,
  stats,
  totalTasks,
  speedHistory,
}) => {
  const activeTotal = stats.active_count + stats.queued_count;

  const maxVal = Math.max(...speedHistory, 1024 * 128);
  const w = 210;
  const h = 34;
  const points = speedHistory.map((v, i) => {
    const x = (i / Math.max(speedHistory.length - 1, 1)) * w;
    const y = h - Math.max(2, (v / maxVal) * (h - 6));
    return `${x.toFixed(1)},${y.toFixed(1)}`;
  });
  const linePath = points.length > 1 ? `M ${points.join(" L ")}` : "";
  const areaPath =
    points.length > 1 ? `M 0,${h} L ${points.join(" L ")} L ${w},${h} Z` : "";

  return (
    <aside className="sidebar" aria-label="主导航">
      <div className="brand-row" data-tauri-drag-region>
        <img
          src={logoImg}
          alt="PikRush"
          className="brand-logo-img"
          draggable={false}
          data-tauri-drag-region
        />
        <span className="brand-name" data-tauri-drag-region>
          PikRush
        </span>
      </div>

      <button
        id="btn-new-download"
        className="new-task-btn"
        onClick={onOpenNewTask}
        title="新建下载任务 (Ctrl/Cmd + N)"
      >
        <Plus size={18} strokeWidth={2.6} />
        <span>新建下载</span>
      </button>

      <nav className="nav-section">
        <button
          id="nav-all"
          className={`nav-item ${activeNav === "all" ? "active" : ""}`}
          onClick={() => onSelectNav("all")}
        >
          <span className="nav-item-left">
            <Layers size={16} />
            <span>全部任务</span>
          </span>
          <span className="nav-badge mono">{totalTasks}</span>
        </button>

        <button
          id="nav-active"
          className={`nav-item ${activeNav === "active" ? "active" : ""}`}
          onClick={() => onSelectNav("active")}
        >
          <span className="nav-item-left">
            <Download size={16} />
            <span>正在下载</span>
          </span>
          <span className="nav-badge mono">{activeTotal}</span>
        </button>

        <button
          id="nav-paused"
          className={`nav-item ${activeNav === "paused" ? "active" : ""}`}
          onClick={() => onSelectNav("paused")}
        >
          <span className="nav-item-left">
            <PauseCircle size={16} />
            <span>已暂停</span>
          </span>
          <span className="nav-badge mono">{stats.paused_count}</span>
        </button>

        <button
          id="nav-completed"
          className={`nav-item ${activeNav === "completed" ? "active" : ""}`}
          onClick={() => onSelectNav("completed")}
        >
          <span className="nav-item-left">
            <CheckCircle2 size={16} />
            <span>已完成</span>
          </span>
          <span className="nav-badge mono">{stats.completed_count}</span>
        </button>

        <button
          id="nav-error"
          className={`nav-item ${activeNav === "error" ? "active" : ""}`}
          onClick={() => onSelectNav("error")}
        >
          <span className="nav-item-left">
            <AlertTriangle size={16} />
            <span>异常重试</span>
          </span>
          <span className="nav-badge mono">{stats.error_count}</span>
        </button>

        <div className="nav-divider" />

        <button
          id="nav-search"
          className={`nav-item ${activeNav === "search" ? "active" : ""}`}
          onClick={() => onSelectNav("search")}
        >
          <span className="nav-item-left">
            <Compass size={16} />
            <span>磁力搜索</span>
          </span>
          <span className="nav-badge nav-badge-gold">活种</span>
        </button>

        <button
          id="nav-webdav"
          className={`nav-item ${activeNav === "webdav" ? "active" : ""}`}
          onClick={() => onSelectNav("webdav")}
        >
          <span className="nav-item-left">
            <Cloud size={16} />
            <span>网盘挂载</span>
          </span>
          <span className="nav-badge nav-badge-gold">NAS</span>
        </button>

        <button
          id="nav-settings"
          className={`nav-item ${activeNav === "settings" ? "active" : ""}`}
          onClick={() => onSelectNav("settings")}
        >
          <span className="nav-item-left">
            <Settings size={16} />
            <span>引擎设置</span>
          </span>
        </button>
      </nav>

      <div className="telemetry-card">
        <div className="telemetry-speeds">
          <div className="speed-metric">
            <span className="speed-label">
              <ArrowDown size={12} /> 下载
            </span>
            <span className="speed-val down mono">{formatSpeed(stats.download_speed)}</span>
          </div>
          <div className="speed-metric">
            <span className="speed-label">
              <ArrowUp size={12} /> 上传
            </span>
            <span className="speed-val up mono">{formatSpeed(stats.upload_speed)}</span>
          </div>
        </div>

        <div className="sparkline-box" aria-hidden="true">
          <svg viewBox={`0 0 ${w} ${h}`} width="100%" height="100%" preserveAspectRatio="none">
            <defs>
              <linearGradient id="speedGrad" x1="0" y1="0" x2="0" y2="1">
                <stop offset="0%" stopColor="var(--accent)" stopOpacity="0.34" />
                <stop offset="100%" stopColor="var(--accent)" stopOpacity="0.02" />
              </linearGradient>
            </defs>
            {areaPath && <path d={areaPath} fill="url(#speedGrad)" />}
            {linePath && (
              <path
                d={linePath}
                fill="none"
                stroke="var(--accent-bright)"
                strokeWidth="1.8"
                strokeLinecap="round"
                strokeLinejoin="round"
              />
            )}
          </svg>
        </div>

        <div className="dht-status-row">
          <span title={stats.bt_engine_name === "aria2" ? "内置 aria2 智能加密 BT 内核（按需静默启动，零空载内存占用）" : "内置 Rust librqbit DHT 内核"}>
            <span className={`dht-dot ${stats.dht_enabled ? "" : "off"}`} />
            {stats.bt_engine_name === "aria2"
              ? stats.dht_peers > 0
                ? `aria2 加密 · ${stats.dht_peers}`
                : "aria2 按需待命"
              : stats.dht_enabled
              ? stats.dht_peers > 0
                ? `DHT · ${stats.dht_peers} 节点`
                : "BT 按需待命"
              : "DHT 已关闭"}
          </span>
          <span
            className="mono"
            style={{
              fontSize: 11,
              color: stats.cf_worker_active ? "var(--accent-bright)" : "var(--text-muted)",
              fontWeight: stats.cf_worker_active ? 600 : 400,
            }}
          >
            {stats.cf_worker_active
              ? "CF 加速中"
              : stats.speed_limit_bps > 0
              ? `限速 ${formatSpeed(stats.speed_limit_bps)}`
              : "全速不限"}
          </span>
        </div>

        {Boolean(stats.disk_free_bytes && stats.disk_free_bytes > 0) && (
          <div className="dht-status-row" style={{ marginTop: 6, paddingTop: 6, borderTop: "1px solid var(--border)" }}>
            <span style={{ display: "inline-flex", alignItems: "center", gap: 4 }}>
              <HardDrive size={11} color="var(--accent)" />
              <span>下载盘剩余</span>
            </span>
            <span className="mono" style={{ fontSize: 11, color: (stats.disk_free_bytes ?? 0) < 2 * 1024 * 1024 * 1024 ? "var(--danger)" : "var(--text-secondary)" }}>
              {formatBytes(stats.disk_free_bytes ?? 0)}
            </span>
          </div>
        )}
      </div>
    </aside>
  );
});
