import React, { useMemo, useState } from "react";
import {
  ArrowDownUp,
  Check,
  Clock,
  Copy,
  Download,
  ExternalLink,
  Filter,
  KeyRound,
  RefreshCw,
  Search,
  Sparkles,
  Tag,
} from "lucide-react";
import { api } from "../api";
import type { PanSearchItem, PanSearchResponse } from "../types";
import {
  comparePanEntriesBySort,
  computeQualityCounts,
  detectQualityFromNote,
  matchesQualityFilter,
  nextPanSortOrder,
  PAN_QUALITY_FILTER_OPTIONS,
  PAN_QUALITY_LABELS,
  PAN_SORT_LABELS,
  type PanQualityFilter,
  type PanSortOrder,
} from "../utils/panQuality";

interface PanSearchViewProps {
  onDirectDownload: (url: string) => void;
  onToast: (text: string, isError?: boolean) => void;
}

interface CloudMeta {
  label: string;
  short: string;
  tone: string;
}

const CLOUD_META: Record<string, CloudMeta> = {
  quark: { label: "夸克网盘", short: "夸克", tone: "quark" },
  baidu: { label: "百度网盘", short: "百度", tone: "baidu" },
  magnet: { label: "磁力链接", short: "磁力", tone: "gold" },
  aliyun: { label: "阿里云盘", short: "阿里", tone: "aliyun" },
  xunlei: { label: "迅雷网盘", short: "迅雷", tone: "xunlei" },
  "115": { label: "115网盘", short: "115", tone: "c115" },
  guangya: { label: "光鸭云盘", short: "光鸭", tone: "gold" },
  uc: { label: "UC网盘", short: "UC", tone: "uc" },
  "123": { label: "123云盘", short: "123", tone: "c123" },
  tianyi: { label: "天翼云盘", short: "天翼", tone: "tianyi" },
  mobile: { label: "移动云盘", short: "移动", tone: "mobile" },
  pikpak: { label: "PikPak", short: "PikPak", tone: "pikpak" },
  others: { label: "其他资源", short: "其他", tone: "neutral" },
};

function getCloudMeta(cloudType: string): CloudMeta {
  const key = (cloudType || "others").toLowerCase();
  return (
    CLOUD_META[key] ?? {
      label: cloudType,
      short: cloudType,
      tone: "neutral",
    }
  );
}

function formatDatetime(raw: string): string {
  if (!raw) return "";
  const cleaned = raw.trim();
  const d = new Date(cleaned);
  if (!Number.isNaN(d.getTime())) {
    const y = d.getFullYear();
    const m = String(d.getMonth() + 1).padStart(2, "0");
    const day = String(d.getDate()).padStart(2, "0");
    const hh = String(d.getHours()).padStart(2, "0");
    const mm = String(d.getMinutes()).padStart(2, "0");
    return `${y}-${m}-${day} ${hh}:${mm}`;
  }
  return cleaned.slice(0, 19);
}

function formatSourceLabel(raw: string): string {
  if (!raw) return "";
  if (raw.startsWith("tg:")) return `TG · ${raw.slice(3)}`;
  if (raw.startsWith("plugin:")) return `插件 · ${raw.slice(7)}`;
  return raw;
}

function isHttpUrl(url: string): boolean {
  const lower = url.trim().toLowerCase();
  return lower.startsWith("http://") || lower.startsWith("https://");
}

function displayTitle(item: PanSearchItem): string {
  if (item.note && item.note.trim()) return item.note.trim();
  try {
    const u = new URL(item.url);
    return `${u.hostname}${u.pathname}`;
  } catch {
    return item.url;
  }
}

/**
 * Checks whether `url` already embeds the extraction code (e.g. `?password=jf10#` or `&pwd=1234`),
 * so copying does not redundantly append `提取码: xxx`.
 */
function urlAlreadyContainsPassword(url: string, password: string): boolean {
  const pwd = password.trim();
  if (!pwd) return false;
  const escaped = pwd.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
  const pattern = new RegExp(`(?:[?&#](?:password|pwd|code)=)${escaped}(?:[&#]|$)`, "i");
  return pattern.test(url);
}

function buildCopyPayload(item: PanSearchItem): { text: string; label: string; hasExtraPwd: boolean } {
  const pwd = (item.password || "").trim();
  if (!pwd || urlAlreadyContainsPassword(item.url, pwd)) {
    return {
      text: item.url,
      label: pwd ? "链接（已含提取码）" : "资源链接",
      hasExtraPwd: false,
    };
  }
  return {
    text: `${item.url} 提取码: ${pwd}`,
    label: "链接与提取码",
    hasExtraPwd: true,
  };
}

export const PanSearchView: React.FC<PanSearchViewProps> = ({
  onDirectDownload,
  onToast,
}) => {
  const [kw, setKw] = useState("");
  const [searching, setSearching] = useState(false);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  const [response, setResponse] = useState<PanSearchResponse | null>(null);

  const [selectedCloud, setSelectedCloud] = useState<string>("all");
  const [selectedQuality, setSelectedQuality] = useState<PanQualityFilter>("all");
  const [sortOrder, setSortOrder] = useState<PanSortOrder>("newest");
  const [resultFilter, setResultFilter] = useState("");
  const [copiedKey, setCopiedKey] = useState<string | null>(null);

  const handleSearch = async (e?: React.FormEvent) => {
    if (e) e.preventDefault();
    const trimmed = kw.trim();
    if (!trimmed) {
      onToast("请输入要搜索的资源关键词", true);
      return;
    }
    setSearching(true);
    setErrorMsg(null);
    try {
      const res = await api.searchResources({ kw: trimmed });
      setResponse(res);
      setSelectedCloud("all");
      setSelectedQuality("all");
      setResultFilter("");
      if (res.items.length === 0) {
        onToast(`未找到与「${trimmed}」相关的网盘资源`);
      }
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      setErrorMsg(msg);
      onToast(msg, true);
    } finally {
      setSearching(false);
    }
  };

  const handleCopy = async (text: string, key: string, label: string) => {
    try {
      await navigator.clipboard.writeText(text);
      setCopiedKey(key);
      onToast(`已复制${label}`);
      window.setTimeout(() => {
        setCopiedKey((prev) => (prev === key ? null : prev));
      }, 1500);
    } catch {
      onToast("复制到剪贴板失败", true);
    }
  };

  const handleOpenBrowser = async (url: string) => {
    try {
      await api.openUrl(url);
    } catch (err) {
      onToast(`无法打开浏览器: ${err instanceof Error ? err.message : String(err)}`, true);
    }
  };

  // Precompute quality strictly from `item.note` once per search response
  const annotatedItems = useMemo(() => {
    if (!response) return [];
    return response.items.map((item) => ({
      item,
      datetime: item.datetime,
      quality: detectQualityFromNote(item.note),
    }));
  }, [response]);

  // Apply cloud category + secondary keyword filter (used for real-time quality pill counts)
  const baseFilteredItems = useMemo(() => {
    const filterTerm = resultFilter.trim().toLowerCase();
    return annotatedItems.filter(({ item }) => {
      if (selectedCloud !== "all" && item.cloud_type !== selectedCloud) {
        return false;
      }
      if (!filterTerm) return true;
      const meta = getCloudMeta(item.cloud_type);
      return (
        item.note.toLowerCase().includes(filterTerm) ||
        item.url.toLowerCase().includes(filterTerm) ||
        item.source.toLowerCase().includes(filterTerm) ||
        item.password.toLowerCase().includes(filterTerm) ||
        meta.label.toLowerCase().includes(filterTerm) ||
        item.cloud_type.toLowerCase().includes(filterTerm)
      );
    });
  }, [annotatedItems, selectedCloud, resultFilter]);

  const qualityCounts = useMemo(
    () => computeQualityCounts(baseFilteredItems.map((entry) => entry.quality)),
    [baseFilteredItems]
  );

  const filteredItems = useMemo(() => {
    const matched = baseFilteredItems.filter((entry) =>
      matchesQualityFilter(entry.quality, selectedQuality)
    );
    return [...matched].sort((a, b) => comparePanEntriesBySort(a, b, sortOrder));
  }, [baseFilteredItems, selectedQuality, sortOrder]);

  return (
    <div className="ts-scroll">
      <div className="ts-container">
        <section className="ts-hero-card">
          <div className="ts-hero-top">
            <div>
              <h2 className="ts-hero-title">
                <Sparkles size={17} color="var(--accent-bright)" />
                <span>聚合网盘资源搜索</span>
              </h2>
              <p className="ts-hero-sub">
                开箱即搜，聚合检索夸克、百度、阿里、115、迅雷、磁力等全网资源；网盘分享链接支持一键复制与浏览器打开，磁力与直链可直接新建下载。
              </p>
            </div>
          </div>

          <form className="ps-search-form" onSubmit={handleSearch}>
            <div className="ps-search-input-wrap">
              <Search size={16} color="var(--text-muted)" />
              <input
                id="input-search-kw"
                className="ps-search-input"
                type="text"
                autoComplete="off"
                spellCheck={false}
                placeholder="输入影视剧名、软件、教程、电子书等关键词，按 Enter 搜索..."
                value={kw}
                onChange={(e) => setKw(e.target.value)}
                disabled={searching}
              />
            </div>

            <button
              id="btn-search-submit"
              type="submit"
              className="primary-btn ps-search-submit"
              disabled={searching}
            >
              {searching ? (
                <>
                  <RefreshCw size={15} className="spin" />
                  <span>检索中...</span>
                </>
              ) : (
                <>
                  <Search size={15} />
                  <span>搜索资源</span>
                </>
              )}
            </button>
          </form>

          {errorMsg && (
            <div className="ps-error-banner" role="alert">
              <span>{errorMsg}</span>
            </div>
          )}
        </section>

        {response ? (
          <section className="ts-results-card">
            <div className="ps-filter-header">
              <div className="ps-summary-line">
                <span>
                  关键词 <strong style={{ color: "var(--text-primary)" }}>「{response.kw}」</strong>{" "}
                  共找到{" "}
                  <strong className="mono" style={{ color: "var(--accent-bright)" }}>
                    {response.items.length}
                  </strong>{" "}
                  条有效结果
                  {response.total > response.items.length
                    ? `（总计 ${response.total} 条）`
                    : ""}
                </span>
                <span className="mono ps-elapsed">
                  耗时 {(response.elapsed_ms / 1000).toFixed(2)}s
                </span>
              </div>

              <div className="ps-filter-controls">
                <button
                  type="button"
                  id="btn-search-sort"
                  className={`ghost-btn ps-sort-btn ${sortOrder === "quality" ? "quality-active" : ""}`}
                  onClick={() => setSortOrder((prev) => nextPanSortOrder(prev))}
                  title="点击切换排序：时间最新优先 → 时间最早优先 → 画质优先"
                >
                  <ArrowDownUp size={13} />
                  <span>{PAN_SORT_LABELS[sortOrder]}</span>
                </button>

                <div className="ps-secondary-filter">
                  <Filter size={13} color="var(--text-muted)" />
                  <input
                    id="input-search-subfilter"
                    type="text"
                    className="ps-subfilter-input"
                    autoComplete="off"
                    spellCheck={false}
                    placeholder="在结果中二次过滤（标题 / 提取码 / 来源）..."
                    value={resultFilter}
                    onChange={(e) => setResultFilter(e.target.value)}
                  />
                  {resultFilter && (
                    <button
                      type="button"
                      className="ps-clear-filter"
                      onClick={() => setResultFilter("")}
                      title="清空二次过滤"
                    >
                      清除
                    </button>
                  )}
                </div>
              </div>
            </div>

            {response.groups.length > 0 && (
              <div className="ps-cloud-tabs" role="tablist" aria-label="按分类筛选">
                <button
                  type="button"
                  role="tab"
                  aria-selected={selectedCloud === "all"}
                  className={`ts-chip ${selectedCloud === "all" ? "active" : ""}`}
                  onClick={() => setSelectedCloud("all")}
                >
                  <span>全部</span>
                  <span className="ps-chip-count mono">{response.items.length}</span>
                </button>
                {response.groups.map((g) => {
                  const meta = getCloudMeta(g.cloud_type);
                  return (
                    <button
                      key={g.cloud_type}
                      type="button"
                      role="tab"
                      aria-selected={selectedCloud === g.cloud_type}
                      className={`ts-chip ${selectedCloud === g.cloud_type ? "active" : ""}`}
                      onClick={() => setSelectedCloud(g.cloud_type)}
                    >
                      <span>{meta.short}</span>
                      <span className="ps-chip-count mono">{g.count}</span>
                    </button>
                  );
                })}
              </div>
            )}

            {response.items.length > 0 && (
              <div className="ps-quality-tabs" role="tablist" aria-label="按清晰度筛选">
                {PAN_QUALITY_FILTER_OPTIONS.map((opt) => {
                  const count = qualityCounts[opt.value];
                  const isActive = selectedQuality === opt.value;
                  const tierClass = opt.value === "all" ? "tier-all" : `tier-${opt.value}`;
                  return (
                    <button
                      key={opt.value}
                      type="button"
                      role="tab"
                      aria-selected={isActive}
                      className={`ps-quality-chip ${tierClass} ${isActive ? "active" : ""} ${count === 0 ? "is-empty" : ""}`}
                      onClick={() => setSelectedQuality(opt.value)}
                    >
                      <span>{opt.label}</span>
                      <span className="ps-chip-count mono">{count}</span>
                    </button>
                  );
                })}
              </div>
            )}

            {filteredItems.length === 0 ? (
              <div className="ps-empty-box">
                <p>当前筛选条件下没有匹配的资源。</p>
                {(selectedCloud !== "all" || selectedQuality !== "all" || resultFilter) && (
                  <button
                    type="button"
                    className="ghost-btn"
                    onClick={() => {
                      setSelectedCloud("all");
                      setSelectedQuality("all");
                      setResultFilter("");
                    }}
                  >
                    重置筛选条件
                  </button>
                )}
              </div>
            ) : (
              <div className="ps-result-list">
                {filteredItems.map(({ item, quality }, idx) => {
                  const meta = getCloudMeta(item.cloud_type);
                  const rowKey = `${item.cloud_type}-${idx}-${item.url}`;
                  const canOpenInBrowser = !item.is_direct_download && isHttpUrl(item.url);
                  const formattedTime = formatDatetime(item.datetime);
                  const sourceText = formatSourceLabel(item.source);
                  const copyInfo = buildCopyPayload(item);

                  return (
                    <article key={rowKey} className="ps-result-item">
                      <div className="ps-result-main">
                        <div className="ps-result-head">
                          <span className={`ps-cloud-badge tone-${meta.tone}`}>
                            {meta.label}
                          </span>
                          <span
                            className={`ps-quality-badge tier-${quality.primary}`}
                            title={
                              quality.tiers.length > 1
                                ? `检测到多画质：${quality.tiers.map((t) => PAN_QUALITY_LABELS[t]).join(" / ")}`
                                : `画质检测：${PAN_QUALITY_LABELS[quality.primary]}`
                            }
                          >
                            {PAN_QUALITY_LABELS[quality.primary]}
                          </span>
                          {quality.tags.map((tag) => (
                            <span key={tag} className="ps-quality-tag">
                              {tag}
                            </span>
                          ))}
                          {item.password && (
                            <button
                              type="button"
                              className="ps-pwd-pill"
                              onClick={() =>
                                void handleCopy(
                                  item.password,
                                  `${rowKey}:pwd`,
                                  `提取码 ${item.password}`
                                )
                              }
                              title="点击单独复制提取码"
                            >
                              <KeyRound size={11} />
                              <span>提取码</span>
                              <strong className="mono">{item.password}</strong>
                              {copiedKey === `${rowKey}:pwd` ? (
                                <Check size={11} />
                              ) : (
                                <Copy size={10} />
                              )}
                            </button>
                          )}
                          {sourceText && (
                            <span className="ps-meta-pill" title={`来源: ${item.source}`}>
                              <Tag size={11} />
                              <span>{sourceText}</span>
                            </span>
                          )}
                          {formattedTime && (
                            <span className="ps-meta-pill mono">
                              <Clock size={11} />
                              <span>{formattedTime}</span>
                            </span>
                          )}
                        </div>

                        <h3 className="ps-result-title" title={displayTitle(item)}>
                          {displayTitle(item)}
                        </h3>

                        <div className="ps-result-url mono" title={item.url}>
                          {item.url}
                        </div>
                      </div>

                      <div className="ps-result-actions">
                        {item.is_direct_download ? (
                          <>
                            <button
                              type="button"
                              className="primary-btn ps-act-btn ps-dl-btn"
                              onClick={() => onDirectDownload(item.url)}
                              title="打开「新建下载」并交给本地 aria2 / 高速引擎下载"
                            >
                              <Download size={13} />
                              <span>新建下载</span>
                            </button>

                            <button
                              type="button"
                              className="ghost-btn ps-act-btn"
                              onClick={() =>
                                void handleCopy(item.url, `${rowKey}:link`, "资源链接")
                              }
                              title="复制链接"
                            >
                              {copiedKey === `${rowKey}:link` ? (
                                <Check size={13} color="var(--success)" />
                              ) : (
                                <Copy size={13} />
                              )}
                              <span>复制链接</span>
                            </button>
                          </>
                        ) : (
                          <>
                            <button
                              type="button"
                              className="ghost-btn ps-act-btn"
                              onClick={() =>
                                void handleCopy(
                                  copyInfo.text,
                                  `${rowKey}:link`,
                                  copyInfo.label
                                )
                              }
                              title={
                                copyInfo.hasExtraPwd
                                  ? "复制分享链接和提取码"
                                  : "复制分享链接"
                              }
                            >
                              {copiedKey === `${rowKey}:link` ? (
                                <Check size={13} color="var(--success)" />
                              ) : (
                                <Copy size={13} />
                              )}
                              <span>{copyInfo.hasExtraPwd ? "复制链接 / 提取码" : "复制链接"}</span>
                            </button>

                            {canOpenInBrowser && (
                              <button
                                type="button"
                                className="ghost-btn ps-act-btn"
                                onClick={() => void handleOpenBrowser(item.url)}
                                title="使用系统默认浏览器打开该网盘分享页"
                              >
                                <ExternalLink size={13} />
                                <span>浏览器打开</span>
                              </button>
                            )}
                          </>
                        )}
                      </div>
                    </article>
                  );
                })}
              </div>
            )}
          </section>
        ) : (
          <section className="ts-results-card ps-welcome-card">
            <div className="ps-empty-box">
              <Search size={30} color="var(--accent)" style={{ opacity: 0.85 }} />
              <h3>输入关键词，开箱即搜全网网盘与磁力资源</h3>
              <p>
                结果自动按网盘与资源类型分类并支持时间排序和二次筛选；普通网盘分享页可一键复制链接/提取码或在浏览器打开，磁力链与直链支持直接调用本地引擎新建下载。
              </p>
            </div>
          </section>
        )}
      </div>
    </div>
  );
};
