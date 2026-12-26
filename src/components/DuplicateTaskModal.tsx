import React, { useState } from "react";
import { AlertTriangle, CopyPlus, Play, RotateCcw, SkipForward, X } from "lucide-react";
import { formatBytes } from "../api";
import type { DuplicatePolicy, DuplicatePromptPayload, TaskStatus } from "../types";

interface DuplicateTaskModalProps {
  payload: DuplicatePromptPayload | null;
  onClose: () => void;
  onResolve: (policy: DuplicatePolicy) => Promise<void>;
}

const STATUS_LABELS: Record<TaskStatus, string> = {
  queued: "队列中",
  fetching_meta: "解析中",
  downloading: "下载中",
  paused: "已暂停（可续传）",
  seeding: "做种中",
  completed: "已完成",
  error: "下载出错（可续传）",
};

export const DuplicateTaskModal: React.FC<DuplicateTaskModalProps> = ({
  payload,
  onClose,
  onResolve,
}) => {
  const [busyPolicy, setBusyPolicy] = useState<DuplicatePolicy | null>(null);

  if (!payload || payload.duplicates.length === 0) return null;

  const canResume = payload.duplicates.some(
    (d) => d.existing_status === "paused" || d.existing_status === "error"
  );

  const handleAction = async (policy: DuplicatePolicy) => {
    if (busyPolicy) return;
    setBusyPolicy(policy);
    try {
      await onResolve(policy);
      onClose();
    } finally {
      setBusyPolicy(null);
    }
  };

  return (
    <div className="modal-backdrop" onClick={onClose}>
      <div
        className="modal-card"
        style={{ maxWidth: 560 }}
        role="dialog"
        aria-modal="true"
        aria-labelledby="dup-modal-title"
        onClick={(e) => e.stopPropagation()}
      >
        <div className="modal-header">
          <div style={{ display: "flex", alignItems: "center", gap: 10 }}>
            <div className="clipboard-icon-badge">
              <AlertTriangle size={18} />
            </div>
            <div>
              <h2 id="dup-modal-title" style={{ fontSize: 15.5 }}>
                检测到重复下载链接
              </h2>
              <div style={{ fontSize: 12, color: "var(--text-muted)", marginTop: 2 }}>
                任务列表中已有 {payload.duplicates.length} 条相同链接，请选择处理方式
              </div>
            </div>
          </div>
          <button className="mini-btn" onClick={onClose} aria-label="关闭">
            <X size={16} />
          </button>
        </div>

        <div className="modal-body">
          <div className="clipboard-link-list" style={{ maxHeight: 230 }}>
            {payload.duplicates.map((dup) => (
              <div key={dup.existing_task_id} className="clipboard-link-item dup-item-card">
                <div className="dup-item-head">
                  <strong className="dup-item-name" title={dup.existing_name}>
                    {dup.existing_name}
                  </strong>
                  <span className={`kind-tag dup-status-${dup.existing_status}`}>
                    {STATUS_LABELS[dup.existing_status] || dup.existing_status}
                  </span>
                </div>
                <div className="dup-item-meta mono">
                  <span>进度 {dup.existing_progress.toFixed(1)}%</span>
                  {dup.existing_total_bytes > 0 && (
                    <span>
                      · {formatBytes(dup.existing_downloaded_bytes)} /{" "}
                      {formatBytes(dup.existing_total_bytes)}
                    </span>
                  )}
                </div>
                <div className="clipboard-link-text mono">{dup.normalized_source}</div>
              </div>
            ))}
          </div>
        </div>

        <div className="modal-footer dup-modal-footer">
          <button
            type="button"
            className="ghost-btn"
            disabled={Boolean(busyPolicy)}
            onClick={() => void handleAction("skip")}
          >
            <SkipForward size={14} />
            <span>{busyPolicy === "skip" ? "跳过中..." : "跳过下载"}</span>
          </button>

          <div className="dup-modal-actions">
            <button
              type="button"
              className="ghost-btn"
              disabled={Boolean(busyPolicy)}
              onClick={() => void handleAction("rename")}
            >
              <CopyPlus size={14} />
              <span>另存为新副本</span>
            </button>

            <button
              type="button"
              className={canResume ? "ghost-btn" : "primary-btn"}
              disabled={Boolean(busyPolicy)}
              onClick={() => void handleAction("overwrite")}
            >
              <RotateCcw size={14} />
              <span>{busyPolicy === "overwrite" ? "覆盖中..." : "覆盖重新下载"}</span>
            </button>

            {canResume && (
              <button
                type="button"
                className="primary-btn"
                disabled={Boolean(busyPolicy)}
                onClick={() => void handleAction("resume_existing")}
              >
                <Play size={14} />
                <span>{busyPolicy === "resume_existing" ? "恢复中..." : "继续断点续传"}</span>
              </button>
            )}
          </div>
        </div>
      </div>
    </div>
  );
};
