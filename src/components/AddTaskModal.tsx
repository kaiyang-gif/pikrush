import React, { useEffect, useMemo, useRef, useState } from "react";
import { CheckSquare, FileUp, FolderOpen, Link2, Magnet, Upload, X } from "lucide-react";
import { api, fileToBase64, formatBytes, isTauriRuntime } from "../api";
import type {
  AddTaskRequest,
  DuplicateTaskMatch,
  EngineSettings,
  TorrentPreviewResponse,
} from "../types";

interface AddTaskModalProps {
  open: boolean;
  initialFile: File | null;
  initialSource?: string;
  settings: EngineSettings | null;
  onClose: () => void;
  onSubmitted: (msg: string) => void;
  onDuplicatesDetected: (request: AddTaskRequest, duplicates: DuplicateTaskMatch[]) => void;
  onError: (err: string) => void;
}

const VIDEO_EXT_RE = /\.(mp4|mkv|avi|mov|wmv|flv|webm|m4v|ts|rmvb|mpg|mpeg)$/i;

export const AddTaskModal: React.FC<AddTaskModalProps> = ({
  open,
  initialFile,
  initialSource,
  settings,
  onClose,
  onSubmitted,
  onDuplicatesDetected,
  onError,
}) => {
  const [tab, setTab] = useState<"links" | "torrent">(initialFile ? "torrent" : "links");
  const [sourceText, setSourceText] = useState("");
  const [saveDir, setSaveDir] = useState(settings?.download_dir || "");
  const [fileName, setFileName] = useState("");
  const [threads, setThreads] = useState(settings?.http_threads || 16);
  const [startImmediately, setStartImmediately] = useState(true);
  const [torrentFile, setTorrentFile] = useState<File | null>(initialFile);
  const [torrentBase64, setTorrentBase64] = useState<string | null>(null);
  const [preview, setPreview] = useState<TorrentPreviewResponse | null>(null);
  const [previewLoading, setPreviewLoading] = useState(false);
  const [selectedFileIndices, setSelectedFileIndices] = useState<Set<number>>(new Set());
  const [submitting, setSubmitting] = useState(false);
  const fileInputRef = useRef<HTMLInputElement | null>(null);

  const loadTorrentFile = async (file: File) => {
    setTorrentFile(file);
    setPreview(null);
    setTorrentBase64(null);
    setPreviewLoading(true);
    try {
      const b64 = await fileToBase64(file);
      setTorrentBase64(b64);
      const info = await api.previewTorrentBytes({
        file_name: file.name,
        content_base64: b64,
      });
      setPreview(info);
      setSelectedFileIndices(new Set(info.files.map((f) => f.index)));
    } catch (err) {
      onError(err instanceof Error ? err.message : String(err));
    } finally {
      setPreviewLoading(false);
    }
  };

  useEffect(() => {
    if (open) {
      setSaveDir(settings?.download_dir || "");
      setThreads(settings?.http_threads || 16);
      if (initialFile) {
        setTab("torrent");
        void loadTorrentFile(initialFile);
      } else if (initialSource) {
        setTab("links");
        setSourceText(initialSource);
      }
    }
  }, [open, settings, initialFile, initialSource]);

  const detectedStats = useMemo(() => {
    const lines = sourceText
      .split(/\r?\n/)
      .map((l) => l.trim())
      .filter(Boolean);
    let httpCount = 0;
    let btCount = 0;
    let firstFileHint = "";
    for (const l of lines) {
      const low = l.toLowerCase();
      if (
        low.startsWith("magnet:?") ||
        /^[0-9a-f]{40}$/i.test(l) ||
        low.includes(".torrent")
      ) {
        btCount++;
      } else if (
        low.startsWith("http://") ||
        low.startsWith("https://") ||
        low.startsWith("thunder://")
      ) {
        httpCount++;
      }
      if (!firstFileHint && (low.startsWith("http://") || low.startsWith("https://"))) {
        try {
          const u = new URL(l);
          const inner = u.searchParams.get("url");
          const pathStr = inner || u.pathname;
          const seg = decodeURIComponent(pathStr.split("/").pop() || "").trim();
          if (seg && seg.includes(".")) firstFileHint = seg;
        } catch {
          // ignore invalid url preview
        }
      }
    }
    return { total: lines.length, httpCount, btCount, firstFileHint };
  }, [sourceText]);

  const selectedBytes = useMemo(() => {
    if (!preview) return 0;
    return preview.files
      .filter((f) => selectedFileIndices.has(f.index))
      .reduce((acc, f) => acc + f.length, 0);
  }, [preview, selectedFileIndices]);

  if (!open) return null;

  const handlePickDir = async () => {
    const chosen = await api.pickDirectory(saveDir || undefined);
    if (chosen) setSaveDir(chosen);
  };

  const toggleFileIndex = (idx: number) => {
    setSelectedFileIndices((prev) => {
      const next = new Set(prev);
      if (next.has(idx)) {
        next.delete(idx);
      } else {
        next.add(idx);
      }
      return next;
    });
  };

  const selectAllFiles = () => {
    if (!preview) return;
    setSelectedFileIndices(new Set(preview.files.map((f) => f.index)));
  };

  const selectVideoFiles = () => {
    if (!preview) return;
    const videos = preview.files.filter((f) => VIDEO_EXT_RE.test(f.name)).map((f) => f.index);
    if (videos.length === 0) {
      onError("该种子中未检测到常见视频文件");
      return;
    }
    setSelectedFileIndices(new Set(videos));
  };

  const invertSelection = () => {
    if (!preview) return;
    setSelectedFileIndices((prev) => {
      const next = new Set<number>();
      for (const f of preview.files) {
        if (!prev.has(f.index)) next.add(f.index);
      }
      return next;
    });
  };

  const submitForm = async () => {
    if (submitting) return;
    setSubmitting(true);

    try {
      if (tab === "links") {
        if (!sourceText.trim()) {
          throw new Error("请粘贴至少一个 HTTP/HTTPS、磁力链或迅雷链接");
        }
        const request: AddTaskRequest = {
          source: sourceText,
          save_dir: saveDir.trim() || undefined,
          file_name: fileName.trim() || undefined,
          threads,
          start_immediately: startImmediately,
        };
        const dups = await api.checkDuplicates(sourceText);
        if (dups.length > 0) {
          setSourceText("");
          setFileName("");
          onClose();
          onDuplicatesDetected(request, dups);
          return;
        }
        const created = await api.addTasks(request);
        setSourceText("");
        setFileName("");
        onSubmitted(`已添加 ${created.length} 个下载任务`);
        onClose();
      } else {
        if (!torrentFile) {
          throw new Error("请先选择一个 .torrent 种子文件");
        }
        if (preview && selectedFileIndices.size === 0) {
          throw new Error("请至少勾选一个要下载的文件");
        }
        const content_base64 = torrentBase64 || (await fileToBase64(torrentFile));
        const onlyFiles =
          preview && selectedFileIndices.size < preview.files.length
            ? Array.from(selectedFileIndices).sort((a, b) => a - b)
            : undefined;

        const task = await api.addTorrentBytes({
          file_name: torrentFile.name,
          content_base64,
          save_dir: saveDir.trim() || undefined,
          start_immediately: startImmediately,
          only_files: onlyFiles,
        });
        setTorrentFile(null);
        setTorrentBase64(null);
        setPreview(null);
        onSubmitted(
          onlyFiles
            ? `已添加种子任务：${task.name}（仅下载 ${onlyFiles.length} 个勾选文件）`
            : `已添加种子任务：${task.name}`
        );
        onClose();
      }
    } catch (err) {
      onError(err instanceof Error ? err.message : String(err));
    } finally {
      setSubmitting(false);
    }
  };

  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    await submitForm();
  };

  return (
    <div className="modal-backdrop" onClick={onClose}>
      <div
        className="modal-card"
        style={{ maxWidth: tab === "torrent" && preview ? 650 : 580 }}
        role="dialog"
        aria-modal="true"
        aria-labelledby="add-task-title"
        onClick={(e) => e.stopPropagation()}
      >
        <div className="modal-header">
          <h2 id="add-task-title">新建下载任务</h2>
          <button className="mini-btn" onClick={onClose} aria-label="关闭">
            <X size={16} />
          </button>
        </div>

        <div className="modal-tabs">
          <button
            type="button"
            className={`tab-btn ${tab === "links" ? "active" : ""}`}
            onClick={() => setTab("links")}
          >
            <Link2 size={15} />
            <span>链接 / 磁力批量添加</span>
          </button>
          <button
            type="button"
            className={`tab-btn ${tab === "torrent" ? "active" : ""}`}
            onClick={() => setTab("torrent")}
          >
            <FileUp size={15} />
            <span>本地 .torrent 种子（可选文件）</span>
          </button>
        </div>

        <form onSubmit={handleSubmit}>
          <div className="modal-body">
            {tab === "links" ? (
              <div className="field-group">
                <label className="field-label" htmlFor="input-download-links">
                  <span>下载链接（每行一条 · Ctrl+Enter 立即下载）</span>
                  {detectedStats.total > 0 && (
                    <span className="mono" style={{ color: "var(--accent)", fontSize: 11.5 }}>
                      识别到 {detectedStats.httpCount} 条 HTTP · {detectedStats.btCount} 条 BT/磁力
                    </span>
                  )}
                </label>
                <textarea
                  id="input-download-links"
                  className="textarea-input"
                  placeholder={
                    "https://example.com/large-video.mp4\nmagnet:?xt=urn:btih:...（自动通过 Mainline DHT 寻源，解析完成后可在详情栏勾选部分文件）\nthunder://..."
                  }
                  value={sourceText}
                  onChange={(e) => setSourceText(e.target.value)}
                  onKeyDown={(e) => {
                    if ((e.ctrlKey || e.metaKey) && e.key === "Enter") {
                      e.preventDefault();
                      void submitForm();
                    }
                  }}
                  autoFocus
                />
                {detectedStats.firstFileHint && (
                  <div style={{ fontSize: 11.5, color: "var(--text-muted)", marginTop: 4 }}>
                    极速识别目标文件：{" "}
                    <span className="mono" style={{ color: "var(--accent-text)" }}>
                      {detectedStats.firstFileHint}
                    </span>
                  </div>
                )}
              </div>
            ) : (
              <div className="field-group">
                <div
                  className="torrent-dropzone"
                  style={{ padding: preview ? "14px 16px" : "26px 20px" }}
                  onClick={() => fileInputRef.current?.click()}
                  onDragOver={(e) => e.preventDefault()}
                  onDrop={(e) => {
                    e.preventDefault();
                    const file = e.dataTransfer.files?.[0];
                    if (file && file.name.toLowerCase().endsWith(".torrent")) {
                      void loadTorrentFile(file);
                    }
                  }}
                >
                  <input
                    ref={fileInputRef}
                    type="file"
                    accept=".torrent"
                    style={{ display: "none" }}
                    onChange={(e) => {
                      const f = e.target.files?.[0];
                      if (f) void loadTorrentFile(f);
                    }}
                  />
                  {torrentFile ? (
                    <div
                      style={{
                        display: "flex",
                        alignItems: "center",
                        justifyContent: "space-between",
                        gap: 10,
                      }}
                    >
                      <div style={{ display: "flex", alignItems: "center", gap: 10, textAlign: "left" }}>
                        <Magnet size={22} color="var(--success)" />
                        <div>
                          <strong style={{ display: "block", fontSize: 13.5 }}>
                            {preview?.name || torrentFile.name}
                          </strong>
                          <span style={{ fontSize: 11.5, color: "var(--text-muted)" }}>
                            {previewLoading
                              ? "正在解析种子文件列表..."
                              : preview
                              ? `共 ${preview.files.length} 个文件 · 总计 ${formatBytes(preview.total_bytes)}`
                              : "点击重新选择 .torrent 文件"}
                          </span>
                        </div>
                      </div>
                      <span className="kind-tag">更换种子</span>
                    </div>
                  ) : (
                    <div style={{ display: "flex", flexDirection: "column", alignItems: "center", gap: 6 }}>
                      <Upload size={26} color="var(--accent)" />
                      <strong>点击选择或拖入 .torrent 种子文件</strong>
                      <span style={{ fontSize: 12, color: "var(--text-muted)" }}>
                        导入后自动解析内部文件清单，支持按需勾选部分文件下载
                      </span>
                    </div>
                  )}
                </div>

                {preview && preview.files.length > 0 && (
                  <div className="torrent-picker-box">
                    <div className="torrent-picker-toolbar">
                      <span className="mono" style={{ fontSize: 12, color: "var(--text-secondary)" }}>
                        <CheckSquare
                          size={13}
                          style={{ verticalAlign: "-2px", marginRight: 5, color: "var(--accent)" }}
                        />
                        已选 {selectedFileIndices.size}/{preview.files.length} 项 ·{" "}
                        <strong style={{ color: "var(--text-primary)" }}>
                          {formatBytes(selectedBytes)}
                        </strong>
                      </span>
                      <div className="picker-chip-group">
                        <button type="button" className="picker-chip" onClick={selectAllFiles}>
                          全选
                        </button>
                        <button type="button" className="picker-chip" onClick={selectVideoFiles}>
                          仅选视频
                        </button>
                        <button type="button" className="picker-chip" onClick={invertSelection}>
                          反选
                        </button>
                      </div>
                    </div>

                    <div className="torrent-picker-list">
                      {preview.files.map((f) => {
                        const checked = selectedFileIndices.has(f.index);
                        return (
                          <label
                            key={f.index}
                            className={`torrent-picker-row ${checked ? "" : "unchecked"}`}
                          >
                            <input
                              type="checkbox"
                              checked={checked}
                              onChange={() => toggleFileIndex(f.index)}
                            />
                            <span className="torrent-picker-name" title={f.name}>
                              {f.name}
                            </span>
                            <span className="torrent-picker-size mono">
                              {formatBytes(f.length)}
                            </span>
                          </label>
                        );
                      })}
                    </div>
                  </div>
                )}
              </div>
            )}

            <div className="field-group">
              <label className="field-label" htmlFor="input-save-dir">
                <span>保存目录</span>
              </label>
              <div className="input-row">
                <input
                  id="input-save-dir"
                  className="text-input mono"
                  type="text"
                  value={saveDir}
                  onChange={(e) => setSaveDir(e.target.value)}
                  placeholder="默认下载目录"
                />
                {isTauriRuntime() && (
                  <button type="button" className="ghost-btn" onClick={handlePickDir}>
                    <FolderOpen size={15} />
                    <span>浏览</span>
                  </button>
                )}
              </div>
            </div>

            {tab === "links" && (
              <div className="two-col">
                <div className="field-group">
                  <label className="field-label" htmlFor="input-custom-name">
                    <span>自定义文件名（可选，单任务生效）</span>
                  </label>
                  <input
                    id="input-custom-name"
                    className="text-input"
                    type="text"
                    value={fileName}
                    onChange={(e) => setFileName(e.target.value)}
                    placeholder="留空自动识别"
                  />
                </div>

                <div className="field-group">
                  <label className="field-label" htmlFor="input-threads">
                    <span>HTTP 并发分片线程</span>
                    <span className="mono" style={{ color: "var(--accent)" }}>
                      {threads} 线程
                    </span>
                  </label>
                  <input
                    id="input-threads"
                    type="range"
                    min={1}
                    max={64}
                    value={threads}
                    onChange={(e) => setThreads(Number(e.target.value))}
                    style={{ marginTop: 8, accentColor: "var(--accent)" }}
                  />
                </div>
              </div>
            )}
          </div>

          <div className="modal-footer">
            <label className="checkbox-row">
              <input
                type="checkbox"
                checked={startImmediately}
                onChange={(e) => setStartImmediately(e.target.checked)}
              />
              <span>添加后立即开始全速下载</span>
            </label>

            <div style={{ display: "flex", gap: 8 }}>
              <button type="button" className="ghost-btn" onClick={onClose}>
                取消
              </button>
              <button
                id="btn-submit-task"
                type="submit"
                className="primary-btn"
                disabled={submitting || previewLoading}
              >
                {submitting ? "正在创建..." : "开始下载"}
              </button>
            </div>
          </div>
        </form>
      </div>
    </div>
  );
};
