import React, { Suspense, lazy, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { Download, Power, Sparkles, Upload, X } from "lucide-react";
import { api, formatBytes, formatSpeed, isTauriRuntime, playCompletionChime } from "./api";
import { HeaderBar } from "./components/HeaderBar";
import { Sidebar } from "./components/Sidebar";
import { TaskList } from "./components/TaskList";

const AddTaskModal = lazy(() =>
  import("./components/AddTaskModal").then((m) => ({ default: m.AddTaskModal }))
);
const ClipboardDetectModal = lazy(() =>
  import("./components/ClipboardDetectModal").then((m) => ({ default: m.ClipboardDetectModal }))
);
const DuplicateTaskModal = lazy(() =>
  import("./components/DuplicateTaskModal").then((m) => ({ default: m.DuplicateTaskModal }))
);
const SettingsView = lazy(() =>
  import("./components/SettingsView").then((m) => ({ default: m.SettingsView }))
);
const TaskDetailDrawer = lazy(() =>
  import("./components/TaskDetailDrawer").then((m) => ({ default: m.TaskDetailDrawer }))
);
const TorrentSearchView = lazy(() =>
  import("./components/TorrentSearchView").then((m) => ({ default: m.TorrentSearchView }))
);
const WebDavView = lazy(() =>
  import("./components/WebDavView").then((m) => ({ default: m.WebDavView }))
);
import type {
  AddTaskRequest,
  ClipboardDetectedPayload,
  DownloadTask,
  DuplicatePolicy,
  DuplicatePromptPayload,
  EngineSettings,
  EngineSnapshot,
  GlobalStats,
  NavFilter,
  OpenTorrentFilePayload,
  UpdateCheckResult,
  UpdateProgressEvent,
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
  disk_free_bytes: 0,
  cache_disk_free_bytes: 0,
};

function extractPasteLinks(text: string): string[] {
  const out: string[] = [];
  const seen = new Set<string>();
  for (const raw of text.split(/\r?\n/)) {
    const line = raw.trim().replace(/^[<"']+|[>"']+$/g, "");
    if (!line) continue;
    const low = line.toLowerCase();
    let link: string | null = null;
    if (
      low.startsWith("http://") ||
      low.startsWith("https://") ||
      low.startsWith("magnet:?xt=urn:") ||
      low.startsWith("thunder://")
    ) {
      link = line;
    } else if (/^[0-9a-f]{40}$/i.test(line)) {
      link = `magnet:?xt=urn:btih:${low}`;
    }
    if (link && !seen.has(link)) {
      seen.add(link);
      out.push(link);
    }
  }
  return out;
}

export const App: React.FC = () => {
  const [snapshot, setSnapshot] = useState<EngineSnapshot>({
    tasks: [],
    stats: EMPTY_STATS,
  });
  const [settings, setSettings] = useState<EngineSettings | null>(null);
  const settingsRef = useRef<EngineSettings | null>(null);
  settingsRef.current = settings;

  const [activeNav, setActiveNav] = useState<NavFilter>("all");
  const [searchQuery, setSearchQuery] = useState("");
  const [selectedTaskId, setSelectedTaskId] = useState<string | null>(null);
  const [addModalOpen, setAddModalOpen] = useState(false);
  const [droppedTorrent, setDroppedTorrent] = useState<File | null>(null);
  const [osTorrentPayload, setOsTorrentPayload] = useState<OpenTorrentFilePayload | null>(null);
  const [prefillSource, setPrefillSource] = useState<string | undefined>(undefined);
  const [clipboardPayload, setClipboardPayload] = useState<ClipboardDetectedPayload | null>(null);
  const [duplicatePrompt, setDuplicatePrompt] = useState<DuplicatePromptPayload | null>(null);
  const [isDraggingFile, setIsDraggingFile] = useState(false);
  const [speedHistory, setSpeedHistory] = useState<number[]>(() => Array(28).fill(0));
  const taskSpeedHistRef = useRef<Map<string, number[]>>(new Map());
  const [theme, setTheme] = useState<"light" | "dark">(() => {
    return (localStorage.getItem("pikrush-theme-v3") as "light" | "dark") || "dark";
  });
  const [toast, setToast] = useState<{ text: string; isError?: boolean } | null>(null);
  const [deleteDialogTask, setDeleteDialogTask] = useState<DownloadTask | null>(null);
  const [deleteLocalFiles, setDeleteLocalFiles] = useState(false);

  // Post-download power action 60s safety countdown modal
  const [powerCountdown, setPowerCountdown] = useState<{
    action: "sleep" | "shutdown";
    secondsLeft: number;
  } | null>(null);

  // Online hot-update state
  const [updateInfo, setUpdateInfo] = useState<UpdateCheckResult | null>(null);
  const [updateDismissed, setUpdateDismissed] = useState(false);
  const [checkingUpdate, setCheckingUpdate] = useState(false);
  const [updateProgress, setUpdateProgress] = useState<UpdateProgressEvent | null>(null);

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

  // Countdown tick for post-download shutdown / sleep safety dialog
  useEffect(() => {
    if (!powerCountdown) return;
    if (powerCountdown.secondsLeft <= 0) {
      const act = powerCountdown.action;
      setPowerCountdown(null);
      api
        .executePowerAction(act)
        .catch((e) => showToast(`执行自动${act === "shutdown" ? "关机" : "睡眠"}失败: ${e}`, true));
      return;
    }
    const timer = setTimeout(() => {
      setPowerCountdown((prev) =>
        prev ? { ...prev, secondsLeft: prev.secondsLeft - 1 } : null
      );
    }, 1000);
    return () => clearTimeout(timer);
  }, [powerCountdown, showToast]);

  const handleCheckUpdates = useCallback(
    async (silent = false) => {
      setCheckingUpdate(true);
      try {
        const res = await api.checkForUpdates();
        setUpdateInfo(res);
        if (res.has_update) {
          setUpdateDismissed(false);
          if (!silent) {
            showToast(`发现新版本 v${res.latest_version}，可一键在线升级`);
          }
        } else if (!silent) {
          showToast(`当前已是最新版本 v${res.current_version}`);
        }
      } catch (err) {
        if (!silent) {
          showToast(err instanceof Error ? err.message : String(err), true);
        }
      } finally {
        setCheckingUpdate(false);
      }
    },
    [showToast]
  );

  const handleInstallUpdate = useCallback(async () => {
    if (!updateInfo?.download_url || !updateInfo.asset_name) {
      showToast("未找到当前系统对应的安装包，请打开 GitHub Releases 下载", true);
      return;
    }
    try {
      setUpdateProgress({
        stage: "downloading",
        downloaded_bytes: 0,
        total_bytes: updateInfo.asset_size,
        progress: 0,
        speed_bps: 0,
        message: "正在连接高速下载更新包...",
      });
      await api.installOnlineUpdate(updateInfo.download_url, updateInfo.asset_name);
    } catch (err) {
      setUpdateProgress(null);
      showToast(`在线升级失败: ${err instanceof Error ? err.message : String(err)}`, true);
    }
  }, [updateInfo, showToast]);

  // Initial load + live subscription + OS/clipboard/completion event listeners
  useEffect(() => {
    let mounted = true;
    let updateTimer: ReturnType<typeof setTimeout> | null = null;

    api
      .getSnapshot()
      .then((snap) => {
        if (mounted) setSnapshot(snap);
      })
      .catch((err) => showToast(`连接 Rust 引擎失败: ${err.message}`, true));

    api
      .getSettings()
      .then((s) => {
        if (!mounted) return;
        setSettings(s);
        if (s.auto_check_updates !== false && isTauriRuntime()) {
          updateTimer = setTimeout(() => {
            if (mounted) void handleCheckUpdates(true);
          }, 6000);
        }
      })
      .catch(() => {});

    const unsub = api.subscribeSnapshots((snap) => {
      if (!mounted) return;
      // Only track rolling speed waveforms for actively transferring tasks (prevents unbounded RAM on large history)
      const histMap = taskSpeedHistRef.current;
      const activeIds = new Set<string>();
      for (const t of snap.tasks) {
        if (t.status === "downloading" || t.status === "fetching_meta" || t.download_speed > 0) {
          activeIds.add(t.id);
          const arr = histMap.get(t.id) ?? Array(24).fill(0);
          const next =
            arr.length >= 60 ? [...arr.slice(1), t.download_speed] : [...arr, t.download_speed];
          histMap.set(t.id, next);
        }
      }
      for (const id of histMap.keys()) {
        if (!activeIds.has(id)) histMap.delete(id);
      }

      setSnapshot(snap);
      setSpeedHistory((prev) => {
        const spd = snap.stats.download_speed;
        if (spd === 0 && prev.every((v) => v === 0)) return prev;
        return [...prev.slice(1), spd];
      });
    });

    const unsubClipboard = api.subscribeClipboardDetected((payload) => {
      if (!mounted || !payload.links.length) return;
      const joined = payload.links.join("\n");
      void (async () => {
        try {
          const dups = await api.checkDuplicates(joined);
          if (!mounted) return;
          if (dups.length > 0) {
            setDuplicatePrompt({
              request: {
                source: joined,
                file_name: payload.file_name,
                headers: payload.headers,
                start_immediately: true,
              },
              duplicates: dups,
            });
            return;
          }
        } catch {
          // fall back to clipboard modal
        }
        if (mounted) setClipboardPayload(payload);
      })();
    });

    const unsubDuplicate = api.subscribeDuplicateDetected((payload) => {
      if (!mounted) return;
      setClipboardPayload(null);
      setAddModalOpen(false);
      setDuplicatePrompt(payload);
    });

    const unsubUpdate = api.subscribeUpdateProgress((evt) => {
      if (!mounted) return;
      setUpdateProgress(evt);
      if (evt.stage === "error") {
        showToast(evt.message, true);
      }
    });

    const unsubOpenTorrent = api.subscribeOpenTorrentFile((payload) => {
      if (!mounted) return;
      setDroppedTorrent(null);
      setPrefillSource(undefined);
      setOsTorrentPayload(payload);
      setAddModalOpen(true);
    });

    const unsubCompleted = api.subscribeTaskCompleted((evt) => {
      if (!mounted) return;
      const cur = settingsRef.current;
      if (cur?.sound_on_complete !== false) {
        playCompletionChime();
      }
      if (cur?.notify_on_complete !== false) {
        showToast(`下载完成：${evt.name}（${formatBytes(evt.total_bytes)}）`);
        if (typeof Notification !== "undefined") {
          if (Notification.permission === "granted") {
            new Notification("PikRush 下载完成", {
              body: `${evt.name} (${formatBytes(evt.total_bytes)})`,
            });
          } else if (Notification.permission === "default") {
            Notification.requestPermission().catch(() => {});
          }
        }
      }
    });

    const unsubAllCompleted = api.subscribeAllDownloadsCompleted((evt) => {
      if (!mounted) return;
      if (evt.action === "shutdown" || evt.action === "sleep") {
        setPowerCountdown({ action: evt.action, secondsLeft: 60 });
      }
    });

    return () => {
      mounted = false;
      if (updateTimer) clearTimeout(updateTimer);
      unsub();
      unsubClipboard();
      unsubDuplicate();
      unsubUpdate();
      unsubOpenTorrent();
      unsubCompleted();
      unsubAllCompleted();
    };
  }, [showToast, handleCheckUpdates]);

  // Global keyboard shortcuts (Ctrl/Cmd + N -> New download, Esc -> Close modals) + instant global Ctrl+V paste
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "n") {
        e.preventDefault();
        setDroppedTorrent(null);
        setOsTorrentPayload(null);
        setPrefillSource(undefined);
        setAddModalOpen(true);
      } else if (e.key === "Escape") {
        setAddModalOpen(false);
        setDeleteDialogTask(null);
        setClipboardPayload(null);
        setDuplicatePrompt(null);
      }
    };

    const onGlobalPaste = (e: ClipboardEvent) => {
      const target = e.target as HTMLElement | null;
      if (
        target &&
        (target.tagName === "INPUT" ||
          target.tagName === "TEXTAREA" ||
          target.isContentEditable)
      ) {
        return;
      }
      if (addModalOpen || clipboardPayload || duplicatePrompt) {
        return;
      }
      const raw = e.clipboardData?.getData("text")?.trim();
      if (!raw) return;
      const links = extractPasteLinks(raw);
      if (links.length === 0) return;

      e.preventDefault();
      const joined = links.join("\n");
      void (async () => {
        try {
          const dups = await api.checkDuplicates(joined);
          if (dups.length > 0) {
            setDuplicatePrompt({
              request: {
                source: joined,
                save_dir: settings?.download_dir || undefined,
                start_immediately: true,
              },
              duplicates: dups,
            });
          } else {
            setClipboardPayload({ links, raw });
          }
        } catch {
          setClipboardPayload({ links, raw });
        }
      })();
    };

    window.addEventListener("keydown", onKeyDown);
    window.addEventListener("paste", onGlobalPaste);
    return () => {
      window.removeEventListener("keydown", onKeyDown);
      window.removeEventListener("paste", onGlobalPaste);
    };
  }, [addModalOpen, clipboardPayload, duplicatePrompt, settings]);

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

  const selectedTaskSpeedHistory = selectedTask
    ? taskSpeedHistRef.current.get(selectedTask.id) ?? [0, selectedTask.download_speed]
    : [];

  // Stable callbacks keep memoized TaskCardRow from re-rendering unnecessarily on 333ms ticks
  const handleSelectTask = useCallback((id: string) => {
    setSelectedTaskId((prev) => (prev === id ? null : id));
  }, []);
  const handlePauseTask = useCallback(
    (id: string) => {
      api.pauseTask(id).catch((e) => showToast(String(e), true));
    },
    [showToast]
  );
  const handleResumeTask = useCallback(
    (id: string) => {
      api.resumeTask(id).catch((e) => showToast(String(e), true));
    },
    [showToast]
  );
  const handleRetryTask = useCallback(
    (id: string) => {
      api.retryTask(id).catch((e) => showToast(String(e), true));
    },
    [showToast]
  );
  const handlePrioritizeTask = useCallback(
    (id: string) => {
      api
        .prioritizeTask(id)
        .then(() => showToast("已置顶优先队列并加速启动"))
        .catch((e) => showToast(String(e), true));
    },
    [showToast]
  );
  const handleAskDelete = useCallback((task: DownloadTask) => {
    setDeleteDialogTask(task);
    setDeleteLocalFiles(false);
  }, []);
  const handleBatchPause = useCallback(
    (ids: string[]) => {
      Promise.allSettled(ids.map((id) => api.pauseTask(id))).then(() =>
        showToast(`已暂停 ${ids.length} 个选中任务`)
      );
    },
    [showToast]
  );
  const handleBatchResume = useCallback(
    (ids: string[]) => {
      Promise.allSettled(ids.map((id) => api.resumeTask(id))).then(() =>
        showToast(`已开始 ${ids.length} 个选中任务`)
      );
    },
    [showToast]
  );
  const handleBatchDelete = useCallback(
    (ids: string[]) => {
      Promise.allSettled(ids.map((id) => api.deleteTask(id, false))).then(() => {
        setSelectedTaskId((cur) => (cur && ids.includes(cur) ? null : cur));
        showToast(`已移除 ${ids.length} 条任务记录（已保留本地文件）`);
      });
    },
    [showToast]
  );
  const handleCopySource = useCallback(
    (src: string) => {
      navigator.clipboard
        ?.writeText(src)
        .then(() => showToast("已复制链接到剪贴板"))
        .catch(() => showToast("复制失败", true));
    },
    [showToast]
  );
  const handleRevealFile = useCallback(
    (path: string) => {
      api.revealInFolder(path).catch((e) => showToast(String(e), true));
    },
    [showToast]
  );
  const handleOpenNewTask = useCallback(() => {
    setDroppedTorrent(null);
    setOsTorrentPayload(null);
    setPrefillSource(undefined);
    setAddModalOpen(true);
  }, []);

  const handleQuickSpeedLimit = async (bps: number) => {
    if (!settings) return;
    try {
      const updated = await api.updateSettings({
        ...settings,
        max_download_speed_bps: bps,
      });
      setSettings(updated);
      showToast(
        bps === 0
          ? "已恢复全速不限速模式"
          : `已切换至限速模式（${formatSpeed(bps)}）`
      );
    } catch (err) {
      showToast(err instanceof Error ? err.message : String(err), true);
    }
  };

  const handleChangePostAction = async (action: "none" | "sleep" | "shutdown") => {
    if (!settings) return;
    try {
      const updated = await api.updateSettings({
        ...settings,
        post_complete_action: action,
      });
      setSettings(updated);
      const label =
        action === "shutdown"
          ? "全部任务完成后自动关机（含 60 秒取消倒计时）"
          : action === "sleep"
          ? "全部任务完成后自动睡眠（含 60 秒取消倒计时）"
          : "已关闭完成后自动电源操作";
      showToast(label);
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

  const handleRefreshSource = async (
    taskId: string,
    newSource: string,
    headers?: Record<string, string>
  ) => {
    try {
      await api.refreshTaskSource(taskId, newSource, headers);
      showToast("新下载地址验证通过，已衔接原有进度继续高速下载！");
    } catch (err) {
      showToast(err instanceof Error ? err.message : String(err), true);
      throw err;
    }
  };

  const handleClipboardDownloadNow = async (
    source: string,
    saveDir?: string,
    fileName?: string,
    headers?: Record<string, string>
  ) => {
    try {
      const request: AddTaskRequest = {
        source,
        save_dir: saveDir,
        file_name: fileName,
        headers,
        start_immediately: true,
      };
      const dups = await api.checkDuplicates(source);
      if (dups.length > 0) {
        setDuplicatePrompt({ request, duplicates: dups });
        return;
      }
      const created = await api.addTasks(request);
      showToast(`已开始 ${created.length} 个高速下载任务`);
    } catch (err) {
      showToast(err instanceof Error ? err.message : String(err), true);
      throw err;
    }
  };

  const handleResolveDuplicate = async (policy: DuplicatePolicy) => {
    if (!duplicatePrompt) return;
    try {
      const created = await api.addTasks({
        ...duplicatePrompt.request,
        duplicate_policy: policy,
      });
      if (policy === "skip") {
        showToast(
          created.length > 0
            ? `已跳过重复链接，并添加其余 ${created.length} 个新任务`
            : "已跳过重复的下载链接"
        );
      } else if (policy === "overwrite") {
        showToast(`已覆盖旧记录并重新开始 ${created.length} 个高速下载任务`);
      } else if (policy === "resume_existing") {
        showToast("已从断点继续下载原有任务");
      } else {
        showToast(`已另存为新副本并开始 ${created.length} 个下载任务`);
      }
    } catch (err) {
      showToast(err instanceof Error ? err.message : String(err), true);
      throw err;
    }
  };

  const showUpdateBanner = Boolean(updateInfo?.has_update && !updateDismissed);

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
          setOsTorrentPayload(null);
          setDroppedTorrent(file);
          setAddModalOpen(true);
          return;
        }
        const droppedText =
          e.dataTransfer.getData("text/uri-list") ||
          e.dataTransfer.getData("text/plain") ||
          "";
        const links = extractPasteLinks(droppedText);
        if (links.length > 0) {
          setDroppedTorrent(null);
          setOsTorrentPayload(null);
          setPrefillSource(links.join("\n"));
          setAddModalOpen(true);
        }
      }}
    >
      {isDraggingFile && (
        <div className="drop-overlay">
          <div className="drop-overlay-card">
            <Upload size={34} color="var(--accent)" />
            <h3>松开即可导入 .torrent 种子或下载链接</h3>
            <p>支持拖入本地种子文件选文件下载，或直接拖入网页直链 / 磁力链接</p>
          </div>
        </div>
      )}

      <Sidebar
        activeNav={activeNav}
        onSelectNav={setActiveNav}
        onOpenNewTask={handleOpenNewTask}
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
          quietModeSpeedBps={settings?.quiet_mode_speed_bps || 2 * 1024 * 1024}
          onQuickSpeedLimit={handleQuickSpeedLimit}
          postCompleteAction={settings?.post_complete_action || "none"}
          onChangePostAction={(act) => void handleChangePostAction(act)}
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

        {showUpdateBanner && updateInfo && (
          <div className="update-banner">
            <div className="update-banner-left">
              <Sparkles size={15} color="var(--accent-bright)" />
              <span className="update-banner-pill">v{updateInfo.latest_version}</span>
              <span>
                {updateProgress ? (
                  <>
                    {updateProgress.message}
                    {updateProgress.speed_bps > 0
                      ? ` · ${formatSpeed(updateProgress.speed_bps)}`
                      : ""}
                  </>
                ) : (
                  <>
                    发现 PikRush 新版本{" "}
                    {updateInfo.asset_size > 0
                      ? `（${formatBytes(updateInfo.asset_size)}）`
                      : ""}
                    ，支持一键高速在线升级
                  </>
                )}
              </span>
            </div>
            <div className="update-banner-actions">
              {updateInfo.download_url && isTauriRuntime() && (
                <button
                  type="button"
                  className="primary-btn"
                  style={{ height: 28, padding: "0 12px", fontSize: 12 }}
                  disabled={Boolean(updateProgress && updateProgress.stage === "downloading")}
                  onClick={() => void handleInstallUpdate()}
                >
                  <Download size={13} />
                  <span>
                    {updateProgress?.stage === "downloading"
                      ? `${updateProgress.progress.toFixed(0)}%`
                      : "立即在线升级"}
                  </span>
                </button>
              )}
              <button
                type="button"
                className="icon-btn"
                style={{ width: 26, height: 26 }}
                title="稍后提醒"
                onClick={() => setUpdateDismissed(true)}
              >
                <X size={13} />
              </button>
            </div>
          </div>
        )}

        <div className="workspace-body">
          {activeNav === "settings" ? (
            <Suspense fallback={<div className="settings-scroll"><p style={{ color: "var(--text-muted)" }}>加载设置中...</p></div>}>
              <SettingsView
                settings={settings}
                onSaved={(next) => {
                  setSettings(next);
                  showToast("设置已保存并生效");
                }}
                onError={(m) => showToast(m, true)}
                updateInfo={updateInfo}
                updateProgress={updateProgress}
                checkingUpdate={checkingUpdate}
                onCheckUpdates={() => void handleCheckUpdates(false)}
                onInstallUpdate={() => void handleInstallUpdate()}
              />
            </Suspense>
          ) : activeNav === "search" ? (
            <Suspense fallback={<div className="settings-scroll"><p style={{ color: "var(--text-muted)" }}>加载搜索模块中...</p></div>}>
              <TorrentSearchView
                settings={settings}
                onSettingsUpdated={(next) => setSettings(next)}
                onToast={showToast}
                onDownloadItem={async (source, name) => {
                  try {
                    const created = await api.addTasks({
                      source,
                      file_name: name,
                      start_immediately: true,
                    });
                    showToast(
                      created.length > 1
                        ? `已加入 ${created.length} 个活种下载任务`
                        : `已加入高速下载队列：${created[0]?.name || name || "磁力任务"}`
                    );
                  } catch (err) {
                    showToast(
                      `添加下载失败: ${err instanceof Error ? err.message : String(err)}`,
                      true
                    );
                    throw err;
                  }
                }}
              />
            </Suspense>
          ) : activeNav === "webdav" ? (
            <Suspense fallback={<div className="settings-scroll"><p style={{ color: "var(--text-muted)" }}>加载网盘模块中...</p></div>}>
              <WebDavView
                settings={settings}
                onSettingsUpdated={(next) => setSettings(next)}
                onToast={showToast}
              />
            </Suspense>
          ) : (
            <>
              <TaskList
                tasks={filteredTasks}
                selectedTaskId={selectedTaskId}
                onSelectTask={handleSelectTask}
                onPause={handlePauseTask}
                onResume={handleResumeTask}
                onRetry={handleRetryTask}
                onPrioritize={handlePrioritizeTask}
                onDelete={handleAskDelete}
                onBatchPause={handleBatchPause}
                onBatchResume={handleBatchResume}
                onBatchDelete={handleBatchDelete}
                onCopySource={handleCopySource}
                onRevealFile={handleRevealFile}
                onOpenNewTask={handleOpenNewTask}
              />

              {selectedTask && (
                <Suspense fallback={null}>
                  <TaskDetailDrawer
                    task={selectedTask}
                    speedHistory={selectedTaskSpeedHistory}
                    onClose={() => setSelectedTaskId(null)}
                    onUpdateTorrentFiles={handleUpdateTorrentFiles}
                    onRefreshSource={handleRefreshSource}
                    onToast={showToast}
                  />
                </Suspense>
              )}
            </>
          )}
        </div>
      </main>

      {addModalOpen && (
        <Suspense fallback={null}>
          <AddTaskModal
            open={addModalOpen}
            initialFile={droppedTorrent}
            initialTorrentPayload={osTorrentPayload}
            initialSource={prefillSource}
            settings={settings}
            onClose={() => {
              setAddModalOpen(false);
              setDroppedTorrent(null);
              setOsTorrentPayload(null);
              setPrefillSource(undefined);
            }}
            onSubmitted={(msg) => showToast(msg)}
            onDuplicatesDetected={(request, duplicates) =>
              setDuplicatePrompt({ request, duplicates })
            }
            onError={(err) => showToast(err, true)}
          />
        </Suspense>
      )}

      {clipboardPayload && (
        <Suspense fallback={null}>
          <ClipboardDetectModal
            payload={clipboardPayload}
            settings={settings}
            onClose={() => setClipboardPayload(null)}
            onDownloadNow={handleClipboardDownloadNow}
            onOpenAdvanced={(source) => {
              setDroppedTorrent(null);
              setOsTorrentPayload(null);
              setPrefillSource(source);
              setAddModalOpen(true);
            }}
          />
        </Suspense>
      )}

      {duplicatePrompt && (
        <Suspense fallback={null}>
          <DuplicateTaskModal
            payload={duplicatePrompt}
            onClose={() => setDuplicatePrompt(null)}
            onResolve={handleResolveDuplicate}
          />
        </Suspense>
      )}

      {powerCountdown && (
        <div className="modal-backdrop">
          <div className="modal-card" style={{ maxWidth: 420 }}>
            <div className="modal-header">
              <h2 style={{ display: "flex", alignItems: "center", gap: 8 }}>
                <Power size={18} color="var(--accent-bright)" />
                <span>
                  全部下载已完成 · 即将自动{powerCountdown.action === "shutdown" ? "关机" : "睡眠"}
                </span>
              </h2>
            </div>
            <div className="modal-body" style={{ textAlign: "center", padding: "18px 20px" }}>
              <div className="power-countdown-num mono">{powerCountdown.secondsLeft}s</div>
              <p style={{ margin: "10px 0 0", color: "var(--text-secondary)", fontSize: 13 }}>
                所有队列任务已全部下载完成。倒计时结束后系统将自动
                {powerCountdown.action === "shutdown" ? "关机" : "进入睡眠"}，如需继续使用请点击下方取消。
              </p>
            </div>
            <div className="modal-footer" style={{ justifyContent: "flex-end", gap: 8 }}>
              <button
                className="primary-btn"
                onClick={() => {
                  setPowerCountdown(null);
                  showToast("已取消本次自动电源操作");
                }}
              >
                取消操作
              </button>
            </div>
          </div>
        </div>
      )}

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
                style={{
                  background: "var(--danger)",
                  color: "#ffffff",
                  borderColor: "transparent",
                  boxShadow: "none",
                }}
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
