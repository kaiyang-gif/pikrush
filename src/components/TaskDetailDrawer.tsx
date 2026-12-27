import React, { useEffect, useMemo, useState } from "react";
import {
  Activity,
  Archive,
  Check,
  CheckCircle2,
  Copy,
  FolderOpen,
  Link2,
  ShieldCheck,
  X,
  XCircle,
} from "lucide-react";
import { api, formatBytes, formatSpeed, isTauriRuntime } from "../api";
import type { DownloadTask, ExtractArchiveResult, FileChecksumResult } from "../types";

interface TaskDetailDrawerProps {
  task: DownloadTask | null;
  speedHistory: number[];
  onClose: () => void;
  onUpdateTorrentFiles: (taskId: string, onlyFiles: number[]) => Promise<void>;
  onRefreshSource: (
    taskId: string,
    newSource: string,
    headers?: Record<string, string>
  ) => Promise<void>;
  onToast: (msg: string, isError?: boolean) => void;
}

const VIDEO_EXT_RE = /\.(mp4|mkv|avi|mov|wmv|flv|webm|m4v|ts|rmvb|mpg|mpeg)$/i;

export const TaskDetailDrawer: React.FC<TaskDetailDrawerProps> = ({
  task,
  speedHistory,
  onClose,
  onUpdateTorrentFiles,
  onRefreshSource,
  onToast,
}) => {
  const [draftSelection, setDraftSelection] = useState<Set<number> | null>(null);
  const [applying, setApplying] = useState(false);

  // Expired-link URL refresh state
  const [refreshOpen, setRefreshOpen] = useState(false);
  const [newUrlInput, setNewUrlInput] = useState("");
  const [newRefererInput, setNewRefererInput] = useState("");
  const [refreshingUrl, setRefreshingUrl] = useState(false);

  // Checksum verification state
  const [expectedHash, setExpectedHash] = useState("");
  const [checksumLoading, setChecksumLoading] = useState(false);
  const [checksumResult, setChecksumResult] = useState<FileChecksumResult | null>(null);

  // ZIP extraction state
  const [extracting, setExtracting] = useState(false);
  const [extractResult, setExtractResult] = useState<ExtractArchiveResult | null>(null);

  // Reset local panels whenever switching to a different task
  useEffect(() => {
    setDraftSelection(null);
    setRefreshOpen(false);
    setNewUrlInput("");
    setNewRefererInput("");
    setExpectedHash("");
    setChecksumResult(null);
    setExtractResult(null);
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

  const handleRefreshUrlSubmit = async () => {
    const trimmed = newUrlInput.trim();
    if (!trimmed) {
      onToast("请先粘贴刷新后的新下载地址", true);
      return;
    }
    setRefreshingUrl(true);
    try {
      const headers = newRefererInput.trim()
        ? { Referer: newRefererInput.trim() }
        : undefined;
      await onRefreshSource(task.id, trimmed, headers);
      setRefreshOpen(false);
      setNewUrlInput("");
      setNewRefererInput("");
    } finally {
      setRefreshingUrl(false);
    }
  };

  const handleRunChecksum = async () => {
    setChecksumLoading(true);
    try {
      const res = await api.verifyTaskChecksum(task.id, expectedHash);
      setChecksumResult(res);
      if (res.matched === true) {
        onToast(`校验通过！${res.matched_algorithm || "哈希"} 完全一致（${res.elapsed_ms}ms）`);
      } else if (res.matched === false) {
        onToast("警告：文件哈希与预期校验码不匹配！", true);
      } else {
        onToast(`哈希计算完成（耗时 ${res.elapsed_ms}ms）`);
      }
    } catch (err) {
      onToast(err instanceof Error ? err.message : String(err), true);
    } finally {
      setChecksumLoading(false);
    }
  };

  const handleExtractZip = async () => {
    setExtracting(true);
    try {
      const res = await api.extractTaskArchive(task.id);
      setExtractResult(res);
      onToast(`解压成功：共释放 ${res.extracted_files} 个文件`);
    } catch (err) {
      onToast(err instanceof Error ? err.message : String(err), true);
    } finally {
      setExtracting(false);
    }
  };

  const selectedBytes = task.files
    .filter((f) => activeSelection.has(f.index))
    .reduce((sum, f) => sum + f.length, 0);

  const canRefreshUrl =
    (task.kind === "http" || task.kind === "hls") &&
    task.status !== "completed" &&
    task.status !== "seeding";

  const isCompletedFile =
    task.status === "completed" &&
    Boolean(task.file_path) &&
    task.kind !== "torrent";

  const isCompletedZip =
    isCompletedFile && (task.file_path || task.name).toLowerCase().endsWith(".zip");

  // Compute 60s speed waveform chart SVG geometry
  const chartData = speedHistory.length > 1 ? speedHistory : [0, task.download_speed];
  const peakSpeed = Math.max(...chartData, task.download_speed, 0);
  const nonZero = chartData.filter((v) => v > 0);
  const avgSpeed = nonZero.length
    ? Math.round(nonZero.reduce((a, b) => a + b, 0) / nonZero.length)
    : 0;
  const chartMax = Math.max(peakSpeed, 128 * 1024);
  const cw = 300;
  const ch = 68;
  const pts = chartData.map((v, i) => {
    const x = (i / Math.max(chartData.length - 1, 1)) * cw;
    const y = ch - Math.max(3, (v / chartMax) * (ch - 10));
    return `${x.toFixed(1)},${y.toFixed(1)}`;
  });
  const linePath = `M ${pts.join(" L ")}`;
  const areaPath = `M 0,${ch} L ${pts.join(" L ")} L ${cw},${ch} Z`;

  return (
    <aside className="detail-drawer" aria-label="任务详情">
      <div className="drawer-header">
        <h3>任务详情</h3>
        <button className="mini-btn" onClick={onClose} title="关闭详情">
          <X size={15} />
        </button>
      </div>

      <div className="drawer-body">
        {/* Live 60s Speed Waveform Card */}
        <div>
          <h4 className="detail-section-title" style={{ display: "flex", alignItems: "center", gap: 6 }}>
            <Activity size={13} color="var(--accent-bright)" />
            <span>实时速率波形（近 60 秒）</span>
          </h4>
          <div className="detail-chart-card">
            <div className="detail-chart-metrics mono">
              <span>
                当前 <strong style={{ color: "var(--accent-bright)" }}>{formatSpeed(task.download_speed)}</strong>
              </span>
              <span>
                峰值 <strong>{formatSpeed(peakSpeed)}</strong>
              </span>
              <span>
                均值 <strong>{formatSpeed(avgSpeed)}</strong>
              </span>
            </div>
            <div className="detail-chart-svg">
              <svg viewBox={`0 0 ${cw} ${ch}`} width="100%" height="100%" preserveAspectRatio="none">
                <defs>
                  <linearGradient id="taskDetailGrad" x1="0" y1="0" x2="0" y2="1">
                    <stop offset="0%" stopColor="var(--accent)" stopOpacity="0.42" />
                    <stop offset="100%" stopColor="var(--accent)" stopOpacity="0.02" />
                  </linearGradient>
                </defs>
                <line x1="0" y1={ch * 0.33} x2={cw} y2={ch * 0.33} stroke="rgba(212,175,55,0.12)" strokeDasharray="3 3" />
                <line x1="0" y1={ch * 0.66} x2={cw} y2={ch * 0.66} stroke="rgba(212,175,55,0.12)" strokeDasharray="3 3" />
                <path d={areaPath} fill="url(#taskDetailGrad)" />
                <path
                  d={linePath}
                  fill="none"
                  stroke="var(--accent-bright)"
                  strokeWidth="2"
                  strokeLinecap="round"
                  strokeLinejoin="round"
                />
              </svg>
            </div>
          </div>
        </div>

        {/* Expired-Link URL Refresh Panel */}
        {canRefreshUrl && (
          <div className="detail-tool-card">
            <div className="detail-tool-head">
              <span style={{ display: "flex", alignItems: "center", gap: 6, fontWeight: 600, fontSize: 12.5 }}>
                <Link2 size={14} color="var(--accent-bright)" />
                <span>链接过期断点续传</span>
              </span>
              <button
                type="button"
                className="picker-chip"
                onClick={() => setRefreshOpen((v) => !v)}
              >
                {refreshOpen ? "收起" : "更新下载地址"}
              </button>
            </div>
            {refreshOpen ? (
              <div style={{ display: "flex", flexDirection: "column", gap: 8, marginTop: 8 }}>
                <div style={{ fontSize: 11.5, color: "var(--text-muted)", lineHeight: 1.5 }}>
                  保留硬盘已下载的 {formatBytes(task.downloaded_bytes)} 缓存进度，换上新直链后核对体积一致即可接着续传。
                </div>
                <input
                  className="text-input mono"
                  style={{ fontSize: 12 }}
                  placeholder="粘贴重新获取的新 HTTP/HTTPS 下载链接..."
                  value={newUrlInput}
                  onChange={(e) => setNewUrlInput(e.target.value)}
                />
                <input
                  className="text-input mono"
                  style={{ fontSize: 12 }}
                  placeholder="可选：新页面 Referer（如网盘防盗链需要）"
                  value={newRefererInput}
                  onChange={(e) => setNewRefererInput(e.target.value)}
                />
                <button
                  type="button"
                  className="primary-btn"
                  style={{ height: 32, justifyContent: "center" }}
                  disabled={refreshingUrl || !newUrlInput.trim()}
                  onClick={() => void handleRefreshUrlSubmit()}
                >
                  <Link2 size={13} />
                  <span>{refreshingUrl ? "正在验证并衔接断点..." : "验证并从断点继续下载"}</span>
                </button>
              </div>
            ) : (
              <div style={{ fontSize: 11.5, color: "var(--text-muted)", marginTop: 4 }}>
                网盘/视频直链过期报 403/410 时，点右上角换新链接接着下，无需重头开始。
              </div>
            )}
          </div>
        )}

        {/* Completed File Tools: SHA-256/MD5 Verification & ZIP Extract */}
        {isCompletedFile && (
          <div className="detail-tool-card">
            <div className="detail-tool-head">
              <span style={{ display: "flex", alignItems: "center", gap: 6, fontWeight: 600, fontSize: 12.5 }}>
                <ShieldCheck size={14} color="var(--accent-bright)" />
                <span>文件完整性校验（SHA-256 / MD5）</span>
              </span>
            </div>
            <div style={{ display: "flex", gap: 6, marginTop: 8 }}>
              <input
                className="text-input mono"
                style={{ fontSize: 11.5, flex: 1 }}
                placeholder="可选：粘贴官方 SHA-256 或 MD5 对比..."
                value={expectedHash}
                onChange={(e) => setExpectedHash(e.target.value)}
              />
              <button
                type="button"
                className="primary-btn"
                style={{ height: 32, padding: "0 11px", fontSize: 12 }}
                disabled={checksumLoading}
                onClick={() => void handleRunChecksum()}
              >
                {checksumLoading ? "计算中..." : "校验"}
              </button>
            </div>

            {checksumResult && (
              <div className="checksum-result-box mono">
                {checksumResult.matched !== null && checksumResult.matched !== undefined && (
                  <div className={`checksum-verdict ${checksumResult.matched ? "ok" : "bad"}`}>
                    {checksumResult.matched ? (
                      <>
                        <CheckCircle2 size={14} />
                        <span>
                          校验通过（{checksumResult.matched_algorithm || "哈希"} 完全一致 ·{" "}
                          {checksumResult.elapsed_ms}ms）
                        </span>
                      </>
                    ) : (
                      <>
                        <XCircle size={14} />
                        <span>校验不匹配！文件可能已损坏或与官方校验码不一致</span>
                      </>
                    )}
                  </div>
                )}
                <div className="checksum-row">
                  <span className="detail-k">SHA-256</span>
                  <div className="checksum-val-row">
                    <span>{checksumResult.sha256}</span>
                    <button
                      type="button"
                      className="mini-btn"
                      title="复制 SHA-256"
                      onClick={() => {
                        navigator.clipboard?.writeText(checksumResult.sha256);
                        onToast("已复制 SHA-256");
                      }}
                    >
                      <Copy size={11} />
                    </button>
                  </div>
                </div>
                <div className="checksum-row">
                  <span className="detail-k">MD5</span>
                  <div className="checksum-val-row">
                    <span>{checksumResult.md5}</span>
                    <button
                      type="button"
                      className="mini-btn"
                      title="复制 MD5"
                      onClick={() => {
                        navigator.clipboard?.writeText(checksumResult.md5);
                        onToast("已复制 MD5");
                      }}
                    >
                      <Copy size={11} />
                    </button>
                  </div>
                </div>
              </div>
            )}

            {isCompletedZip && (
              <div style={{ marginTop: 10, paddingTop: 10, borderTop: "1px solid var(--border)" }}>
                <div style={{ display: "flex", alignItems: "center", justifyContent: "space-between", gap: 8 }}>
                  <span style={{ display: "flex", alignItems: "center", gap: 6, fontSize: 12.5, fontWeight: 600 }}>
                    <Archive size={14} color="var(--accent-bright)" />
                    <span>ZIP 压缩包安全解压</span>
                  </span>
                  <button
                    type="button"
                    className="ghost-btn"
                    style={{ height: 28, fontSize: 12 }}
                    disabled={extracting}
                    onClick={() => void handleExtractZip()}
                  >
                    {extracting ? "解压中..." : "一键解压"}
                  </button>
                </div>
                {extractResult && (
                  <div style={{ marginTop: 8, fontSize: 11.5, color: "var(--success)", display: "flex", alignItems: "center", justifyContent: "space-between", gap: 6 }}>
                    <span>
                      ✓ 已解压 {extractResult.extracted_files} 个文件 ({formatBytes(extractResult.total_bytes)})
                    </span>
                    {isTauriRuntime() && (
                      <button
                        type="button"
                        className="picker-chip"
                        onClick={() => void api.openPath(extractResult.output_dir)}
                      >
                        <FolderOpen size={11} /> 打开目录
                      </button>
                    )}
                  </div>
                )}
              </div>
            )}
          </div>
        )}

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

        {(task.kind === "http" || task.kind === "yt_dlp") && task.segments.length > 0 && (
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
