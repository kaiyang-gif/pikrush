import React, { useEffect, useState } from "react";
import {
  Copy,
  Gauge,
  Minus,
  Moon,
  Pause,
  Play,
  Search,
  Square,
  Sun,
  Trash2,
  X,
} from "lucide-react";
import { api, isTauriRuntime } from "../api";
import type { NavFilter } from "../types";

interface HeaderBarProps {
  activeNav: NavFilter;
  searchQuery: string;
  onSearchChange: (q: string) => void;
  speedLimitBps: number;
  onQuickSpeedLimit: (bps: number) => void;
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
  settings: "引擎与网络设置",
};

const SPEED_PRESETS = [
  { label: "不限速（全速）", value: 0 },
  { label: "限速 5 MB/s", value: 5 * 1024 * 1024 },
  { label: "限速 10 MB/s", value: 10 * 1024 * 1024 },
  { label: "限速 25 MB/s", value: 25 * 1024 * 1024 },
  { label: "限速 50 MB/s", value: 50 * 1024 * 1024 },
];

export const HeaderBar: React.FC<HeaderBarProps> = ({
  activeNav,
  searchQuery,
  onSearchChange,
  speedLimitBps,
  onQuickSpeedLimit,
  onPauseAll,
  onResumeAll,
  onClearCompleted,
  theme,
  onToggleTheme,
  visibleCount,
}) => {
  const isSettings = activeNav === "settings";
  const inTauri = isTauriRuntime();
  const [maximized, setMaximized] = useState(false);

  useEffect(() => {
    if (!inTauri) return;
    api.windowIsMaximized().then(setMaximized).catch(() => {});
  }, [inTauri]);

  const handleToggleMaximize = async () => {
    try {
      const next = await api.windowToggleMaximize();
      setMaximized(next);
    } catch {
      // ignore
    }
  };

  return (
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
        {!isSettings && (
          <span className="header-subtitle mono" data-tauri-drag-region>
            {visibleCount} 项
          </span>
        )}
      </div>

      <div className="header-drag-spacer" data-tauri-drag-region />

      <div className="header-actions">
        {!isSettings && (
          <>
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

            <button
              id="btn-resume-all"
              className="ghost-btn"
              onClick={onResumeAll}
              title="全部开始 / 继续"
            >
              <Play size={14} />
              <span>全部开始</span>
            </button>

            <button
              id="btn-pause-all"
              className="ghost-btn"
              onClick={onPauseAll}
              title="全部暂停"
            >
              <Pause size={14} />
              <span>全部暂停</span>
            </button>

            {activeNav === "completed" && (
              <button
                id="btn-clear-completed"
                className="ghost-btn danger"
                onClick={onClearCompleted}
                title="仅清除已完成记录（保留本地文件）"
              >
                <Trash2 size={14} />
                <span>清空记录</span>
              </button>
            )}
          </>
        )}

        <div style={{ display: "flex", alignItems: "center", gap: 6 }}>
          <Gauge size={15} style={{ color: "var(--accent)" }} />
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
              <option value={-1}>自定义限速</option>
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
  );
};
