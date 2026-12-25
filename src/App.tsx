import React, { useCallback, useEffect, useMemo, useState } from "react";
import { Upload } from "lucide-react";
import { api } from "./api";
import { AddTaskModal } from "./components/AddTaskModal";
import { ClipboardDetectModal } from "./components/ClipboardDetectModal";
import { HeaderBar } from "./components/HeaderBar";
import { SettingsView } from "./components/SettingsView";
import { Sidebar } from "./components/Sidebar";
import { TaskDetailDrawer } from "./components/TaskDetailDrawer";
import { TaskList } from "./components/TaskList";
import type {
  ClipboardDetectedPayload,
  DownloadTask,
  EngineSettings,
  EngineSnapshot,
  GlobalStats,
  NavFilter,
} from "./types";

const EMPTY_STATS: GlobalStats = {
  download_speed: 0,
  upload_speed: 0,
  active_count: 0,
  queued_count: 0,
  completed_count: 0,
  paused_count: 0,
  error_count: 0,
  dht_enabled: true,
  dht_peers: 0,
  speed_limit_bps: 0,
  bt_engine_name: "aria2",
  cf_worker_active: false,
};

export const App: React.FC = () => {
  const [snapshot, setSnapshot] = useState<EngineSnapshot>({
    tasks: [],
    stats: EMPTY_STATS,
  });
  const [settings, setSettings] = useState<EngineSettings | null>(null);
  const [activeNav, setActiveNav] = useState<NavFilter>("all");
  const [searchQuery, setSearchQuery] = useState("");
  const [selectedTaskId, setSelectedTaskId] = useState<string | null>(null);
  const [addModalOpen, setAddModalOpen] = useState(false);
  const [droppedTorrent, setDroppedTorrent] = useState<File | null>(null);
  const [prefillSource, setPrefillSource] = useState<string | undefined>(undefined);
  const [clipboardPayload, setClipboardPayload] = useState<ClipboardDetectedPayload | null>(null);
  const [isDraggingFile, setIsDraggingFile] = useState(false);
  const [speedHistory, setSpeedHistory] = useState<number[]>(() => Array(28).fill(0));
  const [theme, setTheme] = useState<"light" | "dark">(() => {
    return (localStorage.getItem("pikrush-theme-v3") as "light" | "dark") || "dark";
  });
  const [toast, setToast] = useState<{ text: string; isError?: boolean } | null>(null);
  const [deleteDialogTask, setDeleteDialogTask] = useState<DownloadTask | null>(null);
  const [deleteLocalFiles, setDeleteLocalFiles] = useState(false);

  const showToast = useCallback((text: string, isError = false) => {
    setToast({ text, isError });
  }, []);

  useEffect(() => {
    if (!toast) return;
    const t = setTimeout(() => setToast(null), 3200);
    return () => clearTimeout(t);
  }, [toast]);

  useEffect(() => {
    document.documentElement.setAttribute("data-theme", theme);
    localStorage.setItem("pikrush-theme-v3", theme);
  }, [theme]);

  // Initial load + live subscription + clipboard link watcher
  useEffect(() => {
    let mounted = true;
    api
      .getSnapshot()
      .then((snap) => {
        if (mounted) setSnapshot(snap);
      })
      .catch((err) => showToast(`连接 Rust 引擎失败: ${err.message}`, true));

    api
      .getSettings()
      .then((s) => {
        if (mounted) setSettings(s);
      })
      .catch(() => {});

    const unsub = api.subscribeSnapshots((snap) => {
      if (!mounted) return;
      setSnapshot(snap);
      setSpeedHistory((prev) => [...prev.slice(1), snap.stats.download_speed]);
    });

    const unsubClipboard = api.subscribeClipboardDetected((payload) => {
      if (!mounted) return;
      setClipboardPayload(payload);
    });

    return () => {
      mounted = false;
      unsub();
      unsubClipboard();
    };
  }, [showToast]);

  // Global keyboard shortcut: Ctrl/Cmd + N -> New download
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "n") {
        e.preventDefault();
        setDroppedTorrent(null);
        setPrefillSource(undefined);
        setAddModalOpen(true);
      } else if (e.key === "Escape") {
        setAddModalOpen(false);
        setDeleteDialogTask(null);
        setClipboardPayload(null);
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, []);

  const filteredTasks = useMemo(() => {
    const q = searchQuery.trim().toLowerCase();
    return snapshot.tasks.filter((t) => {
      if (activeNav === "active") {
        if (!["downloading", "fetching_meta", "queued"].includes(t.status)) return false;
      } else if (activeNav === "paused") {
        if (t.status !== "paused") return false;
      } else if (activeNav === "completed") {
        if (!["completed", "seeding"].includes(t.status)) return false;
      } else if (activeNav === "error") {
        if (t.status !== "error") return false;
      }
      if (q) {
        const hay = `${t.name} ${t.source} ${t.info_hash ?? ""}`.toLowerCase();
        return hay.includes(q);
      }
      return true;
    });
  }, [snapshot.tasks, activeNav, searchQuery]);

  const selectedTask = useMemo(
    () => snapshot.tasks.find((t) => t.id === selectedTaskId) ?? null,
    [snapshot.tasks, selectedTaskId]
  );

  const handleQuickSpeedLimit = async (bps: number) => {
    if (!settings) return;
    try {
      const updated = await api.updateSettings({
        ...settings,
        max_download_speed_bps: bps,
      });
      setSettings(updated);
      showToast(bps === 0 ? "已切换为全速不限速模式" : "已更新全局下载限速");
    } catch (err) {
      showToast(err instanceof Error ? err.message : String(err), true);
    }
  };

  const handleConfirmDelete = async () => {
    if (!deleteDialogTask) return;
    try {
      await api.deleteTask(deleteDialogTask.id, deleteLocalFiles);
      if (selectedTaskId === deleteDialogTask.id) setSelectedTaskId(null);
      showToast("已删除任务");
    } catch (err) {
      showToast(err instanceof Error ? err.message : String(err), true);
    } finally {
      setDeleteDialogTask(null);
      setDeleteLocalFiles(false);
    }
  };

  const handleUpdateTorrentFiles = async (taskId: string, onlyFiles: number[]) => {
    try {
      await api.updateTorrentFiles(taskId, onlyFiles);
      showToast(`已更新文件选择（当前下载 ${onlyFiles.length} 个文件）`);
    } catch (err) {
      showToast(err instanceof Error ? err.message : String(err), true);
      throw err;
    }
  };

  const handleClipboardDownloadNow = async (source: string, saveDir?: string) => {
    try {
      const created = await api.addTasks({
        source,
        save_dir: saveDir,
        start_immediately: true,
      });
      showToast(`已从剪贴板开始 ${created.length} 个高速下载任务`);
    } catch (err) {
      showToast(err instanceof Error ? err.message : String(err), true);
      throw err;
    }
  };

  return (
    <div
      className="app-shell"
      onDragOver={(e) => {
        e.preventDefault();
        if (!isDraggingFile) setIsDraggingFile(true);
      }}
      onDragLeave={(e) => {
        if (e.currentTarget.contains(e.relatedTarget as Node)) return;
        setIsDraggingFile(false);
      }}
      onDrop={(e) => {
        e.preventDefault();
        setIsDraggingFile(false);
        const file = Array.from(e.dataTransfer.files).find((f) =>
          f.name.toLowerCase().endsWith(".torrent")
        );
        if (file) {
          setPrefillSource(undefined);
          setDroppedTorrent(file);
          setAddModalOpen(true);
        }
      }}
    >
      {isDraggingFile && (
        <div className="drop-overlay">
          <div className="drop-overlay-card">
            <Upload size={34} color="var(--accent)" />
            <h3>松开即可解析 .torrent 种子并勾选文件</h3>
            <p>PikRush 将通过 Mainline DHT 自动寻源并高速下载</p>
          </div>
        </div>
      )}

      <Sidebar
        activeNav={activeNav}
        onSelectNav={setActiveNav}
        onOpenNewTask={() => {
          setDroppedTorrent(null);
          setPrefillSource(undefined);
          setAddModalOpen(true);
        }}
        stats={snapshot.stats}
        totalTasks={snapshot.tasks.length}
        speedHistory={speedHistory}
      />

      <main className="main-column">
        <HeaderBar
          activeNav={activeNav}
          searchQuery={searchQuery}
          onSearchChange={setSearchQuery}
          speedLimitBps={snapshot.stats.speed_limit_bps}
          onQuickSpeedLimit={handleQuickSpeedLimit}
          onPauseAll={() => api.pauseAll().catch((e) => showToast(String(e), true))}
          onResumeAll={() => api.resumeAll().catch((e) => showToast(String(e), true))}
          onClearCompleted={() =>
            api
              .clearCompleted()
              .then(() => showToast("已清空已完成记录"))
              .catch((e) => showToast(String(e), true))
          }
          theme={theme}
          onToggleTheme={() => setTheme((t) => (t === "light" ? "dark" : "light"))}
          visibleCount={filteredTasks.length}
        />

        <div className="workspace-body">
          {activeNav === "settings" ? (
            <SettingsView
              settings={settings}
              onSaved={(next) => {
                setSettings(next);
                showToast("设置已保存并生效");
              }}
              onError={(m) => showToast(m, true)}
            />
          ) : (
            <>
              <TaskList
                tasks={filteredTasks}
                selectedTaskId={selectedTaskId}
                onSelectTask={(id) =>
                  setSelectedTaskId((prev) => (prev === id ? null : id))
                }
                onPause={(id) => api.pauseTask(id).catch((e) => showToast(String(e), true))}
                onResume={(id) => api.resumeTask(id).catch((e) => showToast(String(e), true))}
                onRetry={(id) => api.retryTask(id).catch((e) => showToast(String(e), true))}
                onDelete={(task) => {
                  setDeleteDialogTask(task);
                  setDeleteLocalFiles(false);
                }}
                onCopySource={(src) => {
                  navigator.clipboard
                    ?.writeText(src)
                    .then(() => showToast("已复制链接到剪贴板"))
                    .catch(() => showToast("复制失败", true));
                }}
                onRevealFile={(path) =>
                  api.revealInFolder(path).catch((e) => showToast(String(e), true))
                }
                onOpenNewTask={() => {
                  setDroppedTorrent(null);
                  setPrefillSource(undefined);
                  setAddModalOpen(true);
                }}
              />

              <TaskDetailDrawer
                task={selectedTask}
                onClose={() => setSelectedTaskId(null)}
                onUpdateTorrentFiles={handleUpdateTorrentFiles}
              />
            </>
          )}
        </div>
      </main>

      <AddTaskModal
        open={addModalOpen}
        initialFile={droppedTorrent}
        initialSource={prefillSource}
        settings={settings}
        onClose={() => {
          setAddModalOpen(false);
          setDroppedTorrent(null);
          setPrefillSource(undefined);
        }}
        onSubmitted={(msg) => showToast(msg)}
        onError={(err) => showToast(err, true)}
      />

      <ClipboardDetectModal
        payload={clipboardPayload}
        settings={settings}
        onClose={() => setClipboardPayload(null)}
        onDownloadNow={handleClipboardDownloadNow}
        onOpenAdvanced={(source) => {
          setDroppedTorrent(null);
          setPrefillSource(source);
          setAddModalOpen(true);
        }}
      />

      {deleteDialogTask && (
        <div className="modal-backdrop" onClick={() => setDeleteDialogTask(null)}>
          <div
            className="modal-card"
            style={{ maxWidth: 420 }}
            onClick={(e) => e.stopPropagation()}
          >
            <div className="modal-header">
              <h2>删除下载任务</h2>
            </div>
            <div className="modal-body">
              <p style={{ margin: 0, lineHeight: 1.55, color: "var(--text-secondary)" }}>
                确定要移除任务{" "}
                <strong style={{ color: "var(--text-primary)" }}>{deleteDialogTask.name}</strong>{" "}
                吗？
              </p>
              <label className="checkbox-row">
                <input
                  type="checkbox"
                  checked={deleteLocalFiles}
                  onChange={(e) => setDeleteLocalFiles(e.target.checked)}
                />
                <span>同时删除本地已下载的文件</span>
              </label>
            </div>
            <div className="modal-footer" style={{ justifyContent: "flex-end", gap: 8 }}>
              <button className="ghost-btn" onClick={() => setDeleteDialogTask(null)}>
                取消
              </button>
              <button
                className="primary-btn"
                style={{ background: "var(--danger)", color: "#ffffff", borderColor: "transparent", boxShadow: "none" }}
                onClick={handleConfirmDelete}
              >
                确认删除
              </button>
            </div>
          </div>
        </div>
      )}

      {toast && (
        <div className={`toast ${toast.isError ? "error" : ""}`} role="status">
          {toast.text}
        </div>
      )}
    </div>
  );
};
