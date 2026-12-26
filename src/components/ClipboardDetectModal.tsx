import React, { useEffect, useState } from "react";
import { ClipboardCheck, FolderOpen, Link2, Magnet, SlidersHorizontal, X, Zap } from "lucide-react";
import { api, formatBytes, isTauriRuntime } from "../api";
import type { ClipboardDetectedPayload, EngineSettings } from "../types";

interface ClipboardDetectModalProps {
  payload: ClipboardDetectedPayload | null;
  settings: EngineSettings | null;
  onClose: () => void;
  onDownloadNow: (
    source: string,
    saveDir?: string,
    fileName?: string,
    headers?: Record<string, string>
  ) => Promise<void>;
  onOpenAdvanced: (source: string) => void;
}

function detectBadge(link: string): { label: string; isBt: boolean } {
  const low = link.toLowerCase();
  if (low.startsWith("magnet:?")) return { label: "Magnet 磁力", isBt: true };
  if (low.startsWith("thunder://")) return { label: "迅雷链接", isBt: false };
  if (low.endsWith(".torrent")) return { label: "BT 种子", isBt: true };
  if (low.includes("youtube.com/") || low.includes("youtu.be/")) {
    return { label: "YouTube 高清视频", isBt: false };
  }
  if (low.includes("lanrar.com") || low.includes("lanzou") || low.includes("webgetstore.com")) {
    return { label: "蓝奏云高速直链", isBt: false };
  }
  if (low.includes(".m3u8")) return { label: "HLS 高清视频", isBt: false };
  if (low.includes("nvidia.")) return { label: "NVIDIA 驱动", isBt: false };
  return { label: "HTTP 直链", isBt: false };
}

function guessInitialFileName(payload: ClipboardDetectedPayload | null): string {
  if (!payload) return "";
  if (payload.file_name && payload.file_name.trim()) return payload.file_name.trim();
  if (payload.links.length !== 1) return "";
  try {
    const u = new URL(payload.links[0]);
    const qName = u.searchParams.get("fn") || u.searchParams.get("attname") || u.searchParams.get("filename");
    if (qName && qName.trim()) return decodeURIComponent(qName).trim();
    const seg = decodeURIComponent((u.pathname.split("/").pop() || "").trim());
    if (seg && seg.includes(".") && seg.length <= 120) return seg;
  } catch {
    // ignore
  }
  return "";
}

export const ClipboardDetectModal: React.FC<ClipboardDetectModalProps> = ({
  payload,
  settings,
  onClose,
  onDownloadNow,
  onOpenAdvanced,
}) => {
  const [saveDir, setSaveDir] = useState(settings?.download_dir || "");
  const [fileName, setFileName] = useState("");
  const [submitting, setSubmitting] = useState(false);

  useEffect(() => {
    if (payload) {
      setSaveDir(settings?.download_dir || "");
      setFileName(guessInitialFileName(payload));
    }
  }, [payload, settings]);

  const joined = payload ? payload.links.join("\n") : "";
  const isBrowserCapture = Boolean(payload?.source_label);

  const handleQuickDownload = async () => {
    if (!joined || submitting) return;
    setSubmitting(true);
    try {
      await onDownloadNow(
        joined,
        saveDir.trim() || undefined,
        payload?.links.length === 1 ? fileName.trim() || undefined : undefined,
        payload?.headers
      );
      onClose();
    } finally {
      setSubmitting(false);
    }
  };

  useEffect(() => {
    if (!payload || payload.links.length === 0) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Enter" && !e.shiftKey && !submitting) {
        const tag = (e.target as HTMLElement | null)?.tagName;
        if (tag !== "BUTTON") {
          e.preventDefault();
          void handleQuickDownload();
        }
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [payload, joined, saveDir, fileName, submitting]);

  if (!payload || payload.links.length === 0) return null;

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
                {payload.source_label || "检测到剪贴板中的下载链接"}
              </h2>
              <div style={{ fontSize: 12, color: "var(--text-muted)", marginTop: 2 }}>
                {isBrowserCapture
                  ? "已自动捕获真实下载地址 · 按 Enter 回车立即 16 线程满速下载"
                  : `已极速识别 ${payload.links.length} 条链接 · 按 Enter 回车立即全速下载`}
              </div>
            </div>
          </div>
          <button className="mini-btn" onClick={onClose} aria-label="关闭">
            <X size={16} />
          </button>
        </div>

        <div className="modal-body">
          <div className="clipboard-link-list">
            {payload.links.map((link, idx) => {
              const badge = detectBadge(link);
              return (
                <div key={idx} className="clipboard-link-item">
                  <div style={{ display: "flex", alignItems: "center", gap: 6, marginBottom: 4, flexWrap: "wrap" }}>
                    {badge.isBt ? (
                      <Magnet size={13} color="var(--success)" />
                    ) : (
                      <Link2 size={13} color="var(--accent)" />
                    )}
                    <span className="kind-tag">{badge.label}</span>
                    {idx === 0 && payload.file_size && payload.file_size > 0 && (
                      <span
                        className="kind-tag"
                        style={{
                          background: "rgba(212, 175, 55, 0.22)",
                          color: "var(--accent-bright)",
                          borderColor: "rgba(212, 175, 55, 0.45)",
                          fontWeight: 700,
                        }}
                      >
                        {formatBytes(payload.file_size)}
                      </span>
                    )}
                  </div>
                  <div className="clipboard-link-text mono">{link}</div>
                </div>
              );
            })}
          </div>

          {payload.links.length === 1 && (
            <div className="field-group">
              <label className="field-label" htmlFor="clip-file-name">
                <span>保存文件名（可自定义）</span>
              </label>
              <input
                id="clip-file-name"
                className="text-input"
                value={fileName}
                onChange={(e) => setFileName(e.target.value)}
                placeholder="自动识别服务器真实文件名"
              />
            </div>
          )}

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
