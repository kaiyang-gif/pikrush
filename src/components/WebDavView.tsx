import React, { useEffect, useMemo, useState } from "react";
import {
  ArrowLeft,
  Check,
  CheckSquare,
  Cloud,
  Download,
  File,
  Film,
  Folder,
  Archive,
  Music,
  Plus,
  RefreshCw,
  Search,
  Server,
  Square,
  Trash2,
  Wifi,
} from "lucide-react";
import { api, formatBytes } from "../api";
import type { EngineSettings, WebDavEntry, WebDavListResponse, WebDavProfile } from "../types";

interface WebDavViewProps {
  settings: EngineSettings | null;
  onSettingsUpdated: (next: EngineSettings) => void;
  onToast: (msg: string, isError?: boolean) => void;
}

const WEBDAV_PRESETS = [
  {
    label: "Alist / OpenList 本地",
    name: "我的 Alist 网盘",
    base_url: "http://127.0.0.1:5244/dav",
    username: "admin",
    root_path: "/",
    hint: "Alist 默认 WebDAV 入口为 http://IP:5244/dav，支持把你挂载的个人网盘统一多线程加速拉取",
  },
  {
    label: "群晖 / 飞牛 / 威联通 NAS",
    name: "家庭 NAS",
    base_url: "http://192.168.1.100:5005",
    username: "",
    root_path: "/",
    hint: "群晖 WebDAV Server 默认端口 5005 (HTTP) 或 5006 (HTTPS)",
  },
  {
    label: "坚果云 WebDAV",
    name: "坚果云",
    base_url: "https://dav.jianguoyun.com/dav",
    username: "",
    root_path: "/",
    hint: "请在坚果云网页端「账户信息 → 安全选项 → 第三方应用管理」生成专用应用密码",
  },
];

function renderEntryIcon(entry: WebDavEntry) {
  if (entry.is_dir) return <Folder size={17} color="var(--accent-bright)" />;
  const lower = entry.name.toLowerCase();
  if (/\.(mp4|mkv|avi|mov|webm|flv|ts|m4v)$/.test(lower)) return <Film size={17} />;
  if (/\.(zip|rar|7z|tar|gz|xz|iso|dmg)$/.test(lower)) return <Archive size={17} />;
  if (/\.(mp3|flac|wav|m4a|aac|ogg)$/.test(lower)) return <Music size={17} />;
  return <File size={17} />;
}

export const WebDavView: React.FC<WebDavViewProps> = ({
  settings,
  onSettingsUpdated,
  onToast,
}) => {
  const profiles = useMemo(() => settings?.webdav_profiles ?? [], [settings]);
  const [activeProfileId, setActiveProfileId] = useState<string>("");
  const [currentPath, setCurrentPath] = useState<string>("/");
  const [listing, setListing] = useState<WebDavListResponse | null>(null);
  const [loading, setLoading] = useState(false);
  const [filterText, setFilterText] = useState("");
  const [selectedPaths, setSelectedPaths] = useState<Set<string>>(() => new Set());
  const [downloading, setDownloading] = useState(false);

  // Add / manage profile panel
  const [showAddForm, setShowAddForm] = useState(false);
  const [newName, setNewName] = useState("");
  const [newUrl, setNewUrl] = useState("");
  const [newUser, setNewUser] = useState("");
  const [newPass, setNewPass] = useState("");
  const [newRoot, setNewRoot] = useState("/");
  const [testingConn, setTestingConn] = useState(false);
  const [saving, setSaving] = useState(false);

  useEffect(() => {
    if (!activeProfileId && profiles.length > 0) {
      setActiveProfileId(profiles[0].id);
    } else if (activeProfileId && !profiles.some((p) => p.id === activeProfileId)) {
      setActiveProfileId(profiles[0]?.id ?? "");
      setListing(null);
    }
  }, [profiles, activeProfileId]);

  const loadDir = async (profileId: string, path: string) => {
    if (!profileId) return;
    setLoading(true);
    setSelectedPaths(new Set());
    try {
      const res = await api.listWebDav(profileId, path);
      setListing(res);
      setCurrentPath(res.current_path);
    } catch (err) {
      onToast(err instanceof Error ? err.message : String(err), true);
    } finally {
      setLoading(false);
    }
  };

  useEffect(() => {
    if (activeProfileId) {
      void loadDir(activeProfileId, "/");
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [activeProfileId]);

  const persistProfiles = async (nextProfiles: WebDavProfile[]) => {
    if (!settings) return;
    setSaving(true);
    try {
      const saved = await api.updateSettings({
        ...settings,
        webdav_profiles: nextProfiles,
      });
      onSettingsUpdated(saved);
    } catch (err) {
      onToast(`保存 WebDAV 配置失败: ${err instanceof Error ? err.message : String(err)}`, true);
    } finally {
      setSaving(false);
    }
  };

  const handleTestAndAdd = async (saveAfterTest: boolean) => {
    const base = newUrl.trim();
    if (!base.startsWith("http://") && !base.startsWith("https://")) {
      onToast("WebDAV 地址必须以 http:// 或 https:// 开头", true);
      return;
    }
    const draft: WebDavProfile = {
      id: `dav-${Date.now()}`,
      name: newName.trim() || "我的 WebDAV 云盘",
      base_url: base.replace(/\/+$/, ""),
      username: newUser.trim(),
      password: newPass,
      root_path: newRoot.trim() || "/",
    };

    if (!saveAfterTest) {
      setTestingConn(true);
      try {
        const res = await api.testWebDavProfile(draft);
        onToast(`连接成功！根目录发现 ${res.entries.length} 个项目（${res.elapsed_ms}ms）`);
      } catch (err) {
        onToast(`连接测试失败: ${err instanceof Error ? err.message : String(err)}`, true);
      } finally {
        setTestingConn(false);
      }
      return;
    }

    await persistProfiles([...profiles, draft]);
    setActiveProfileId(draft.id);
    setShowAddForm(false);
    setNewName("");
    setNewUrl("");
    setNewUser("");
    setNewPass("");
    setNewRoot("/");
    onToast(`已添加 WebDAV 挂载「${draft.name}」`);
  };

  const handleRemoveProfile = async (id: string) => {
    await persistProfiles(profiles.filter((p) => p.id !== id));
    onToast("已移除该 WebDAV 挂载");
  };

  const filteredEntries = useMemo(() => {
    const entries = listing?.entries ?? [];
    const q = filterText.trim().toLowerCase();
    if (!q) return entries;
    return entries.filter((e) => e.name.toLowerCase().includes(q));
  }, [listing, filterText]);

  const selectableFiles = useMemo(
    () => filteredEntries.filter((e) => !e.is_dir),
    [filteredEntries]
  );

  const toggleSelect = (path: string) => {
    setSelectedPaths((prev) => {
      const next = new Set(prev);
      if (next.has(path)) next.delete(path);
      else next.add(path);
      return next;
    });
  };

  const handleDownloadPaths = async (paths: string[]) => {
    if (!activeProfileId || paths.length === 0) return;
    setDownloading(true);
    try {
      const created = await api.downloadWebDavFiles(activeProfileId, paths);
      onToast(`已将 ${created.length} 个云端文件加入 16 线程高速下载队列`);
      setSelectedPaths(new Set());
    } catch (err) {
      onToast(err instanceof Error ? err.message : String(err), true);
    } finally {
      setDownloading(false);
    }
  };

  const breadcrumbs = useMemo(() => {
    const parts = currentPath.split("/").filter(Boolean);
    const items: Array<{ label: string; path: string }> = [{ label: "根目录", path: "/" }];
    let acc = "";
    for (const p of parts) {
      acc += `/${p}`;
      items.push({ label: p, path: acc });
    }
    return items;
  }, [currentPath]);

  const parentPath = useMemo(() => {
    if (currentPath === "/") return null;
    const parts = currentPath.split("/").filter(Boolean);
    parts.pop();
    return parts.length ? `/${parts.join("/")}` : "/";
  }, [currentPath]);

  return (
    <div className="torrent-search-view">
      {/* Top Hero Card */}
      <div className="ts-hero-card">
        <div className="ts-hero-top">
          <div>
            <h2 className="ts-hero-title">
              <Cloud size={18} color="var(--accent-bright)" />
              <span>WebDAV / Alist / NAS 个人云盘多线程拉取</span>
            </h2>
            <p className="ts-hero-sub">
              直接挂载你的 Alist、群晖/飞牛 NAS、Nextcloud 或坚果云 WebDAV，自动携带认证头并调用 PikRush 16 线程并行高速下载。
            </p>
          </div>
          <div style={{ display: "flex", gap: 8 }}>
            <button
              className="primary-btn"
              onClick={() => setShowAddForm((v) => !v)}
            >
              <Plus size={15} />
              <span>{showAddForm ? "收起配置" : "挂载新网盘 / NAS"}</span>
            </button>
          </div>
        </div>

        {/* Profile pills */}
        {profiles.length > 0 && (
          <div className="wd-profile-strip">
            {profiles.map((p) => (
              <div
                key={p.id}
                className={`wd-profile-pill ${activeProfileId === p.id ? "active" : ""}`}
                onClick={() => setActiveProfileId(p.id)}
              >
                <Server size={13} />
                <span>{p.name}</span>
                <button
                  type="button"
                  className="wd-pill-del"
                  title="移除此挂载"
                  onClick={(e) => {
                    e.stopPropagation();
                    void handleRemoveProfile(p.id);
                  }}
                >
                  <Trash2 size={11} />
                </button>
              </div>
            ))}
          </div>
        )}

        {/* Add Profile Form */}
        {showAddForm && (
          <div className="wd-add-form">
            <div style={{ display: "flex", gap: 6, flexWrap: "wrap", marginBottom: 10 }}>
              <span style={{ fontSize: 12, color: "var(--text-muted)", alignSelf: "center" }}>
                一键填充模板：
              </span>
              {WEBDAV_PRESETS.map((pr) => (
                <button
                  key={pr.label}
                  type="button"
                  className="ts-chip"
                  onClick={() => {
                    setNewName(pr.name);
                    setNewUrl(pr.base_url);
                    setNewUser(pr.username);
                    setNewRoot(pr.root_path);
                    onToast(pr.hint);
                  }}
                >
                  {pr.label}
                </button>
              ))}
            </div>

            <div className="wd-form-grid">
              <label className="field">
                <span>挂载名称</span>
                <input
                  className="text-input"
                  placeholder="例如：家庭群晖 NAS / 我的 Alist"
                  value={newName}
                  onChange={(e) => setNewName(e.target.value)}
                />
              </label>
              <label className="field">
                <span>WebDAV 服务器地址</span>
                <input
                  className="text-input mono"
                  placeholder="http://127.0.0.1:5244/dav"
                  value={newUrl}
                  onChange={(e) => setNewUrl(e.target.value)}
                />
              </label>
              <label className="field">
                <span>用户名（可选）</span>
                <input
                  className="text-input"
                  placeholder="admin"
                  value={newUser}
                  onChange={(e) => setNewUser(e.target.value)}
                />
              </label>
              <label className="field">
                <span>密码 / 应用令牌（可选）</span>
                <input
                  className="text-input"
                  type="password"
                  placeholder="••••••••"
                  value={newPass}
                  onChange={(e) => setNewPass(e.target.value)}
                />
              </label>
              <label className="field">
                <span>默认根目录</span>
                <input
                  className="text-input mono"
                  placeholder="/"
                  value={newRoot}
                  onChange={(e) => setNewRoot(e.target.value)}
                />
              </label>
            </div>

            <div style={{ display: "flex", gap: 8, marginTop: 12, justifyContent: "flex-end" }}>
              <button
                type="button"
                className="ghost-btn"
                disabled={testingConn}
                onClick={() => void handleTestAndAdd(false)}
              >
                <Wifi size={14} />
                <span>{testingConn ? "连接探测中..." : "测试连接"}</span>
              </button>
              <button
                type="button"
                className="primary-btn"
                disabled={saving}
                onClick={() => void handleTestAndAdd(true)}
              >
                <Check size={14} />
                <span>保存并挂载</span>
              </button>
            </div>
          </div>
        )}
      </div>

      {/* Directory Explorer */}
      {profiles.length === 0 ? (
        <div className="empty-state" style={{ marginTop: 30 }}>
          <Cloud size={44} color="var(--accent)" />
          <h3>尚未挂载任何 WebDAV 网盘或 NAS</h3>
          <p>
            点击右上角「挂载新网盘 / NAS」，支持一键接入 Alist、群晖/飞牛 NAS、Nextcloud 与坚果云，使用 16 线程满速拉取大文件。
          </p>
          <button className="primary-btn" onClick={() => setShowAddForm(true)}>
            <Plus size={15} />
            <span>立即挂载</span>
          </button>
        </div>
      ) : (
        <div className="ts-results-card">
          <div className="wd-toolbar">
            <div className="wd-breadcrumbs">
              {parentPath !== null && (
                <button
                  className="mini-btn"
                  title="返回上一级"
                  onClick={() => void loadDir(activeProfileId, parentPath)}
                >
                  <ArrowLeft size={14} />
                </button>
              )}
              {breadcrumbs.map((b, idx) => (
                <React.Fragment key={b.path}>
                  {idx > 0 && <span style={{ color: "var(--text-muted)" }}>/</span>}
                  <button
                    className="wd-crumb-btn"
                    onClick={() => void loadDir(activeProfileId, b.path)}
                  >
                    {b.label}
                  </button>
                </React.Fragment>
              ))}
            </div>

            <div style={{ display: "flex", gap: 8, alignItems: "center", flexWrap: "wrap" }}>
              <div className="search-box" style={{ minWidth: 180 }}>
                <Search size={13} />
                <input
                  className="search-input"
                  placeholder="过滤当前目录..."
                  value={filterText}
                  onChange={(e) => setFilterText(e.target.value)}
                />
              </div>

              {selectableFiles.length > 0 && (
                <button
                  className="ghost-btn"
                  onClick={() => {
                    if (selectedPaths.size === selectableFiles.length) {
                      setSelectedPaths(new Set());
                    } else {
                      setSelectedPaths(new Set(selectableFiles.map((f) => f.path)));
                    }
                  }}
                >
                  {selectedPaths.size === selectableFiles.length ? (
                    <CheckSquare size={14} />
                  ) : (
                    <Square size={14} />
                  )}
                  <span>全选文件</span>
                </button>
              )}

              {selectedPaths.size > 0 && (
                <button
                  className="primary-btn"
                  disabled={downloading}
                  onClick={() => void handleDownloadPaths(Array.from(selectedPaths))}
                >
                  <Download size={14} />
                  <span>批量高速下载 ({selectedPaths.size})</span>
                </button>
              )}

              <button
                className="ghost-btn"
                disabled={loading}
                onClick={() => void loadDir(activeProfileId, currentPath)}
              >
                <RefreshCw size={14} className={loading ? "spin" : ""} />
                <span>刷新</span>
              </button>
            </div>
          </div>

          {loading ? (
            <div style={{ padding: 36, textAlign: "center", color: "var(--text-muted)" }}>
              正在读取云端目录...
            </div>
          ) : filteredEntries.length === 0 ? (
            <div style={{ padding: 36, textAlign: "center", color: "var(--text-muted)" }}>
              当前目录为空
            </div>
          ) : (
            <div className="wd-file-list">
              {filteredEntries.map((entry) => {
                const checked = selectedPaths.has(entry.path);
                return (
                  <div
                    key={entry.path}
                    className={`wd-file-row ${checked ? "selected" : ""}`}
                    onClick={() => {
                      if (entry.is_dir) {
                        void loadDir(activeProfileId, entry.path);
                      } else {
                        toggleSelect(entry.path);
                      }
                    }}
                  >
                    <div className="wd-file-left">
                      {!entry.is_dir ? (
                        <input
                          type="checkbox"
                          checked={checked}
                          onChange={() => toggleSelect(entry.path)}
                          onClick={(e) => e.stopPropagation()}
                          style={{ accentColor: "var(--accent)", width: 15, height: 15 }}
                        />
                      ) : (
                        <span style={{ width: 15 }} />
                      )}
                      {renderEntryIcon(entry)}
                      <span className="wd-file-name" title={entry.name}>
                        {entry.name}
                      </span>
                    </div>

                    <div className="wd-file-right mono">
                      <span className="wd-file-size">
                        {entry.is_dir ? "文件夹" : formatBytes(entry.size_bytes)}
                      </span>
                      {entry.modified_at && (
                        <span className="wd-file-date">{entry.modified_at.slice(0, 22)}</span>
                      )}
                      {!entry.is_dir && (
                        <button
                          className="mini-btn primary"
                          title="16 线程高速下载"
                          disabled={downloading}
                          onClick={(e) => {
                            e.stopPropagation();
                            void handleDownloadPaths([entry.path]);
                          }}
                        >
                          <Download size={13} />
                        </button>
                      )}
                    </div>
                  </div>
                );
              })}
            </div>
          )}
        </div>
      )}
    </div>
  );
};
