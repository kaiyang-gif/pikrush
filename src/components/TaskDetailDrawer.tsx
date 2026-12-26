import React, { useEffect, useMemo, useState } from "react";
import { Check, X } from "lucide-react";
import { formatBytes, formatSpeed } from "../api";
import type { DownloadTask } from "../types";

interface TaskDetailDrawerProps {
  task: DownloadTask | null;
  onClose: () => void;
  onUpdateTorrentFiles: (taskId: string, onlyFiles: number[]) => Promise<void>;
}

const VIDEO_EXT_RE = /\.(mp4|mkv|avi|mov|wmv|flv|webm|m4v|ts|rmvb|mpg|mpeg)$/i;

export const TaskDetailDrawer: React.FC<TaskDetailDrawerProps> = ({
  task,
  onClose,
  onUpdateTorrentFiles,
}) => {
  const [draftSelection, setDraftSelection] = useState<Set<number> | null>(null);
  const [applying, setApplying] = useState(false);

  // Reset local draft whenever switching to a different task
  useEffect(() => {
    setDraftSelection(null);
  }, [task?.id]);

  const serverSelection = useMemo(() => {
    if (!task) return new Set<number>();
    return new Set(task.files.filter((f) => f.included).map((f) => f.index));
  }, [task]);

  const activeSelection = draftSelection ?? serverSelection;

  const isDirty = useMemo(() => {
    if (!draftSelection) return false;
    if (draftSelection.size !== serverSelection.size) return true;
    for (const idx of draftSelection) {
      if (!serverSelection.has(idx)) return true;
    }
    return false;
  }, [draftSelection, serverSelection]);

  if (!task) return null;

  const toggleIndex = (idx: number) => {
    const next = new Set(activeSelection);
    if (next.has(idx)) {
      next.delete(idx);
    } else {
      next.add(idx);
    }
    setDraftSelection(next);
  };

  const handleApply = async () => {
    if (!draftSelection || draftSelection.size === 0 || applying) return;
    setApplying(true);
    try {
      const sorted = Array.from(draftSelection).sort((a, b) => a - b);
      await onUpdateTorrentFiles(task.id, sorted);
      setDraftSelection(null);
    } finally {
      setApplying(false);
    }
  };

  const selectedBytes = task.files
    .filter((f) => activeSelection.has(f.index))
    .reduce((sum, f) => sum + f.length, 0);

  return (
    <aside className="detail-drawer" aria-label="任务详情">
      <div className="drawer-header">
        <h3>任务详情</h3>
        <button className="mini-btn" onClick={onClose} title="关闭详情">
          <X size={15} />
        </button>
      </div>

      <div className="drawer-body">
        <div>
          <h4 className="detail-section-title">基本信息</h4>
          <div className="detail-kv-list">
            <div className="detail-kv">
              <span className="detail-k">文件名称</span>
              <span className="detail-v" style={{ fontWeight: 600 }}>
                {task.name}
              </span>
            </div>

            <div className="detail-kv">
              <span className="detail-k">协议引擎</span>
              <span className="detail-v">
                {task.kind === "torrent"
                  ? "BitTorrent 加密引擎 (aria2 / Mainline DHT)"
                  : task.kind === "yt_dlp"
                  ? `YouTube 高清解析引擎 (yt-dlp + ffmpeg · ${task.quality || "best"})`
                  : task.kind === "hls"
                  ? `HLS 最高画质流媒体 (${task.threads} 并发)`
                  : task.supports_range
                  ? `HTTP/1.1 独立多连接分片 (${task.segments.length || task.threads} 并发 TCP)`
                  : "HTTP 独立流下载"}
              </span>
            </div>

            <div className="detail-kv">
              <span className="detail-k">大小 / 进度</span>
              <span className="detail-v mono">
                {formatBytes(task.downloaded_bytes)} /{" "}
                {task.total_bytes > 0 ? formatBytes(task.total_bytes) : "未知"} (
                {task.progress.toFixed(2)}%)
              </span>
            </div>

            <div className="detail-kv">
              <span className="detail-k">保存路径</span>
              <span className="detail-v mono">{task.file_path || task.save_dir}</span>
            </div>

            {task.info_hash && (
              <div className="detail-kv">
                <span className="detail-k">InfoHash</span>
                <span className="detail-v mono">{task.info_hash}</span>
              </div>
            )}

            <div className="detail-kv">
              <span className="detail-k">原始来源</span>
              <span className="detail-v mono" style={{ fontSize: 11.5 }}>
                {task.source}
              </span>
            </div>
          </div>
        </div>

        {task.kind === "torrent" && (
          <div>
            <h4 className="detail-section-title">P2P / DHT 节点实时状态</h4>
            <div className="segment-grid">
              <div className="segment-item">
                <span className="detail-k">活跃连接节点</span>
                <strong className="mono" style={{ fontSize: 15 }}>
                  {task.peers_live}
                </strong>
              </div>
              <div className="segment-item">
                <span className="detail-k">累计发现节点</span>
                <strong className="mono" style={{ fontSize: 15 }}>
                  {task.peers_seen}
                </strong>
              </div>
              <div className="segment-item">
                <span className="detail-k">实时下载</span>
                <strong className="mono" style={{ fontSize: 13, color: "var(--accent)" }}>
                  {formatSpeed(task.download_speed)}
                </strong>
              </div>
              <div className="segment-item">
                <span className="detail-k">已上传</span>
                <strong className="mono" style={{ fontSize: 13, color: "var(--success)" }}>
                  {formatBytes(task.uploaded_bytes)}
                </strong>
              </div>
            </div>
          </div>
        )}

        {task.kind === "http" && task.segments.length > 0 && (
          <div>
            <h4 className="detail-section-title">
              多线程分片状态 ({task.segments.length} 线程)
            </h4>
            <div className="segment-grid">
              {task.segments.map((seg) => {
                const len = Math.max(1, seg.end - seg.start + 1);
                const pct = seg.completed
                  ? 100
                  : Math.min(100, (seg.downloaded / len) * 100);
                return (
                  <div key={seg.id} className="segment-item">
                    <div className="segment-item-top mono">
                      <span>#{seg.id + 1}</span>
                      <span>{pct.toFixed(0)}%</span>
                    </div>
                    <div className="segment-mini-bar">
                      <div
                        className={seg.completed ? "done" : ""}
                        style={{ width: `${pct}%` }}
                      />
                    </div>
                  </div>
                );
              })}
            </div>
          </div>
        )}

        {task.files.length > 0 && (
          <div>
            <div
              style={{
                display: "flex",
                alignItems: "center",
                justifyContent: "space-between",
                marginBottom: 8,
                gap: 6,
              }}
            >
              <h4 className="detail-section-title" style={{ margin: 0 }}>
                种子文件勾选 ({activeSelection.size}/{task.files.length})
              </h4>
              <div className="picker-chip-group">
                <button
                  type="button"
                  className="picker-chip"
                  onClick={() => setDraftSelection(new Set(task.files.map((f) => f.index)))}
                >
                  全选
                </button>
                <button
                  type="button"
                  className="picker-chip"
                  onClick={() => {
                    const vids = task.files
                      .filter((f) => VIDEO_EXT_RE.test(f.name))
                      .map((f) => f.index);
                    if (vids.length > 0) setDraftSelection(new Set(vids));
                  }}
                >
                  视频
                </button>
              </div>
            </div>

            {isDirty && (
              <div className="drawer-apply-bar">
                <span className="mono" style={{ fontSize: 11.5 }}>
                  已选 {formatBytes(selectedBytes)}
                </span>
                <div style={{ display: "flex", gap: 6 }}>
                  <button
                    type="button"
                    className="picker-chip"
                    onClick={() => setDraftSelection(null)}
                  >
                    取消
                  </button>
                  <button
                    type="button"
                    className="primary-btn"
                    style={{ height: 26, padding: "0 10px", fontSize: 12 }}
                    disabled={applying || activeSelection.size === 0}
                    onClick={handleApply}
                  >
                    <Check size={13} />
                    <span>{applying ? "应用中..." : "应用更改"}</span>
                  </button>
                </div>
              </div>
            )}

            <div className="file-list">
              {task.files.map((f) => {
                const checked = activeSelection.has(f.index);
                const pct = f.length > 0 ? Math.min(100, (f.downloaded / f.length) * 100) : 0;
                return (
                  <label
                    key={f.index}
                    className={`file-item file-item-checkable ${checked ? "" : "unchecked"}`}
                  >
                    <div className="file-item-check-row">
                      <input
                        type="checkbox"
                        checked={checked}
                        onChange={() => toggleIndex(f.index)}
                      />
                      <span className="file-item-name">{f.name}</span>
                    </div>
                    <div className="file-item-meta mono">
                      <span>
                        {formatBytes(f.downloaded)} / {formatBytes(f.length)}
                      </span>
                      <span>{checked ? `${pct.toFixed(1)}%` : "已跳过"}</span>
                    </div>
                  </label>
                );
              })}
            </div>
          </div>
        )}
      </div>
    </aside>
  );
};
