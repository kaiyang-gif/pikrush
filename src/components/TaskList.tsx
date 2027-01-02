import React, { useMemo, useState } from "react";
import {
  Archive,
  ArrowUpToLine,
  CheckSquare,
  Copy,
  DownloadCloud,
  File,
  Film,
  FolderOpen,
  Magnet,
  Music,
  Pause,
  Play,
  Plus,
  RotateCcw,
  Square,
  Trash2,
} from "lucide-react";
import { formatBytes, formatEta, formatSpeed, isTauriRuntime } from "../api";
import type { DownloadTask, TaskStatus } from "../types";

interface TaskListProps {
  tasks: DownloadTask[];
  selectedTaskId: string | null;
  onSelectTask: (id: string) => void;
  onPause: (id: string) => void;
  onResume: (id: string) => void;
  onRetry: (id: string) => void;
  onPrioritize: (id: string) => void;
  onDelete: (task: DownloadTask) => void;
  onBatchPause: (ids: string[]) => void;
  onBatchResume: (ids: string[]) => void;
  onBatchDelete: (ids: string[]) => void;
  onCopySource: (source: string) => void;
  onRevealFile: (path: string) => void;
  onOpenNewTask: () => void;
}

const STATUS_LABEL: Record<TaskStatus, string> = {
  queued: "排队中",
  fetching_meta: "解析元数据",
  downloading: "下载中",
  paused: "已暂停",
  seeding: "做种中",
  completed: "已完成",
  error: "下载异常",
};

function renderFileIcon(task: DownloadTask) {
  if (task.kind === "torrent") return <Magnet size={20} />;
  if (task.kind === "yt_dlp") {
    return task.quality === "audio" ? <Music size={20} /> : <Film size={20} />;
  }
  if (task.kind === "hls") return <Film size={20} />;
  const lower = task.name.toLowerCase();
  if (/\.(mp4|mkv|avi|mov|webm|flv|ts|m4v)$/.test(lower)) return <Film size={20} />;
  if (/\.(zip|rar|7z|tar|gz|xz|zst|iso|dmg)$/.test(lower)) return <Archive size={20} />;
  if (/\.(mp3|flac|wav|aac|ogg|m4a)$/.test(lower)) return <Music size={20} />;
  return <File size={20} />;
}

function formatYtQuality(quality?: string | null): string {
  switch ((quality || "best").toLowerCase()) {
    case "2160p":
    case "4k":
      return "4K 2160P";
    case "1440p":
    case "2k":
      return "2K 1440P";
    case "1080p":
      return "1080P";
    case "720p":
      return "720P";
    case "audio":
    case "m4a":
      return "高音质 M4A";
    default:
      return "最高画质 MP4";
  }
}

interface TaskCardRowProps {
  task: DownloadTask;
  isSelected: boolean;
  batchMode: boolean;
  isChecked: boolean;
  onToggleCheck: (id: string) => void;
  onSelectTask: (id: string) => void;
  onPause: (id: string) => void;
  onResume: (id: string) => void;
  onRetry: (id: string) => void;
  onPrioritize: (id: string) => void;
  onDelete: (task: DownloadTask) => void;
  onCopySource: (source: string) => void;
  onRevealFile: (path: string) => void;
}

const TaskCardRow = React.memo<TaskCardRowProps>(
  ({
    task,
    isSelected,
    batchMode,
    isChecked,
    onToggleCheck,
    onSelectTask,
    onPause,
    onResume,
    onRetry,
    onPrioritize,
    onDelete,
    onCopySource,
    onRevealFile,
  }) => {
    const canPause =
      task.status === "downloading" ||
      task.status === "fetching_meta" ||
      task.status === "queued" ||
      task.status === "seeding";
    const canResume = task.status === "paused";
    const canRetry = task.status === "error";
    const canPrioritize =
      task.status === "queued" || task.status === "paused" || task.status === "error";
    const hasSegments =
      (task.kind === "http" || task.kind === "yt_dlp") &&
      task.segments.length > 1 &&
      task.status !== "completed";

    return (
      <div
        role="listitem"
        className={`task-card ${isSelected ? "selected" : ""} ${isChecked ? "batch-checked" : ""}`}
        onClick={() => (batchMode ? onToggleCheck(task.id) : onSelectTask(task.id))}
      >
        <div className="task-row-top">
          <div className="task-title-wrap">
            {batchMode && (
              <input
                type="checkbox"
                checked={isChecked}
                onChange={() => onToggleCheck(task.id)}
                onClick={(e) => e.stopPropagation()}
                style={{ accentColor: "var(--accent)", width: 16, height: 16, flexShrink: 0 }}
              />
            )}

            <div
              className={`file-icon-box ${
                task.status === "error"
                  ? "error"
                  : task.kind === "torrent"
                  ? "torrent"
                  : ""
              }`}
            >
              {renderFileIcon(task)}
            </div>

            <div className="task-name-col">
              <div className="task-name" title={task.name}>
                {task.name}
              </div>
              <div className="task-sub-meta">
                <span className={`status-pill ${task.status}`}>
                  {STATUS_LABEL[task.status]}
                </span>
                {(task.priority ?? 0) > 0 && task.status !== "completed" && (
                  <span className="kind-tag" style={{ color: "var(--accent-bright)", borderColor: "var(--accent)" }}>
                    优先置顶
                  </span>
                )}
                <span className="kind-tag">
                  {task.kind === "torrent"
                    ? task.peers_seen > 0
                      ? `BT/DHT · ${task.peers_live}/${task.peers_seen} 节点`
                      : `BT/DHT · ${task.peers_live} 节点`
                    : task.kind === "yt_dlp"
                    ? task.segments.length > 1
                      ? `YouTube · ${formatYtQuality(task.quality)} · ${task.segments.length} 线程极速`
                      : `YouTube · ${formatYtQuality(task.quality)}`
                    : task.kind === "hls"
                    ? `HLS 最高画质 · ${task.threads} 线程`
                    : task.supports_range && task.segments.length > 1
                    ? `HTTP · ${task.segments.length} 线程分片`
                    : "HTTP 直链"}
                </span>
                {task.status_note && task.status !== "error" && (
                  <span style={{ color: "var(--accent-bright)", fontSize: 11.5 }}>
                    {task.status_note}
                  </span>
                )}
                {task.retry_count > 0 && task.status !== "completed" && (
                  <span style={{ color: "var(--warning)" }}>
                    重试 {task.retry_count}/{task.max_retries}
                  </span>
                )}
              </div>
            </div>
          </div>

          <div
            className="task-actions"
            onClick={(e) => {
              e.stopPropagation();
            }}
          >
            {canPrioritize && (
              <button
                className="mini-btn"
                title="优先置顶并插队下载"
                onClick={() => onPrioritize(task.id)}
              >
                <ArrowUpToLine size={14} />
              </button>
            )}
            {canPause && (
              <button className="mini-btn" title="暂停" onClick={() => onPause(task.id)}>
                <Pause size={14} />
              </button>
            )}
            {canResume && (
              <button
                className="mini-btn primary"
                title="继续下载"
                onClick={() => onResume(task.id)}
              >
                <Play size={14} />
              </button>
            )}
            {canRetry && (
              <button
                className="mini-btn primary"
                title="重新尝试"
                onClick={() => onRetry(task.id)}
              >
                <RotateCcw size={14} />
              </button>
            )}
            {isTauriRuntime() && (task.file_path || task.save_dir) && (
              <button
                className="mini-btn"
                title="在文件管理器中显示"
                onClick={() => onRevealFile(task.file_path || task.save_dir)}
              >
                <FolderOpen size={14} />
              </button>
            )}
            <button
              className="mini-btn"
              title="复制下载链接"
              onClick={() => onCopySource(task.source)}
            >
              <Copy size={14} />
            </button>
            <button
              className="mini-btn danger"
              title="删除任务"
              onClick={() => onDelete(task)}
            >
              <Trash2 size={14} />
            </button>
          </div>
        </div>

        <div className="progress-track" aria-label={`下载进度 ${task.progress.toFixed(1)}%`}>
          {hasSegments ? (
            task.segments.map((seg) => {
              const len = Math.max(1, seg.end - seg.start + 1);
              const pct = seg.completed
                ? 100
                : Math.min(100, (seg.downloaded / len) * 100);
              return (
                <div key={seg.id} className="segment-slot">
                  <div
                    className={`segment-slot-fill ${seg.completed ? "done" : ""}`}
                    style={{ width: `${pct}%` }}
                  />
                </div>
              );
            })
          ) : (
            <div
              className={`progress-fill ${task.status}`}
              style={{ width: `${Math.min(100, Math.max(0, task.progress))}%` }}
            />
          )}
        </div>

        <div className="task-row-bottom mono">
          <span>
            {formatBytes(task.downloaded_bytes)}
            {task.total_bytes > 0 ? ` / ${formatBytes(task.total_bytes)}` : ""}
            {" · "}
            {task.progress.toFixed(1)}%
          </span>

          <div className="task-metrics-right">
            {task.status === "downloading" && (
              <>
                <span className="speed-highlight">{formatSpeed(task.download_speed)}</span>
                <span>剩余 {formatEta(task.eta_seconds)}</span>
              </>
            )}
            {task.kind === "torrent" && task.upload_speed > 0 && (
              <span style={{ color: "var(--success)" }}>
                ↑ {formatSpeed(task.upload_speed)}
              </span>
            )}
            {task.status === "completed" && (
              <span style={{ color: "var(--success)" }}>已完成（点详情可验哈希）</span>
            )}
          </div>
        </div>

        {task.error_message && <div className="error-banner">{task.error_message}</div>}
      </div>
    );
  },
  (prev, next) =>
    prev.isSelected === next.isSelected &&
    prev.batchMode === next.batchMode &&
    prev.isChecked === next.isChecked &&
    prev.task.updated_at === next.task.updated_at &&
    prev.task.priority === next.task.priority &&
    prev.task.status === next.task.status &&
    prev.task.status_note === next.task.status_note &&
    prev.task.downloaded_bytes === next.task.downloaded_bytes &&
    prev.task.download_speed === next.task.download_speed &&
    prev.task.upload_speed === next.task.upload_speed &&
    prev.task.peers_live === next.task.peers_live &&
    prev.task.error_message === next.task.error_message
);

export const TaskList: React.FC<TaskListProps> = ({
  tasks,
  selectedTaskId,
  onSelectTask,
  onPause,
  onResume,
  onRetry,
  onPrioritize,
  onDelete,
  onBatchPause,
  onBatchResume,
  onBatchDelete,
  onCopySource,
  onRevealFile,
  onOpenNewTask,
}) => {
  const [batchMode, setBatchMode] = useState(false);
  const [checkedIds, setCheckedIds] = useState<Set<string>>(() => new Set());

  const validCheckedIds = useMemo(() => {
    const existing = new Set(tasks.map((t) => t.id));
    return Array.from(checkedIds).filter((id) => existing.has(id));
  }, [checkedIds, tasks]);

  const toggleCheck = (id: string) => {
    setCheckedIds((prev) => {
      const next = new Set(prev);
      if (next.has(id)) next.delete(id);
      else next.add(id);
      return next;
    });
  };

  if (tasks.length === 0) {
    return (
      <div className="task-list-scroll">
        <div className="empty-state">
          <div className="empty-icon">
            <DownloadCloud size={28} />
          </div>
          <h2>暂无下载任务</h2>
          <p>
            粘贴或直接拖入 HTTP/HTTPS 直链、YouTube 合集、Magnet 磁力链或{" "}
            <span className="mono">.torrent</span> 种子即可满速下载，内置加密{" "}
            <span className="mono">aria2</span>、网盘资源搜索、WebDAV 网盘挂载与链接过期续传。
          </p>
          <div className="empty-protocols">
            <span className="protocol-chip">单句柄双缓冲异步写盘</span>
            <span className="protocol-chip">链接过期断点续传</span>
            <span className="protocol-chip">WebDAV / NAS 多线程</span>
            <span className="protocol-chip">SHA-256 校验 & 自动解压</span>
          </div>
          <button id="btn-empty-new" className="primary-btn" onClick={onOpenNewTask}>
            <Plus size={16} />
            <span>立即添加下载任务</span>
          </button>
        </div>
      </div>
    );
  }

  return (
    <div className="task-list-scroll" role="list">
      <div className="batch-bar">
        <button
          type="button"
          className={`picker-chip ${batchMode ? "active" : ""}`}
          onClick={() => {
            setBatchMode((v) => !v);
            setCheckedIds(new Set());
          }}
        >
          {batchMode ? <CheckSquare size={12} /> : <Square size={12} />}
          <span>{batchMode ? "退出批量" : "批量多选"}</span>
        </button>

        {batchMode && (
          <div className="batch-bar-actions">
            <button
              type="button"
              className="picker-chip"
              onClick={() => {
                if (validCheckedIds.length === tasks.length) {
                  setCheckedIds(new Set());
                } else {
                  setCheckedIds(new Set(tasks.map((t) => t.id)));
                }
              }}
            >
              {validCheckedIds.length === tasks.length ? "取消全选" : `全选 (${tasks.length})`}
            </button>
            <span className="mono" style={{ fontSize: 11.5, color: "var(--text-muted)" }}>
              已选 {validCheckedIds.length} 项
            </span>
            <button
              type="button"
              className="picker-chip"
              disabled={validCheckedIds.length === 0}
              onClick={() => {
                onBatchResume(validCheckedIds);
                setCheckedIds(new Set());
              }}
            >
              <Play size={11} /> 批量开始
            </button>
            <button
              type="button"
              className="picker-chip"
              disabled={validCheckedIds.length === 0}
              onClick={() => {
                onBatchPause(validCheckedIds);
                setCheckedIds(new Set());
              }}
            >
              <Pause size={11} /> 批量暂停
            </button>
            <button
              type="button"
              className="picker-chip danger"
              disabled={validCheckedIds.length === 0}
              onClick={() => {
                onBatchDelete(validCheckedIds);
                setCheckedIds(new Set());
                setBatchMode(false);
              }}
            >
              <Trash2 size={11} /> 批量删除
            </button>
          </div>
        )}
      </div>

      {tasks.map((task) => (
        <TaskCardRow
          key={task.id}
          task={task}
          isSelected={task.id === selectedTaskId}
          batchMode={batchMode}
          isChecked={checkedIds.has(task.id)}
          onToggleCheck={toggleCheck}
          onSelectTask={onSelectTask}
          onPause={onPause}
          onResume={onResume}
          onRetry={onRetry}
          onPrioritize={onPrioritize}
          onDelete={onDelete}
          onCopySource={onCopySource}
          onRevealFile={onRevealFile}
        />
      ))}
    </div>
  );
};
