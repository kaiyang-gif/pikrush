import React, { useEffect, useMemo, useRef, useState } from "react";
import {
  CheckSquare,
  FileUp,
  FolderOpen,
  Link2,
  ListVideo,
  Loader2,
  Magnet,
  Subtitles,
  Upload,
  X,
} from "lucide-react";
import { api, fileToBase64, formatBytes, isTauriRuntime } from "../api";
import type {
  AddTaskRequest,
  DuplicateTaskMatch,
  EngineSettings,
  OpenTorrentFilePayload,
  PlaylistInspectResponse,
  TorrentPreviewResponse,
} from "../types";

interface AddTaskModalProps {
  open: boolean;
  initialFile: File | null;
  initialTorrentPayload?: OpenTorrentFilePayload | null;
  initialSource?: string;
  settings: EngineSettings | null;
  onClose: () => void;
  onSubmitted: (msg: string) => void;
  onDuplicatesDetected: (request: AddTaskRequest, duplicates: DuplicateTaskMatch[]) => void;
  onError: (err: string) => void;
}

const VIDEO_EXT_RE = /\.(mp4|mkv|avi|mov|wmv|flv|webm|m4v|ts|rmvb|mpg|mpeg)$/i;

function formatDuration(sec?: number | null): string {
  if (!sec || sec <= 0) return "--:--";
  const h = Math.floor(sec / 3600);
  const m = Math.floor((sec % 3600) / 60);
  const s = Math.floor(sec % 60);
  const pad = (n: number) => String(n).padStart(2, "0");
  return h > 0 ? `${h}:${pad(m)}:${pad(s)}` : `${m}:${pad(s)}`;
}

export const AddTaskModal: React.FC<AddTaskModalProps> = ({
  open,
  initialFile,
  initialTorrentPayload,
  initialSource,
  settings,
  onClose,
  onSubmitted,
  onDuplicatesDetected,
  onError,
}) => {
  const [tab, setTab] = useState<"links" | "torrent">(
    initialFile || initialTorrentPayload ? "torrent" : "links"
  );
  const [sourceText, setSourceText] = useState("");
  const [saveDir, setSaveDir] = useState(settings?.download_dir || "");
  const [fileName, setFileName] = useState("");
  const [threads, setThreads] = useState(settings?.http_threads || 16);
  const [startImmediately, setStartImmediately] = useState(true);

  // YouTube / video options & playlist batch picker
  const [ytQuality, setYtQuality] = useState("best");
  const [downloadSubtitles, setDownloadSubtitles] = useState(
    Boolean(settings?.download_subtitles)
  );
  const [embedThumbnail, setEmbedThumbnail] = useState(
    Boolean(settings?.embed_thumbnail)
  );
  const [playlistLoading, setPlaylistLoading] = useState(false);
  const [playlistInfo, setPlaylistInfo] = useState<PlaylistInspectResponse | null>(null);
  const [selectedPlaylistIdx, setSelectedPlaylistIdx] = useState<Set<number>>(new Set());

  // Torrent state
  const [torrentFileName, setTorrentFileName] = useState<string | null>(null);
  const [torrentBase64, setTorrentBase64] = useState<string | null>(null);
  const [preview, setPreview] = useState<TorrentPreviewResponse | null>(null);
  const [previewLoading, setPreviewLoading] = useState(false);
  const [selectedFileIndices, setSelectedFileIndices] = useState<Set<number>>(new Set());
  const [submitting, setSubmitting] = useState(false);
  const fileInputRef = useRef<HTMLInputElement | null>(null);

  const loadTorrentFromBase64 = async (name: string, b64: string) => {
    setTorrentFileName(name);
    setTorrentBase64(b64);
    setPreview(null);
    setPreviewLoading(true);
    try {
      const info = await api.previewTorrentBytes({
        file_name: name,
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

  const loadTorrentFile = async (file: File) => {
    try {
      const b64 = await fileToBase64(file);
      await loadTorrentFromBase64(file.name, b64);
    } catch (err) {
      onError(err instanceof Error ? err.message : String(err));
    }
  };

  useEffect(() => {
    if (open) {
      setSaveDir(settings?.download_dir || "");
      setThreads(settings?.http_threads || 16);
      setDownloadSubtitles(Boolean(settings?.download_subtitles));
      setEmbedThumbnail(Boolean(settings?.embed_thumbnail));
      setPlaylistInfo(null);
      setSelectedPlaylistIdx(new Set());
      if (initialTorrentPayload) {
        setTab("torrent");
        void loadTorrentFromBase64(
          initialTorrentPayload.file_name,
          initialTorrentPayload.content_base64
        );
      } else if (initialFile) {
        setTab("torrent");
        void loadTorrentFile(initialFile);
      } else if (initialSource) {
        setTab("links");
        setSourceText(initialSource);
      }
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open, settings, initialFile, initialTorrentPayload, initialSource]);

  const detectedStats = useMemo(() => {
    const lines = sourceText
      .split(/\r?\n/)
      .map((l) => l.trim())
      .filter(Boolean);
    let httpCount = 0;
    let btCount = 0;
    let ytCount = 0;
    let firstFileHint = "";
    let playlistCandidate: string | null = null;
    for (const l of lines) {
      const low = l.toLowerCase();
      if (
        low.startsWith("magnet:?") ||
        /^[0-9a-f]{40}$/i.test(l) ||
        low.includes(".torrent")
      ) {
        btCount++;
      } else if (
        low.includes("youtube.com/") ||
        low.includes("youtu.be/") ||
        low.includes("music.youtube.com/")
      ) {
        ytCount++;
        if (
          !playlistCandidate &&
          (low.includes("list=") || low.includes("/playlist") || low.includes("/@") || low.includes("/channel/"))
        ) {
          playlistCandidate = l;
        }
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
          // ignore
        }
      }
    }
    if (!playlistCandidate && lines.length === 1 && ytCount === 1) {
      playlistCandidate = lines[0];
    }
    return { total: lines.length, httpCount, btCount, ytCount, firstFileHint, playlistCandidate };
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

  const handleInspectPlaylist = async () => {
    const target = detectedStats.playlistCandidate || sourceText.trim().split(/\r?\n/)[0]?.trim();
    if (!target) {
      onError("请先粘贴 YouTube 合集或播放列表链接");
      return;
    }
    setPlaylistLoading(true);
    setPlaylistInfo(null);
    try {
      const info = await api.inspectPlaylist(target);
      setPlaylistInfo(info);
      setSelectedPlaylistIdx(new Set(info.entries.map((e) => e.index)));
    } catch (err) {
      onError(err instanceof Error ? err.message : String(err));
    } finally {
      setPlaylistLoading(false);
    }
  };

  const toggleFileIndex = (idx: number) => {
    setSelectedFileIndices((prev) => {
      const next = new Set(prev);
      if (next.has(idx)) next.delete(idx);
      else next.add(idx);
      return next;
    });
  };

  const togglePlaylistIndex = (idx: number) => {
    setSelectedPlaylistIdx((prev) => {
      const next = new Set(prev);
      if (next.has(idx)) next.delete(idx);
      else next.add(idx);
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
        // Batch download checked YouTube playlist items if playlist was inspected
        if (playlistInfo && playlistInfo.entries.length > 0) {
          const chosen = playlistInfo.entries.filter((e) => selectedPlaylistIdx.has(e.index));
          if (chosen.length === 0) {
            throw new Error("请至少勾选一个播放列表视频");
          }
          let totalAdded = 0;
          for (const entry of chosen) {
            const added = await api.addTasks({
              source: entry.url,
              save_dir: saveDir.trim() || undefined,
              file_name: `${entry.title}.mp4`,
              threads,
              quality: ytQuality,
              download_subtitles: downloadSubtitles,
              embed_thumbnail: embedThumbnail,
              start_immediately: startImmediately,
            });
            totalAdded += added.length;
          }
          setSourceText("");
          setFileName("");
          setPlaylistInfo(null);
          onSubmitted(`已批量添加播放列表中的 ${totalAdded} 个视频任务`);
          onClose();
          return;
        }

        if (!sourceText.trim()) {
          throw new Error("请粘贴至少一个 HTTP/HTTPS、YouTube、磁力链或迅雷链接");
        }
        const request: AddTaskRequest = {
          source: sourceText,
          save_dir: saveDir.trim() || undefined,
          file_name: fileName.trim() || undefined,
          threads,
          quality: detectedStats.ytCount > 0 ? ytQuality : undefined,
          download_subtitles: detectedStats.ytCount > 0 ? downloadSubtitles : undefined,
          embed_thumbnail: detectedStats.ytCount > 0 ? embedThumbnail : undefined,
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
        if (!torrentFileName || !torrentBase64) {
          throw new Error("请先选择一个 .torrent 种子文件");
        }
        if (preview && selectedFileIndices.size === 0) {
          throw new Error("请至少勾选一个要下载的文件");
        }
        const onlyFiles =
          preview && selectedFileIndices.size < preview.files.length
            ? Array.from(selectedFileIndices).sort((a, b) => a - b)
            : undefined;

        const task = await api.addTorrentBytes({
          file_name: torrentFileName,
          content_base64: torrentBase64,
          save_dir: saveDir.trim() || undefined,
          start_immediately: startImmediately,
          only_files: onlyFiles,
        });
        setTorrentFileName(null);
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
        style={{ maxWidth: (tab === "torrent" && preview) || playlistInfo ? 670 : 590 }}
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
            <span>链接 / 磁力 / 播放列表</span>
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
                      {detectedStats.ytCount > 0 ? `${detectedStats.ytCount} 条视频 · ` : ""}
                      {detectedStats.httpCount} 条 HTTP · {detectedStats.btCount} 条 BT/磁力
                    </span>
                  )}
                </label>
                <textarea
                  id="input-download-links"
                  className="textarea-input"
                  placeholder={
                    "https://example.com/large-file.zip\nhttps://www.youtube.com/playlist?list=...（支持合集勾选批量下载 + 字幕/封面）\nmagnet:?xt=urn:btih:..."
                  }
                  value={sourceText}
                  onChange={(e) => {
                    setSourceText(e.target.value);
                    if (playlistInfo) setPlaylistInfo(null);
                  }}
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

                {/* YouTube / Video quality, playlist inspect, subtitle & thumbnail options */}
                {detectedStats.ytCount > 0 && (
                  <div className="yt-options-box">
                    <div className="yt-options-row">
                      <div style={{ display: "flex", alignItems: "center", gap: 8, flexWrap: "wrap" }}>
                        <select
                          className="speed-select"
                          value={ytQuality}
                          onChange={(e) => setYtQuality(e.target.value)}
                          title="优先画质"
                        >
                          <option value="best">最高画质 MP4</option>
                          <option value="2160p">4K 2160P</option>
                          <option value="1440p">2K 1440P</option>
                          <option value="1080p">1080P 全高清</option>
                          <option value="720p">720P 高清</option>
                          <option value="audio">仅提取高音质 M4A</option>
                        </select>

                        <label className="yt-check-chip">
                          <input
                            type="checkbox"
                            checked={downloadSubtitles}
                            onChange={(e) => setDownloadSubtitles(e.target.checked)}
                          />
                          <Subtitles size={13} />
                          <span>中英字幕 (.srt)</span>
                        </label>

                        <label className="yt-check-chip">
                          <input
                            type="checkbox"
                            checked={embedThumbnail}
                            onChange={(e) => setEmbedThumbnail(e.target.checked)}
                          />
                          <span>保存封面 (.jpg)</span>
                        </label>
                      </div>

                      {detectedStats.playlistCandidate && (
                        <button
                          type="button"
                          className="ghost-btn"
                          style={{ height: 28, fontSize: 12 }}
                          disabled={playlistLoading}
                          onClick={() => void handleInspectPlaylist()}
                        >
                          {playlistLoading ? (
                            <Loader2 size={13} className="spin" />
                          ) : (
                            <ListVideo size={13} />
                          )}
                          <span>{playlistLoading ? "解析合集中..." : "解析合集 / 播放列表"}</span>
                        </button>
                      )}
                    </div>

                    {playlistInfo && (
                      <div className="torrent-picker-box" style={{ marginTop: 10 }}>
                        <div className="torrent-picker-toolbar">
                          <span style={{ fontSize: 12, color: "var(--text-secondary)" }}>
                            <strong style={{ color: "var(--accent-bright)" }}>{playlistInfo.title}</strong>
                            {" · "}已选 {selectedPlaylistIdx.size}/{playlistInfo.entries.length} 个视频
                          </span>
                          <div className="picker-chip-group">
                            <button
                              type="button"
                              className="picker-chip"
                              onClick={() =>
                                setSelectedPlaylistIdx(
                                  new Set(playlistInfo.entries.map((e) => e.index))
                                )
                              }
                            >
                              全选
                            </button>
                            <button
                              type="button"
                              className="picker-chip"
                              onClick={() => setSelectedPlaylistIdx(new Set())}
                            >
                              清空
                            </button>
                          </div>
                        </div>
                        <div className="torrent-picker-list">
                          {playlistInfo.entries.map((entry) => {
                            const checked = selectedPlaylistIdx.has(entry.index);
                            return (
                              <label
                                key={`${entry.index}-${entry.id}`}
                                className={`torrent-picker-row ${checked ? "" : "unchecked"}`}
                              >
                                <input
                                  type="checkbox"
                                  checked={checked}
                                  onChange={() => togglePlaylistIndex(entry.index)}
                                />
                                <span className="mono" style={{ fontSize: 11, color: "var(--text-muted)", minWidth: 24 }}>
                                  #{entry.index}
                                </span>
                                <span className="torrent-picker-name" title={entry.title}>
                                  {entry.title}
                                </span>
                                <span className="torrent-picker-size mono">
                                  {formatDuration(entry.duration_sec)}
                                </span>
                              </label>
                            );
                          })}
                        </div>
                      </div>
                    )}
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
                  {torrentFileName ? (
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
                            {preview?.name || torrentFileName}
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

            {tab === "links" && !playlistInfo && (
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
                disabled={submitting || previewLoading || playlistLoading}
              >
                {submitting
                  ? "正在创建..."
                  : playlistInfo
                  ? `批量下载 (${selectedPlaylistIdx.size})`
                  : "开始下载"}
              </button>
            </div>
          </div>
        </form>
      </div>
    </div>
  );
};
