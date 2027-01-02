import type {
  AddTaskRequest,
  AddTorrentBytesRequest,
  AllDownloadsCompletedEvent,
  ClipboardDetectedPayload,
  DownloadTask,
  DuplicatePromptPayload,
  DuplicateTaskMatch,
  EngineSettings,
  EngineSnapshot,
  ExtractArchiveResult,
  FileChecksumResult,
  OpenTorrentFilePayload,
  PanSearchRequest,
  PanSearchResponse,
  PanTestConnectionRequest,
  PanTestConnectionResponse,
  PlaylistInspectResponse,
  TaskCompletedEvent,
  TorrentPreviewRequest,
  TorrentPreviewResponse,
  UpdateCheckResult,
  UpdateProgressEvent,
  WebDavListResponse,
  WebDavProfile,
} from "./types";

declare global {
  interface Window {
    __TAURI_INTERNALS__?: unknown;
  }
}

export function isTauriRuntime(): boolean {
  return typeof window !== "undefined" && Boolean(window.__TAURI_INTERNALS__);
}

async function tauriInvoke<T>(cmd: string, args?: Record<string, unknown>): Promise<T> {
  const { invoke } = await import("@tauri-apps/api/core");
  return invoke<T>(cmd, args);
}

async function httpJson<T>(url: string, init?: RequestInit): Promise<T> {
  const res = await fetch(url, {
    headers: { "Content-Type": "application/json", ...(init?.headers ?? {}) },
    ...init,
  });
  if (!res.ok) {
    const text = await res.text();
    try {
      const parsed = JSON.parse(text);
      throw new Error(parsed.error || text || `HTTP ${res.status}`);
    } catch {
      throw new Error(text || `HTTP ${res.status}`);
    }
  }
  if (res.status === 204) {
    return undefined as T;
  }
  return res.json() as Promise<T>;
}

export const api = {
  async notifyFrontendReady(): Promise<void> {
    if (isTauriRuntime()) {
      await tauriInvoke("frontend_ready");
    }
  },

  async getSnapshot(): Promise<EngineSnapshot> {
    if (isTauriRuntime()) {
      return tauriInvoke<EngineSnapshot>("get_snapshot");
    }
    return httpJson<EngineSnapshot>("/api/snapshot");
  },

  async checkDuplicates(source: string): Promise<DuplicateTaskMatch[]> {
    if (isTauriRuntime()) {
      return tauriInvoke<DuplicateTaskMatch[]>("check_duplicates", { source });
    }
    return httpJson<DuplicateTaskMatch[]>("/api/tasks/check-duplicates", {
      method: "POST",
      body: JSON.stringify({ source }),
    });
  },

  async addTasks(request: AddTaskRequest): Promise<DownloadTask[]> {
    if (isTauriRuntime()) {
      return tauriInvoke<DownloadTask[]>("add_tasks", { request });
    }
    return httpJson<DownloadTask[]>("/api/tasks", {
      method: "POST",
      body: JSON.stringify(request),
    });
  },

  async previewTorrentBytes(request: TorrentPreviewRequest): Promise<TorrentPreviewResponse> {
    if (isTauriRuntime()) {
      return tauriInvoke<TorrentPreviewResponse>("preview_torrent_bytes", { request });
    }
    return httpJson<TorrentPreviewResponse>("/api/tasks/torrent/preview", {
      method: "POST",
      body: JSON.stringify(request),
    });
  },

  async addTorrentBytes(request: AddTorrentBytesRequest): Promise<DownloadTask> {
    if (isTauriRuntime()) {
      return tauriInvoke<DownloadTask>("add_torrent_bytes", { request });
    }
    return httpJson<DownloadTask>("/api/tasks/torrent", {
      method: "POST",
      body: JSON.stringify(request),
    });
  },

  async updateTorrentFiles(taskId: string, onlyFiles: number[]): Promise<DownloadTask> {
    if (isTauriRuntime()) {
      return tauriInvoke<DownloadTask>("update_torrent_files", {
        request: { task_id: taskId, only_files: onlyFiles },
      });
    }
    return httpJson<DownloadTask>(`/api/tasks/${encodeURIComponent(taskId)}/files`, {
      method: "PUT",
      body: JSON.stringify({ only_files: onlyFiles }),
    });
  },

  async pauseTask(id: string): Promise<void> {
    if (isTauriRuntime()) {
      return tauriInvoke("pause_task", { id });
    }
    await httpJson(`/api/tasks/${encodeURIComponent(id)}/pause`, { method: "POST" });
  },

  async resumeTask(id: string): Promise<void> {
    if (isTauriRuntime()) {
      return tauriInvoke("resume_task", { id });
    }
    await httpJson(`/api/tasks/${encodeURIComponent(id)}/resume`, { method: "POST" });
  },

  async retryTask(id: string): Promise<void> {
    if (isTauriRuntime()) {
      return tauriInvoke("retry_task", { id });
    }
    await httpJson(`/api/tasks/${encodeURIComponent(id)}/retry`, { method: "POST" });
  },

  async deleteTask(id: string, deleteFiles: boolean): Promise<void> {
    if (isTauriRuntime()) {
      return tauriInvoke("delete_task", { id, deleteFiles });
    }
    await httpJson(
      `/api/tasks/${encodeURIComponent(id)}?delete_files=${deleteFiles ? "true" : "false"}`,
      { method: "DELETE" }
    );
  },

  async pauseAll(): Promise<void> {
    if (isTauriRuntime()) {
      return tauriInvoke("pause_all");
    }
    await httpJson("/api/tasks/pause-all", { method: "POST" });
  },

  async resumeAll(): Promise<void> {
    if (isTauriRuntime()) {
      return tauriInvoke("resume_all");
    }
    await httpJson("/api/tasks/resume-all", { method: "POST" });
  },

  async clearCompleted(): Promise<void> {
    if (isTauriRuntime()) {
      return tauriInvoke("clear_completed");
    }
    await httpJson("/api/tasks/clear-completed", { method: "POST" });
  },

  async getSettings(): Promise<EngineSettings> {
    if (isTauriRuntime()) {
      return tauriInvoke<EngineSettings>("get_settings");
    }
    return httpJson<EngineSettings>("/api/settings");
  },

  async updateSettings(settings: EngineSettings): Promise<EngineSettings> {
    if (isTauriRuntime()) {
      return tauriInvoke<EngineSettings>("update_settings", { settings });
    }
    return httpJson<EngineSettings>("/api/settings", {
      method: "PUT",
      body: JSON.stringify(settings),
    });
  },

  async searchResources(request: PanSearchRequest): Promise<PanSearchResponse> {
    if (isTauriRuntime()) {
      return tauriInvoke<PanSearchResponse>("search_resources", { request });
    }
    return httpJson<PanSearchResponse>("/api/search", {
      method: "POST",
      body: JSON.stringify(request),
    });
  },

  async testSearchGateway(
    request: PanTestConnectionRequest
  ): Promise<PanTestConnectionResponse> {
    if (isTauriRuntime()) {
      return tauriInvoke<PanTestConnectionResponse>("test_search_gateway", { request });
    }
    return httpJson<PanTestConnectionResponse>("/api/search/test", {
      method: "POST",
      body: JSON.stringify(request),
    });
  },

  async refreshTaskSource(
    taskId: string,
    newSource: string,
    headers?: Record<string, string>
  ): Promise<DownloadTask> {
    const request = { task_id: taskId, new_source: newSource, headers };
    if (isTauriRuntime()) {
      return tauriInvoke<DownloadTask>("refresh_task_source", { request });
    }
    return httpJson<DownloadTask>("/api/tasks/refresh-source", {
      method: "POST",
      body: JSON.stringify(request),
    });
  },

  async prioritizeTask(id: string): Promise<DownloadTask> {
    if (isTauriRuntime()) {
      return tauriInvoke<DownloadTask>("prioritize_task", { id });
    }
    return httpJson<DownloadTask>(`/api/tasks/${encodeURIComponent(id)}/prioritize`, {
      method: "POST",
    });
  },

  async verifyTaskChecksum(taskId: string, expected?: string): Promise<FileChecksumResult> {
    if (isTauriRuntime()) {
      return tauriInvoke<FileChecksumResult>("verify_task_checksum", {
        taskId,
        expected: expected?.trim() || null,
      });
    }
    return httpJson<FileChecksumResult>(`/api/tasks/${encodeURIComponent(taskId)}/checksum`, {
      method: "POST",
      body: JSON.stringify({ expected: expected?.trim() || null }),
    });
  },

  async extractTaskArchive(taskId: string): Promise<ExtractArchiveResult> {
    if (isTauriRuntime()) {
      return tauriInvoke<ExtractArchiveResult>("extract_task_archive", { taskId });
    }
    return httpJson<ExtractArchiveResult>(`/api/tasks/${encodeURIComponent(taskId)}/extract`, {
      method: "POST",
    });
  },

  async listWebDav(profileId: string, path: string): Promise<WebDavListResponse> {
    const request = { profile_id: profileId, path };
    if (isTauriRuntime()) {
      return tauriInvoke<WebDavListResponse>("list_webdav", { request });
    }
    return httpJson<WebDavListResponse>("/api/webdav/list", {
      method: "POST",
      body: JSON.stringify(request),
    });
  },

  async testWebDavProfile(profile: WebDavProfile): Promise<WebDavListResponse> {
    if (isTauriRuntime()) {
      return tauriInvoke<WebDavListResponse>("test_webdav_profile", { profile });
    }
    return httpJson<WebDavListResponse>("/api/webdav/test", {
      method: "POST",
      body: JSON.stringify(profile),
    });
  },

  async downloadWebDavFiles(
    profileId: string,
    paths: string[],
    saveDir?: string
  ): Promise<DownloadTask[]> {
    const request = { profile_id: profileId, paths, save_dir: saveDir };
    if (isTauriRuntime()) {
      return tauriInvoke<DownloadTask[]>("download_webdav_files", { request });
    }
    return httpJson<DownloadTask[]>("/api/webdav/download", {
      method: "POST",
      body: JSON.stringify(request),
    });
  },

  async inspectPlaylist(url: string): Promise<PlaylistInspectResponse> {
    if (isTauriRuntime()) {
      return tauriInvoke<PlaylistInspectResponse>("inspect_playlist", { url });
    }
    return httpJson<PlaylistInspectResponse>("/api/playlist/inspect", {
      method: "POST",
      body: JSON.stringify({ url }),
    });
  },

  async executePowerAction(action: "sleep" | "shutdown"): Promise<void> {
    if (isTauriRuntime()) {
      await tauriInvoke("execute_power_action", { action });
      return;
    }
    await httpJson("/api/system/power", {
      method: "POST",
      body: JSON.stringify({ action }),
    });
  },

  async pickDirectory(defaultPath?: string, title = "选择下载保存目录"): Promise<string | null> {
    if (!isTauriRuntime()) {
      return null;
    }
    const { open } = await import("@tauri-apps/plugin-dialog");
    const selected = await open({
      directory: true,
      multiple: false,
      defaultPath,
      title,
    });
    return typeof selected === "string" ? selected : null;
  },

  async pickCookieFile(title = "选择 YouTube cookies.txt 文件"): Promise<string | null> {
    if (!isTauriRuntime()) {
      return null;
    }
    const { open } = await import("@tauri-apps/plugin-dialog");
    const selected = await open({
      directory: false,
      multiple: false,
      title,
      filters: [{ name: "Netscape Cookies", extensions: ["txt"] }],
    });
    return typeof selected === "string" ? selected : null;
  },

  async openUrl(url: string): Promise<void> {
    if (isTauriRuntime()) {
      await tauriInvoke("open_url", { url });
      return;
    }
    window.open(url, "_blank", "noopener,noreferrer");
  },

  async openPath(path: string): Promise<void> {
    if (isTauriRuntime()) {
      await tauriInvoke("open_path", { path });
    }
  },

  async revealInFolder(path: string): Promise<void> {
    if (isTauriRuntime()) {
      await tauriInvoke("reveal_in_folder", { path });
    }
  },

  async checkForUpdates(): Promise<UpdateCheckResult> {
    if (isTauriRuntime()) {
      return tauriInvoke<UpdateCheckResult>("check_for_updates");
    }
    return httpJson<UpdateCheckResult>("/api/update/check");
  },

  async installOnlineUpdate(downloadUrl: string, assetName: string): Promise<void> {
    if (isTauriRuntime()) {
      await tauriInvoke("install_online_update", {
        downloadUrl,
        assetName,
      });
    }
  },

  subscribeUpdateProgress(onProgress: (evt: UpdateProgressEvent) => void): () => void {
    if (!isTauriRuntime()) return () => {};
    let unlisten: (() => void) | null = null;
    let cancelled = false;
    import("@tauri-apps/api/event").then(({ listen }) => {
      listen<UpdateProgressEvent>("update-progress", (event) => {
        if (!cancelled) onProgress(event.payload);
      }).then((fn) => {
        if (cancelled) fn();
        else unlisten = fn;
      });
    });
    return () => {
      cancelled = true;
      if (unlisten) unlisten();
    };
  },

  subscribeOpenTorrentFile(onOpen: (payload: OpenTorrentFilePayload) => void): () => void {
    if (!isTauriRuntime()) return () => {};
    let unlisten: (() => void) | null = null;
    let cancelled = false;
    import("@tauri-apps/api/event").then(({ listen }) => {
      listen<OpenTorrentFilePayload>("open-torrent-file", (event) => {
        if (!cancelled) onOpen(event.payload);
      }).then((fn) => {
        if (cancelled) fn();
        else unlisten = fn;
      });
    });
    return () => {
      cancelled = true;
      if (unlisten) unlisten();
    };
  },

  subscribeTaskCompleted(onDone: (evt: TaskCompletedEvent) => void): () => void {
    if (!isTauriRuntime()) return () => {};
    let unlisten: (() => void) | null = null;
    let cancelled = false;
    import("@tauri-apps/api/event").then(({ listen }) => {
      listen<TaskCompletedEvent>("task-completed", (event) => {
        if (!cancelled) onDone(event.payload);
      }).then((fn) => {
        if (cancelled) fn();
        else unlisten = fn;
      });
    });
    return () => {
      cancelled = true;
      if (unlisten) unlisten();
    };
  },

  subscribeAllDownloadsCompleted(onAllDone: (evt: AllDownloadsCompletedEvent) => void): () => void {
    if (!isTauriRuntime()) return () => {};
    let unlisten: (() => void) | null = null;
    let cancelled = false;
    import("@tauri-apps/api/event").then(({ listen }) => {
      listen<AllDownloadsCompletedEvent>("all-downloads-completed", (event) => {
        if (!cancelled) onAllDone(event.payload);
      }).then((fn) => {
        if (cancelled) fn();
        else unlisten = fn;
      });
    });
    return () => {
      cancelled = true;
      if (unlisten) unlisten();
    };
  },

  subscribeSnapshots(onSnapshot: (snap: EngineSnapshot) => void): () => void {
    if (isTauriRuntime()) {
      let unlisten: (() => void) | null = null;
      let cancelled = false;
      import("@tauri-apps/api/event").then(({ listen }) => {
        listen<EngineSnapshot>("download-snapshot", (event) => {
          if (!cancelled) {
            onSnapshot(event.payload);
          }
        }).then((fn) => {
          if (cancelled) {
            fn();
          } else {
            unlisten = fn;
          }
        });
      });
      return () => {
        cancelled = true;
        if (unlisten) unlisten();
      };
    }

    // WebSocket live stream with automatic reconnect in browser preview mode
    let ws: WebSocket | null = null;
    let closed = false;
    let timer: ReturnType<typeof setTimeout> | null = null;

    const connect = () => {
      if (closed) return;
      const proto = window.location.protocol === "https:" ? "wss:" : "ws:";
      ws = new WebSocket(`${proto}//${window.location.host}/api/ws`);
      ws.onmessage = (ev) => {
        try {
          onSnapshot(JSON.parse(ev.data) as EngineSnapshot);
        } catch {
          // ignore malformed messages
        }
      };
      ws.onclose = () => {
        if (!closed) {
          timer = setTimeout(connect, 1500);
        }
      };
    };

    connect();
    return () => {
      closed = true;
      if (timer) clearTimeout(timer);
      if (ws) ws.close();
    };
  },

  subscribeClipboardDetected(
    onDetected: (payload: ClipboardDetectedPayload) => void
  ): () => void {
    if (!isTauriRuntime()) {
      return () => {};
    }
    let unlisten: (() => void) | null = null;
    let cancelled = false;
    import("@tauri-apps/api/event").then(({ listen }) => {
      listen<ClipboardDetectedPayload>("clipboard-link-detected", (event) => {
        if (!cancelled) {
          onDetected(event.payload);
        }
      }).then((fn) => {
        if (cancelled) {
          fn();
        } else {
          unlisten = fn;
        }
      });
    });
    return () => {
      cancelled = true;
      if (unlisten) unlisten();
    };
  },

  subscribeDuplicateDetected(
    onDetected: (payload: DuplicatePromptPayload) => void
  ): () => void {
    if (!isTauriRuntime()) {
      return () => {};
    }
    let unlisten: (() => void) | null = null;
    let cancelled = false;
    import("@tauri-apps/api/event").then(({ listen }) => {
      listen<DuplicatePromptPayload>("duplicate-link-detected", (event) => {
        if (!cancelled) {
          onDetected(event.payload);
        }
      }).then((fn) => {
        if (cancelled) {
          fn();
        } else {
          unlisten = fn;
        }
      });
    });
    return () => {
      cancelled = true;
      if (unlisten) unlisten();
    };
  },

  async windowMinimize(): Promise<void> {
    if (!isTauriRuntime()) return;
    const { getCurrentWindow } = await import("@tauri-apps/api/window");
    await getCurrentWindow().minimize();
  },

  async windowToggleMaximize(): Promise<boolean> {
    if (!isTauriRuntime()) return false;
    const { getCurrentWindow } = await import("@tauri-apps/api/window");
    const win = getCurrentWindow();
    await win.toggleMaximize();
    return win.isMaximized();
  },

  async windowIsMaximized(): Promise<boolean> {
    if (!isTauriRuntime()) return false;
    const { getCurrentWindow } = await import("@tauri-apps/api/window");
    return getCurrentWindow().isMaximized();
  },

  async windowClose(): Promise<void> {
    if (!isTauriRuntime()) return;
    const { getCurrentWindow } = await import("@tauri-apps/api/window");
    await getCurrentWindow().close();
  },

  async windowStartDragging(): Promise<void> {
    if (!isTauriRuntime()) return;
    const { getCurrentWindow } = await import("@tauri-apps/api/window");
    await getCurrentWindow().startDragging();
  },
};

export function playCompletionChime(): void {
  try {
    const AudioCtx =
      window.AudioContext ||
      (window as unknown as { webkitAudioContext?: typeof AudioContext }).webkitAudioContext;
    if (!AudioCtx) return;
    const ctx = new AudioCtx();
    const now = ctx.currentTime;
    const notes = [587.33, 880.0]; // D5 -> A5 crisp two-tone chime
    notes.forEach((freq, idx) => {
      const osc = ctx.createOscillator();
      const gain = ctx.createGain();
      osc.type = "sine";
      osc.frequency.setValueAtTime(freq, now + idx * 0.11);
      gain.gain.setValueAtTime(0.0001, now + idx * 0.11);
      gain.gain.exponentialRampToValueAtTime(0.09, now + idx * 0.11 + 0.02);
      gain.gain.exponentialRampToValueAtTime(0.0001, now + idx * 0.11 + 0.35);
      osc.connect(gain);
      gain.connect(ctx.destination);
      osc.start(now + idx * 0.11);
      osc.stop(now + idx * 0.11 + 0.38);
    });
    setTimeout(() => {
      ctx.close().catch(() => {});
    }, 800);
  } catch {
    // ignore WebAudio restrictions
  }
}

export function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return "0 B";
  const units = ["B", "KB", "MB", "GB", "TB"];
  const idx = Math.min(Math.floor(Math.log(bytes) / Math.log(1024)), units.length - 1);
  const val = bytes / Math.pow(1024, idx);
  return `${val >= 100 ? val.toFixed(0) : val >= 10 ? val.toFixed(1) : val.toFixed(2)} ${units[idx]}`;
}

export function formatSpeed(bps: number): string {
  if (!bps || bps <= 0) return "0 B/s";
  return `${formatBytes(bps)}/s`;
}

export function formatEta(seconds: number | null): string {
  if (seconds === null || !Number.isFinite(seconds) || seconds < 0) return "--";
  if (seconds < 60) return `${Math.ceil(seconds)} 秒`;
  const mins = Math.floor(seconds / 60);
  const secs = Math.floor(seconds % 60);
  if (mins < 60) return `${mins} 分 ${secs} 秒`;
  const hrs = Math.floor(mins / 60);
  const remMins = mins % 60;
  return `${hrs} 时 ${remMins} 分`;
}

export function fileToBase64(file: File): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => {
      const result = String(reader.result || "");
      const idx = result.indexOf(",");
      resolve(idx >= 0 ? result.slice(idx + 1) : result);
    };
    reader.onerror = () => reject(reader.error || new Error("读取文件失败"));
    reader.readAsDataURL(file);
  });
}
