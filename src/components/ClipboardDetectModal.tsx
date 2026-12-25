import React, { useState } from "react";
import { ClipboardCheck, FolderOpen, Magnet, SlidersHorizontal, X, Zap } from "lucide-react";
import { api, isTauriRuntime } from "../api";
import type { ClipboardDetectedPayload, EngineSettings } from "../types";

interface ClipboardDetectModalProps {
  payload: ClipboardDetectedPayload | null;
  settings: EngineSettings | null;
  onClose: () => void;
  onDownloadNow: (source: string, saveDir?: string) => Promise<void>;
  onOpenAdvanced: (source: string) => void;
}

function detectBadge(link: string): string {
  const low = link.toLowerCase();
  if (low.startsWith("magnet:?")) return "Magnet 磁力";
  if (low.startsWith("thunder://")) return "迅雷链接";
  if (low.endsWith(".torrent")) return "BT 种子";
  return "下载链接";
}

export const ClipboardDetectModal: React.FC<ClipboardDetectModalProps> = ({
  payload,
  settings,
  onClose,
  onDownloadNow,
  onOpenAdvanced,
}) => {
  const [saveDir, setSaveDir] = useState(settings?.download_dir || "");
  const [submitting, setSubmitting] = useState(false);

  React.useEffect(() => {
    if (payload) {
      setSaveDir(settings?.download_dir || "");
    }
  }, [payload, settings]);

  if (!payload || payload.links.length === 0) return null;

  const joined = payload.links.join("\n");

  const handleQuickDownload = async () => {
    if (submitting) return;
    setSubmitting(true);
    try {
      await onDownloadNow(joined, saveDir.trim() || undefined);
      onClose();
    } finally {
      setSubmitting(false);
    }
  };

  return (
    <div className="modal-backdrop" onClick={onClose}>
      <div
        className="modal-card"
        style={{ maxWidth: 540 }}
        role="dialog"
        aria-modal="true"
        aria-labelledby="clipboard-modal-title"
        onClick={(e) => e.stopPropagation()}
      >
        <div className="modal-header">
          <div style={{ display: "flex", alignItems: "center", gap: 10 }}>
            <div className="clipboard-icon-badge">
              <ClipboardCheck size={18} />
            </div>
            <div>
              <h2 id="clipboard-modal-title" style={{ fontSize: 15.5 }}>
                检测到剪贴板中的下载链接
              </h2>
              <div style={{ fontSize: 12, color: "var(--text-muted)", marginTop: 2 }}>
                已自动识别 {payload.links.length} 条链接，免手动配置 Tracker
              </div>
            </div>
          </div>
          <button className="mini-btn" onClick={onClose} aria-label="关闭">
            <X size={16} />
          </button>
        </div>

        <div className="modal-body">
          <div className="clipboard-link-list">
            {payload.links.map((link, idx) => (
              <div key={idx} className="clipboard-link-item">
                <div style={{ display: "flex", alignItems: "center", gap: 6, marginBottom: 4 }}>
                  <Magnet size={13} color="var(--success)" />
                  <span className="kind-tag">{detectBadge(link)}</span>
                </div>
                <div className="clipboard-link-text mono">{link}</div>
              </div>
            ))}
          </div>

          <div className="field-group">
            <label className="field-label" htmlFor="clip-save-dir">
              <span>保存目录</span>
            </label>
            <div className="input-row">
              <input
                id="clip-save-dir"
                className="text-input mono"
                value={saveDir}
                onChange={(e) => setSaveDir(e.target.value)}
                placeholder="默认下载目录"
              />
              {isTauriRuntime() && (
                <button
                  type="button"
                  className="ghost-btn"
                  onClick={async () => {
                    const dir = await api.pickDirectory(saveDir || undefined);
                    if (dir) setSaveDir(dir);
                  }}
                >
                  <FolderOpen size={15} />
                  <span>浏览</span>
                </button>
              )}
            </div>
          </div>
        </div>

        <div className="modal-footer">
          <button
            type="button"
            className="ghost-btn"
            onClick={() => {
              onClose();
              onOpenAdvanced(joined);
            }}
          >
            <SlidersHorizontal size={14} />
            <span>高级选项</span>
          </button>

          <div style={{ display: "flex", gap: 8 }}>
            <button type="button" className="ghost-btn" onClick={onClose}>
              忽略
            </button>
            <button
              id="btn-clipboard-download-now"
              type="button"
              className="primary-btn"
              disabled={submitting}
              onClick={handleQuickDownload}
            >
              <Zap size={15} />
              <span>{submitting ? "正在添加..." : "立即全速下载"}</span>
            </button>
          </div>
        </div>
      </div>
    </div>
  );
};
