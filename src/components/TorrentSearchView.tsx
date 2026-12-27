import React, { useMemo, useState } from "react";
import {
  Activity,
  ArrowDownToLine,
  Check,
  Compass,
  Copy,
  Database,
  Download,
  Flame,
  Loader2,
  Plus,
  RefreshCw,
  Search,
  ShieldCheck,
  SlidersHorizontal,
  Trash2,
} from "lucide-react";
import { api, formatBytes } from "../api";
import type {
  EngineSettings,
  MagnetHealthItem,
  SearchSourceKind,
  TorrentSearchResponse,
  TorrentSearchResult,
  TorrentSearchSource,
} from "../types";

interface TorrentSearchViewProps {
  settings: EngineSettings | null;
  onSettingsUpdated: (next: EngineSettings) => void;
  onDownloadItem: (source: string, name?: string) => Promise<void>;
  onToast: (msg: string, isError?: boolean) => void;
}

const QUICK_KEYWORDS = ["Ubuntu", "Debian", "Blender", "Public Domain", "Dataset"];

const SOURCE_PRESETS: Array<{
  label: string;
  kind: SearchSourceKind;
  name: string;
  url: string;
  hint: string;
}> = [
  {
    label: "Jackett / Prowlarr (Torznab)",
    kind: "torznab",
    name: "我的 Jackett / Prowlarr 聚合源",
    url: "http://127.0.0.1:9117/api/v2.0/indexers/all/results/torznab/api?apikey={apikey}&t=search&q={query}",
    hint: "填你的本地/远程 Jackett 或 Prowlarr Torznab 地址及 API Key，可一次聚合搜索你订阅的全部合规索引器",
  },
  {
    label: "通用 RSS 种子源",
    kind: "rss",
    name: "自定义 RSS 种子源",
    url: "https://example.com/search?q={query}&format=rss",
    hint: "支持标准 RSS / Newznab / Torznab XML，自动提取磁力、.torrent 与做种数",
  },
  {
    label: "通用 JSON 磁力接口",
    kind: "json",
    name: "自定义 JSON 搜索接口",
    url: "https://example.com/api/search?q={query}",
    hint: "支持标准 JSON 数组或 results/data/items 列表（兼容 Bitmagnet / Jackett JSON / 自建 API）",
  },
];

function renderHealthBadge(health: string, seeders: number, verified: boolean) {
  if (health === "hot") {
    return (
      <span
        className="ts-health-badge hot"
        title={verified ? "已通过实时 Tracker 探测确认高速活种" : "热种"}
      >
        <Flame size={12} />
        <span>极速热种 · {seeders} 做种</span>
      </span>
    );
  }
  if (health === "alive") {
    return (
      <span
        className="ts-health-badge alive"
        title={verified ? "已通过实时 Tracker 探测确认活种" : "可用活种"}
      >
        <ShieldCheck size={12} />
        <span>{seeders > 0 ? `活种 · ${seeders} 做种` : "直连可用 · WebSeed"}</span>
      </span>
    );
  }
  if (health === "dead") {
    return (
      <span className="ts-health-badge dead" title="实时探测 0 做种，默认会被自动过滤">
        <span>死种 · 0 做种</span>
      </span>
    );
  }
  return (
    <span className="ts-health-badge unknown" title="当前网络未能连接到公共 Tracker 验活">
      <span>待验活</span>
    </span>
  );
}

export const TorrentSearchView: React.FC<TorrentSearchViewProps> = ({
  settings,
  onSettingsUpdated,
  onDownloadItem,
  onToast,
}) => {
  const [query, setQuery] = useState("");
  const [filterDead, setFilterDead] = useState(true);
  const [verifyLive, setVerifyLive] = useState(true);
  const [minSeeders, setMinSeeders] = useState<number>(1);
  const [sortBy, setSortBy] = useState<"seeders" | "size" | "date">("seeders");

  const [searching, setSearching] = useState(false);
  const [response, setResponse] = useState<TorrentSearchResponse | null>(null);
  const [downloadedKeys, setDownloadedKeys] = useState<Set<string>>(() => new Set());
  const [downloadingKey, setDownloadingKey] = useState<string | null>(null);

  // Panels: Custom Source Manager & Batch Magnet Health Checker
  const [showSourcesPanel, setShowSourcesPanel] = useState(false);
  const [showHealthPanel, setShowHealthPanel] = useState(false);

  // Add custom source form
  const [newName, setNewName] = useState("");
  const [newKind, setNewKind] = useState<SearchSourceKind>("torznab");
  const [newUrl, setNewUrl] = useState("");
  const [newApiKey, setNewApiKey] = useState("");
  const [savingSources, setSavingSources] = useState(false);

  // Batch Magnet Health Check state
  const [magnetInput, setMagnetInput] = useState("");
  const [checkingHealth, setCheckingHealth] = useState(false);
  const [healthItems, setHealthItems] = useState<MagnetHealthItem[] | null>(null);

  const sources = useMemo(() => settings?.search_sources ?? [], [settings]);
  const enabledCount = useMemo(
    () => sources.filter((s) => s.enabled).length,
    [sources]
  );

  const runSearch = async (overrideQuery?: string) => {
    const q = (overrideQuery ?? query).trim();
    if (!q) {
      onToast("请输入要搜索的资源关键词", true);
      return;
    }
    if (overrideQuery !== undefined) {
      setQuery(overrideQuery);
    }
    setSearching(true);
    try {
      const res = await api.searchTorrents({
        query: q,
        filter_dead: filterDead,
        verify_live_trackers: verifyLive,
        min_seeders: minSeeders,
        sort_by: sortBy,
      });
      setResponse(res);
      if (res.results.length === 0) {
        onToast(
          res.filtered_dead_count > 0
            ? `搜到 ${res.total_found} 条，但全部为 0 做种死种已被过滤（可关闭“过滤死种”查看）`
            : "当前启用的搜索源未搜到匹配资源，可在「搜索源管理」中接入自定义 Torznab/RSS/JSON 源"
        );
      }
    } catch (err) {
      onToast(err instanceof Error ? err.message : String(err), true);
    } finally {
      setSearching(false);
    }
  };

  const handleDownloadResult = async (item: TorrentSearchResult) => {
    const key = item.info_hash || item.torrent_url || item.title;
    // Prefer direct `.torrent` URL (instant metadata + HTTP WebSeeds) when present, otherwise live-tracker-enriched magnet!
    const source = item.torrent_url || item.magnet;
    if (!source) {
      onToast("该条目缺少有效的磁力或种子链接", true);
      return;
    }
    setDownloadingKey(key);
    try {
      await onDownloadItem(source, item.title);
      setDownloadedKeys((prev) => new Set(prev).add(key));
    } finally {
      setDownloadingKey(null);
    }
  };

  const handleCopyMagnet = async (text: string) => {
    try {
      await navigator.clipboard.writeText(text);
      onToast("已复制带实时 Tracker 的加速磁力链接");
    } catch {
      onToast("复制失败，请手动选择复制", true);
    }
  };

  const persistSources = async (nextSources: TorrentSearchSource[]) => {
    if (!settings) return;
    setSavingSources(true);
    try {
      const saved = await api.updateSettings({
        ...settings,
        search_sources: nextSources,
      });
      onSettingsUpdated(saved);
    } catch (err) {
      onToast(`保存搜索源失败: ${err instanceof Error ? err.message : String(err)}`, true);
    } finally {
      setSavingSources(false);
    }
  };

  const handleToggleSource = async (id: string) => {
    const next = sources.map((s) => (s.id === id ? { ...s, enabled: !s.enabled } : s));
    await persistSources(next);
  };

  const handleDeleteSource = async (id: string) => {
    const next = sources.filter((s) => s.id !== id);
    await persistSources(next);
    onToast("已移除自定义搜索源");
  };

  const handleAddCustomSource = async (e: React.FormEvent) => {
    e.preventDefault();
    const name = newName.trim();
    const url = newUrl.trim();
    if (!name || !url) {
      onToast("请填写搜索源名称与接口地址", true);
      return;
    }
    if (!url.startsWith("http://") && !url.startsWith("https://")) {
      onToast("搜索源地址必须以 http:// 或 https:// 开头", true);
      return;
    }
    const created: TorrentSearchSource = {
      id: `custom-${Date.now()}`,
      name,
      kind: newKind,
      url_template: url,
      api_key: newApiKey.trim(),
      enabled: true,
      builtin: false,
    };
    await persistSources([...sources, created]);
    setNewName("");
    setNewUrl("");
    setNewApiKey("");
    onToast(`已添加搜索源「${name}」`);
  };

  const handleBatchCheckMagnets = async () => {
    if (!magnetInput.trim()) {
      onToast("请先粘贴一条或多条磁力链接 / 40 位 InfoHash", true);
      return;
    }
    setCheckingHealth(true);
    try {
      const items = await api.checkMagnetsHealth(magnetInput);
      setHealthItems(items);
      const aliveCount = items.filter((i) => i.health === "hot" || i.health === "alive").length;
      const deadCount = items.filter((i) => i.health === "dead").length;
      onToast(`验活完成：${aliveCount} 个活种，${deadCount} 个死种`);
    } catch (err) {
      onToast(err instanceof Error ? err.message : String(err), true);
    } finally {
      setCheckingHealth(false);
    }
  };

  const handleDownloadAllAliveMagnets = async () => {
    if (!healthItems) return;
    const alive = healthItems.filter((i) => i.health === "hot" || i.health === "alive");
    if (alive.length === 0) {
      onToast("没有可下载的活种", true);
      return;
    }
    await onDownloadItem(alive.map((i) => i.magnet).join("\n"));
  };

  return (
    <div className="ts-container">
      {/* Hero Search Card */}
      <div className="ts-hero-card">
        <form
          className="ts-search-form"
          onSubmit={(e) => {
            e.preventDefault();
            void runSearch();
          }}
        >
          <div className="ts-input-wrap">
            <Search size={18} className="ts-input-icon" />
            <input
              id="torrent-search-input"
              className="ts-search-input"
              type="text"
              placeholder="输入资源名称关键词，回车并行聚合搜索并实时过滤死种..."
              value={query}
              onChange={(e) => setQuery(e.target.value)}
            />
          </div>
          <button
            id="btn-run-torrent-search"
            type="submit"
            className="primary-btn ts-search-btn"
            disabled={searching}
          >
            {searching ? (
              <>
                <Loader2 size={16} className="spin" />
                <span>搜源验活中...</span>
              </>
            ) : (
              <>
                <Compass size={16} />
                <span>全网搜活种</span>
              </>
            )}
          </button>
        </form>

        <div className="ts-controls-row">
          <div className="ts-toggles">
            <label className="ts-chip-toggle" title="自动屏蔽实时探测为 0 做种或已失效的死种链接">
              <input
                type="checkbox"
                checked={filterDead}
                onChange={(e) => setFilterDead(e.target.checked)}
              />
              <ShieldCheck size={14} />
              <span>自动过滤死种</span>
            </label>

            <label
              className="ts-chip-toggle"
              title="通过 BEP-15 UDP + BEP-48 HTTPS 公共 Tracker 批量探测每个种子的真实在线做种数"
            >
              <input
                type="checkbox"
                checked={verifyLive}
                onChange={(e) => setVerifyLive(e.target.checked)}
              />
              <Activity size={14} />
              <span>实时 Tracker 验活</span>
            </label>

            <select
              className="ts-mini-select"
              value={minSeeders}
              onChange={(e) => setMinSeeders(Number(e.target.value))}
              title="最低做种数门槛"
            >
              <option value={1}>做种 ≥ 1</option>
              <option value={5}>做种 ≥ 5</option>
              <option value={20}>热种 ≥ 20</option>
            </select>

            <select
              className="ts-mini-select"
              value={sortBy}
              onChange={(e) => setSortBy(e.target.value as "seeders" | "size" | "date")}
              title="结果排序方式"
            >
              <option value="seeders">按活种健康度</option>
              <option value="size">按文件大小</option>
              <option value="date">按发布时间</option>
            </select>
          </div>

          <div className="ts-panel-actions">
            <button
              type="button"
              className={`ghost-btn ${showHealthPanel ? "ts-btn-active" : ""}`}
              onClick={() => {
                setShowHealthPanel((v) => !v);
                setShowSourcesPanel(false);
              }}
            >
              <Activity size={14} />
              <span>磁力批量验活</span>
            </button>
            <button
              type="button"
              className={`ghost-btn ${showSourcesPanel ? "ts-btn-active" : ""}`}
              onClick={() => {
                setShowSourcesPanel((v) => !v);
                setShowHealthPanel(false);
              }}
            >
              <SlidersHorizontal size={14} />
              <span>搜索源管理 ({enabledCount}/{sources.length})</span>
            </button>
          </div>
        </div>

        <div className="ts-quick-row">
          <span className="ts-quick-label">快速体验：</span>
          {QUICK_KEYWORDS.map((kw) => (
            <button
              key={kw}
              type="button"
              className="ts-quick-pill"
              onClick={() => void runSearch(kw)}
            >
              {kw}
            </button>
          ))}
        </div>
      </div>

      {/* Optional Batch Magnet Health Check Panel */}
      {showHealthPanel && (
        <div className="ts-drawer-card">
          <div className="ts-drawer-header">
            <div>
              <h3>
                <Activity size={16} color="var(--accent)" />
                <span>磁力链接实时验活（BEP-15 UDP + HTTPS Tracker 批量探测）</span>
              </h3>
              <p>
                粘贴任意一条或多条 <code>magnet:?</code> 或 40 位 Hash（每行一条），一键检测实时做种数并屏蔽死种
              </p>
            </div>
            <div style={{ display: "flex", gap: 8 }}>
              <button
                type="button"
                className="primary-btn"
                disabled={checkingHealth}
                onClick={() => void handleBatchCheckMagnets()}
              >
                {checkingHealth ? (
                  <>
                    <Loader2 size={14} className="spin" />
                    <span>探测中...</span>
                  </>
                ) : (
                  <>
                    <ShieldCheck size={14} />
                    <span>开始实时验活</span>
                  </>
                )}
              </button>
              {healthItems && healthItems.some((i) => i.health === "hot" || i.health === "alive") && (
                <button
                  type="button"
                  className="ghost-btn"
                  onClick={() => void handleDownloadAllAliveMagnets()}
                >
                  <Download size={14} />
                  <span>一键下载全部活种</span>
                </button>
              )}
            </div>
          </div>

          <textarea
            className="text-input ts-magnet-textarea mono"
            rows={4}
            placeholder={"magnet:?xt=urn:btih:...\n支持同时粘贴多条磁力链或 40 位 InfoHash"}
            value={magnetInput}
            onChange={(e) => setMagnetInput(e.target.value)}
          />

          {healthItems && (
            <div className="ts-health-list">
              {healthItems.map((h) => (
                <div key={h.info_hash} className={`ts-health-row ${h.health}`}>
                  <div className="ts-health-info">
                    {renderHealthBadge(h.health, h.seeders, h.verified)}
                    <span className="ts-health-title">{h.title}</span>
                    <span className="ts-meta-mono mono">
                      ↑ {h.seeders} · ↓ {h.leechers} · Hash {h.info_hash.slice(0, 12)}
                    </span>
                  </div>
                  <div className="ts-row-actions">
                    <button
                      type="button"
                      className="ghost-btn"
                      onClick={() => void handleCopyMagnet(h.magnet)}
                    >
                      <Copy size={13} />
                    </button>
                    <button
                      type="button"
                      className="primary-btn ts-dl-mini"
                      disabled={h.health === "dead"}
                      onClick={() => void onDownloadItem(h.magnet, h.title)}
                    >
                      <Download size={13} />
                      <span>下载</span>
                    </button>
                  </div>
                </div>
              ))}
            </div>
          )}
        </div>
      )}

      {/* Optional Search Sources Manager Panel (Jackett / Prowlarr / Torznab / RSS / JSON) */}
      {showSourcesPanel && (
        <div className="ts-drawer-card">
          <div className="ts-drawer-header">
            <div>
              <h3>
                <Database size={16} color="var(--accent)" />
                <span>搜索源管理（支持内置公开源 + 自定义 Torznab / Jackett / Prowlarr / RSS / JSON）</span>
              </h3>
              <p>
                类似 qBittorrent / 蟒蛇下载器自定义源规则：内置公开合规档案源开箱即用，也可接入你自己的 Jackett / Prowlarr / 社区 RSS 与 JSON 搜索接口
              </p>
            </div>
          </div>

          <div className="ts-source-list">
            {sources.map((src) => (
              <div key={src.id} className="ts-source-row">
                <label className="switch">
                  <input
                    type="checkbox"
                    checked={src.enabled}
                    disabled={savingSources}
                    onChange={() => void handleToggleSource(src.id)}
                  />
                  <span className="switch-slider" />
                </label>
                <div className="ts-source-meta">
                  <div className="ts-source-title-line">
                    <strong>{src.name}</strong>
                    <span className="ts-kind-pill mono">{src.kind.toUpperCase()}</span>
                    {src.builtin && <span className="ts-builtin-pill">内置</span>}
                  </div>
                  <span className="ts-source-url mono">{src.url_template}</span>
                </div>
                {!src.builtin && (
                  <button
                    type="button"
                    className="icon-btn"
                    title="删除此自定义源"
                    disabled={savingSources}
                    onClick={() => void handleDeleteSource(src.id)}
                  >
                    <Trash2 size={14} />
                  </button>
                )}
              </div>
            ))}
          </div>

          <form className="ts-add-source-form" onSubmit={(e) => void handleAddCustomSource(e)}>
            <div className="ts-preset-row">
              <span className="ts-quick-label">快速填模板：</span>
              {SOURCE_PRESETS.map((p) => (
                <button
                  key={p.label}
                  type="button"
                  className="ts-quick-pill"
                  title={p.hint}
                  onClick={() => {
                    setNewKind(p.kind);
                    setNewName(p.name);
                    setNewUrl(p.url);
                  }}
                >
                  {p.label}
                </button>
              ))}
            </div>

            <div className="ts-add-grid">
              <input
                className="text-input"
                type="text"
                placeholder="源名称，如：我的 Jackett 全站源"
                value={newName}
                onChange={(e) => setNewName(e.target.value)}
              />
              <select
                className="text-input"
                value={newKind}
                onChange={(e) => setNewKind(e.target.value as SearchSourceKind)}
              >
                <option value="torznab">Torznab / Jackett / Prowlarr (XML)</option>
                <option value="rss">通用 RSS 种子订阅</option>
                <option value="json">通用 JSON 接口</option>
              </select>
              <input
                className="text-input mono"
                type="text"
                placeholder="可选 API Key（Torznab/Jackett 填这里）"
                value={newApiKey}
                onChange={(e) => setNewApiKey(e.target.value)}
              />
            </div>

            <div className="ts-add-url-row">
              <input
                className="text-input mono"
                type="text"
                placeholder="接口模板，用 {query} 代表搜索词，如 https://.../api?t=search&q={query}"
                value={newUrl}
                onChange={(e) => setNewUrl(e.target.value)}
              />
              <button type="submit" className="primary-btn" disabled={savingSources}>
                <Plus size={15} />
                <span>添加搜索源</span>
              </button>
            </div>
          </form>
        </div>
      )}

      {/* Search Stats Summary Bar */}
      {response && (
        <div className="ts-summary-bar">
          <div className="ts-summary-metrics">
            <span>
              共搜到 <strong className="mono">{response.total_found}</strong> 条
            </span>
            <span className="ts-dot">·</span>
            <span className="ts-summary-alive">
              保留可用 <strong className="mono">{response.results.length}</strong> 条
            </span>
            {response.filtered_dead_count > 0 && (
              <>
                <span className="ts-dot">·</span>
                <span className="ts-summary-filtered">
                  已自动过滤 <strong className="mono">{response.filtered_dead_count}</strong> 个死种
                </span>
              </>
            )}
            <span className="ts-dot">·</span>
            <span>
              实时验活 <strong className="mono">{response.verified_swarm_count}</strong> 条
            </span>
            <span className="ts-dot">·</span>
            <span className="mono">{(response.elapsed_ms / 1000).toFixed(2)}s</span>
          </div>

          <div className="ts-source-pills">
            {response.source_stats.map((st) => (
              <span
                key={st.source_id}
                className={`ts-stat-pill ${st.error ? "err" : ""}`}
                title={st.error ? `异常: ${st.error}` : `耗时 ${st.elapsed_ms}ms`}
              >
                {st.source_name}: {st.error ? "超时/异常" : `${st.count} 条`}
              </span>
            ))}
          </div>
        </div>
      )}

      {/* Results List */}
      <div className="ts-results-area">
        {searching && !response && (
          <div className="ts-empty-state">
            <Loader2 size={32} color="var(--accent)" className="spin" />
            <h3>正在并行搜源并向全球 Tracker 批量验活...</h3>
            <p>自动剔除 0 做种死种，并为可用磁力注入最快活跃 Tracker</p>
          </div>
        )}

        {!searching && !response && (
          <div className="ts-empty-state">
            <Compass size={38} color="var(--accent)" />
            <h3>全网种子聚合搜索 · 实时活种过滤</h3>
            <p>
              输入关键词即可并行检索已启用搜索源，通过 <strong>BEP-15 UDP + HTTPS Tracker</strong> 实时校验做种数，自动屏蔽无法下载的死种；点击右上角「搜索源管理」还可随时接入 Jackett / Prowlarr / 自定义 RSS / JSON 规则源。
            </p>
          </div>
        )}

        {response && response.results.length === 0 && !searching && (
          <div className="ts-empty-state">
            <RefreshCw size={32} color="var(--text-muted)" />
            <h3>当前筛选条件下暂无可用活种</h3>
            <p>
              {response.filtered_dead_count > 0
                ? `已为你自动屏蔽 ${response.filtered_dead_count} 条无做种死种。可尝试更换关键词，或在「搜索源管理」中接入更多自定义 Torznab/RSS 源。`
                : "请尝试更换英文/简称关键词，或在「搜索源管理」中启用/接入更多自定义搜索源。"}
            </p>
          </div>
        )}

        {response && response.results.length > 0 && (
          <div className="ts-result-list">
            {response.results.map((item) => {
              const key = item.info_hash || item.torrent_url || item.title;
              const isAdded = downloadedKeys.has(key);
              const isBusy = downloadingKey === key;
              return (
                <div key={key} className="ts-result-card">
                  <div className="ts-result-main">
                    <div className="ts-result-top">
                      {renderHealthBadge(item.health, item.seeders, item.swarm_verified)}
                      <span className="ts-source-tag">{item.source_name}</span>
                      {item.category && <span className="ts-cat-tag">{item.category}</span>}
                      {item.torrent_url && (
                        <span className="ts-cat-tag ts-direct-tag" title="含直链 .torrent 种子，秒出目录无需等待 DHT">
                          秒解种子
                        </span>
                      )}
                    </div>

                    <div className="ts-result-title" title={item.title}>
                      {item.title}
                    </div>

                    <div className="ts-result-meta mono">
                      <span>{item.size_bytes > 0 ? formatBytes(item.size_bytes) : "大小待解析"}</span>
                      <span>↑ {item.seeders} 做种</span>
                      <span>↓ {item.leechers} 下载</span>
                      {item.completed > 0 && <span>✓ {item.completed} 完成</span>}
                      {item.published_at && <span>{item.published_at}</span>}
                      {item.info_hash && <span>Hash: {item.info_hash.slice(0, 12)}</span>}
                    </div>
                  </div>

                  <div className="ts-result-actions">
                    {(item.magnet || item.torrent_url) && (
                      <button
                        type="button"
                        className="ghost-btn"
                        title="复制加速磁力/种子链接"
                        onClick={() => void handleCopyMagnet(item.magnet || item.torrent_url || "")}
                      >
                        <Copy size={14} />
                        <span>复制</span>
                      </button>
                    )}
                    <button
                      type="button"
                      className={`primary-btn ts-dl-btn ${isAdded ? "added" : ""}`}
                      disabled={isBusy}
                      onClick={() => void handleDownloadResult(item)}
                    >
                      {isBusy ? (
                        <Loader2 size={14} className="spin" />
                      ) : isAdded ? (
                        <Check size={14} />
                      ) : (
                        <ArrowDownToLine size={14} />
                      )}
                      <span>{isAdded ? "已加入队列" : "一键高速下载"}</span>
                    </button>
                  </div>
                </div>
              );
            })}
          </div>
        )}
      </div>
    </div>
  );
};
