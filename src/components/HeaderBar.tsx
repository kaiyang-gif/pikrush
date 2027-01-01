import React, { useEffect, useState } from "react";
import {
  Copy,
  Gauge,
  Minus,
  Moon,
  Pause,
  Play,
  Power,
  Search,
  Square,
  Sun,
  Trash2,
  X,
  Zap,
} from "lucide-react";
import { api, formatSpeed, isTauriRuntime } from "../api";
import type { NavFilter } from "../types";

interface HeaderBarProps {
  activeNav: NavFilter;
  searchQuery: string;
  onSearchChange: (q: string) => void;
  speedLimitBps: number;
  quietModeSpeedBps: number;
  onQuickSpeedLimit: (bps: number) => void;
  postCompleteAction: "none" | "sleep" | "shutdown";
  onChangePostAction: (action: "none" | "sleep" | "shutdown") => void;
  onPauseAll: () => void;
  onResumeAll: () => void;
  onClearCompleted: () => void;
  theme: "light" | "dark";
  onToggleTheme: () => void;
  visibleCount: number;
}

const TITLES: Record<NavFilter, string> = {
  all: "全部下载任务",
  active: "正在下载",
  paused: "已暂停任务",
  completed: "已完成文件",
  error: "异常任务",
  search: "种子资源搜索与活种检测",
  webdav: "WebDAV / NAS 个人云盘",
  settings: "引擎与网络设置",
};

const SPEED_PRESETS = [
  { label: "不限速", value: 0 },
  { label: "限速 2 MB/s", value: 2 * 1024 * 1024 },
  { label: "限速 5 MB/s", value: 5 * 1024 * 1024 },
  { label: "限速 10 MB/s", value: 10 * 1024 * 1024 },
  { label: "限速 25 MB/s", value: 25 * 1024 * 1024 },
  { label: "限速 50 MB/s", value: 50 * 1024 * 1024 },
];

export const HeaderBar: React.FC<HeaderBarProps> = React.memo(({
  activeNav,
  searchQuery,
  onSearchChange,
  speedLimitBps,
  quietModeSpeedBps,
  onQuickSpeedLimit,
  postCompleteAction,
  onChangePostAction,
  onPauseAll,
  onResumeAll,
  onClearCompleted,
  theme,
  onToggleTheme,
  visibleCount,
}) => {
  const isSpecialPage =
    activeNav === "settings" || activeNav === "search" || activeNav === "webdav";
  const inTauri = isTauriRuntime();
  const [maximized, setMaximized] = useState(false);

  useEffect(() => {
    if (!inTauri) return;
    const syncMax = () => {
      api.windowIsMaximized().then(setMaximized).catch(() => {});
    };
    syncMax();
    window.addEventListener("resize", syncMax);
    return () => window.removeEventListener("resize", syncMax);
  }, [inTauri]);

  const handleToggleMaximize = async () => {
    try {
      const next = await api.windowToggleMaximize();
      setMaximized(next);
    } catch {
      // ignore
    }
  };

  const isQuietActive = speedLimitBps > 0;

  return (
    <div className="header-stack">
      <header
        className="header-bar"
        data-tauri-drag-region
        onDoubleClick={(e) => {
          if (inTauri && (e.target as HTMLElement).hasAttribute("data-tauri-drag-region")) {
            void handleToggleMaximize();
          }
        }}
      >
        <div className="header-left" data-tauri-drag-region>
          <h1 className="header-title" data-tauri-drag-region>
            {TITLES[activeNav]}
          </h1>
          {!isSpecialPage && (
            <span className="header-subtitle mono" data-tauri-drag-region>
              {visibleCount} 项
            </span>
          )}
        </div>

        <div className="header-drag-spacer" data-tauri-drag-region />

        <div className="header-actions">
          <button
            id="btn-quiet-mode"
            type="button"
            className={`ghost-btn quiet-pill ${isQuietActive ? "active" : ""}`}
            onClick={() => onQuickSpeedLimit(isQuietActive ? 0 : quietModeSpeedBps)}
            title={
              isQuietActive
                ? "当前已开启限速，点击恢复全速不限"
                : `一键开启低干扰模式（限速 ${formatSpeed(quietModeSpeedBps)}，适合边打游戏/追剧边下载）`
            }
          >
            <Zap size={13} />
            <span>{isQuietActive ? "已限速" : "低干扰"}</span>
          </button>

          <div className="header-control-group" title="全局下载限速">
            <Gauge size={14} style={{ color: "var(--accent)", flexShrink: 0 }} />
            <select
              id="select-speed-limit"
              className="speed-select"
              aria-label="全局下载限速"
              value={
                SPEED_PRESETS.some((p) => p.value === speedLimitBps) ? speedLimitBps : -1
              }
              onChange={(e) => {
                const v = Number(e.target.value);
                if (v >= 0) onQuickSpeedLimit(v);
              }}
            >
              {SPEED_PRESETS.map((p) => (
                <option key={p.value} value={p.value}>
                  {p.label}
                </option>
              ))}
              {!SPEED_PRESETS.some((p) => p.value === speedLimitBps) && (
                <option value={-1}>自定义 {formatSpeed(speedLimitBps)}</option>
              )}
            </select>
          </div>

          <button
            id="btn-toggle-theme"
            className="icon-btn"
            onClick={onToggleTheme}
            title={theme === "dark" ? "切换浅金主题" : "切换黑金主题"}
          >
            {theme === "dark" ? <Sun size={15} /> : <Moon size={15} />}
          </button>

          {inTauri && (
            <div className="win-controls" aria-label="窗口控制">
              <button
                type="button"
                className="win-btn"
                title="最小化"
                onClick={() => void api.windowMinimize()}
              >
                <Minus size={14} />
              </button>
              <button
                type="button"
                className="win-btn"
                title={maximized ? "还原" : "最大化"}
                onClick={() => void handleToggleMaximize()}
              >
                {maximized ? <Copy size={12} /> : <Square size={12} />}
              </button>
              <button
                type="button"
                className="win-btn win-close"
                title="关闭"
                onClick={() => void api.windowClose()}
              >
                <X size={15} />
              </button>
            </div>
          )}
        </div>
      </header>

      {!isSpecialPage && (
        <div className="task-toolbar" role="toolbar" aria-label="任务操作栏">
          <div className="search-box">
            <Search size={14} />
            <input
              id="search-tasks"
              className="search-input"
              type="text"
              placeholder="搜索文件名、链接或 Hash..."
              value={searchQuery}
              onChange={(e) => onSearchChange(e.target.value)}
            />
          </div>

          <div className="task-toolbar-actions">
            <button
              id="btn-resume-all"
              className="ghost-btn"
              onClick={onResumeAll}
              title="全部开始 / 继续"
            >
              <Play size={13} />
              <span>全部开始</span>
            </button>

            <button
              id="btn-pause-all"
              className="ghost-btn"
              onClick={onPauseAll}
              title="全部暂停"
            >
              <Pause size={13} />
              <span>全部暂停</span>
            </button>

            {activeNav === "completed" && (
              <button
                id="btn-clear-completed"
                className="ghost-btn danger"
                onClick={onClearCompleted}
                title="仅清除已完成记录（保留本地文件）"
              >
                <Trash2 size={13} />
                <span>清空记录</span>
              </button>
            )}

            <div className="header-control-group" title="全部任务完成后自动执行的电源操作">
              <Power
                size={13}
                style={{
                  color: postCompleteAction !== "none" ? "var(--accent-bright)" : "var(--text-muted)",
                  flexShrink: 0,
                }}
              />
              <select
                id="select-post-action"
                className="speed-select"
                aria-label="全部完成后操作"
                value={postCompleteAction}
                onChange={(e) =>
                  onChangePostAction(e.target.value as "none" | "sleep" | "shutdown")
                }
              >
                <option value="none">完成后无操作</option>
                <option value="sleep">完成后睡眠</option>
                <option value="shutdown">完成后关机</option>
              </select>
            </div>
          </div>
        </div>
      )}
    </div>
  );
});
