// PikRush Background Service Worker (MV3)
// - Network-level video/HLS/DASH media sniffer (highest-res ranking)
// - Automatic file download interception to PikRush desktop (127.0.0.1:16889)
// - Automatic Cookie/Referer/UA header forwarding to eliminate 403 Forbidden

const DEFAULT_SETTINGS = {
  bridgeUrl: "http://127.0.0.1:16889",
  autoInterceptDownloads: true,
  minInterceptSizeMB: 3,
  showFloatingBar: true,
  focusWindowOnSend: false,
};

const FILE_EXT_INTERCEPT = new Set([
  "exe", "msi", "zip", "rar", "7z", "tar", "gz", "xz", "bz2", "zst",
  "iso", "img", "dmg", "pkg", "deb", "rpm", "appimage", "apk",
  "mp4", "mkv", "mov", "avi", "wmv", "flv", "webm", "ts", "m4v",
  "mp3", "flac", "wav", "aac", "m4a", "torrent", "bin",
]);

const MEDIA_URL_RE = /\.(m3u8|mp4|webm|flv|mpd|mov|mkv|m4v)(\?|$|#)/i;
const IGNORE_URL_RE = /\.(ts|m4s|jpg|jpeg|png|gif|webp|svg|css|js|woff2?|ico|vtt|srt)(\?|$)/i;

// Per-tab sniffed media: Map<tabId, Map<dedupeKey, MediaItem>>
const tabMedia = new Map();
// Recent request headers cache: Map<requestId, { referer, origin, userAgent }>
const reqHeadersCache = new Map();
// Track URLs recently forwarded to avoid re-intercept loops
const bypassedUrls = new Set();

async function getSettings() {
  const stored = await chrome.storage.local.get("pikrushSettings");
  return { ...DEFAULT_SETTINGS, ...(stored.pikrushSettings || {}) };
}

async function saveSettings(next) {
  const merged = { ...(await getSettings()), ...next };
  await chrome.storage.local.set({ pikrushSettings: merged });
  // Notify tabs about floating bar toggle
  const tabs = await chrome.tabs.query({});
  for (const t of tabs) {
    if (t.id) {
      chrome.tabs.sendMessage(t.id, { type: "SETTINGS_UPDATED", settings: merged }).catch(() => {});
    }
  }
  return merged;
}

function getTabStore(tabId) {
  if (!tabMedia.has(tabId)) {
    tabMedia.set(tabId, new Map());
  }
  return tabMedia.get(tabId);
}

function normalizeKey(url) {
  try {
    const u = new URL(url);
    // Keep path + differentiating query params (e.g. Douyin video_id / Bilibili id), drop volatile range params
    u.searchParams.delete("range");
    u.searchParams.delete("rbuf");
    return u.origin + u.pathname + (u.search ? u.search.slice(0, 120) : "");
  } catch {
    return url.slice(0, 180);
  }
}

function qualityScore(item) {
  const pixels = (item.width || 0) * (item.height || 0);
  const height = item.height || guessHeightFromLabel(item.qualityLabel) || guessHeightFromUrl(item.url);
  const bitrate = item.bitrate || 0;
  const size = item.size || 0;
  const isMasterHls = item.type === "hls" ? 1 : 0;
  // Prefer highest explicit pixel height, then bitrate, then content-length, then HLS
  return height * 1e11 + pixels * 1e3 + bitrate * 10 + Math.min(size, 1e10) / 100 + isMasterHls * 5e10;
}

function guessHeightFromLabel(label) {
  if (!label) return 0;
  const low = String(label).toLowerCase();
  if (low.includes("4k") || low.includes("2160")) return 2160;
  if (low.includes("2k") || low.includes("1440")) return 1440;
  if (low.includes("1080")) return 1080;
  if (low.includes("720")) return 720;
  if (low.includes("540")) return 540;
  if (low.includes("480")) return 480;
  if (low.includes("360")) return 360;
  return 0;
}

function guessHeightFromUrl(url) {
  const m = String(url).match(/(2160|1440|1080|720|540|480|360)p/i);
  return m ? parseInt(m[1], 10) : 0;
}

function formatQualityBadge(item) {
  if (item.qualityLabel) return item.qualityLabel;
  const h = item.height || guessHeightFromUrl(item.url);
  if (h >= 2160) return "4K 2160P";
  if (h >= 1440) return "2K 1440P";
  if (h >= 1080) return "1080P 高清";
  if (h >= 720) return "720P";
  if (h > 0) return `${h}P`;
  if (item.type === "hls") return "HLS 最高画质";
  if (item.type === "dash") return "DASH 高清";
  return "MP4 视频";
}

function sanitizeFileName(raw, fallbackExt = "mp4") {
  let clean = String(raw || "")
    .replace(/[\\/:*?"<>|\r\n\t]+/g, " ")
    .replace(/\s+/g, " ")
    .trim()
    .slice(0, 100);
  if (!clean) clean = `PikRush_Video_${Date.now()}`;
  if (!/\.[a-z0-9]{2,5}$/i.test(clean)) {
    clean = `${clean}.${fallbackExt}`;
  }
  return clean;
}

function addMediaItem(tabId, item) {
  if (!tabId || tabId < 0 || !item || !item.url) return;
  if (!/^https?:\/\//i.test(item.url)) return;

  const store = getTabStore(tabId);
  const key = normalizeKey(item.url);
  const existing = store.get(key);

  const merged = {
    url: item.url,
    audioUrl: item.audioUrl || existing?.audioUrl || null,
    title: item.title || existing?.title || "",
    type: item.type || existing?.type || "mp4",
    width: Math.max(item.width || 0, existing?.width || 0),
    height: Math.max(item.height || 0, existing?.height || 0),
    bitrate: Math.max(item.bitrate || 0, existing?.bitrate || 0),
    size: Math.max(item.size || 0, existing?.size || 0),
    qualityLabel: item.qualityLabel || existing?.qualityLabel || "",
    referer: item.referer || existing?.referer || "",
    origin: item.origin || existing?.origin || "",
    userAgent: item.userAgent || existing?.userAgent || "",
    sourceTag: item.sourceTag || existing?.sourceTag || "network",
    timestamp: Date.now(),
  };
  merged.badge = formatQualityBadge(merged);
  merged.score = qualityScore(merged);

  store.set(key, merged);

  // Cap per tab at 60 highest-score entries
  if (store.size > 60) {
    const sorted = Array.from(store.entries()).sort((a, b) => b[1].score - a[1].score);
    store.clear();
    for (const [k, v] of sorted.slice(0, 50)) {
      store.set(k, v);
    }
  }

  updateTabBadge(tabId);
  notifyTabMedia(tabId);
}

function getSortedTabMedia(tabId) {
  const store = tabMedia.get(tabId);
  if (!store) return [];
  return Array.from(store.values()).sort((a, b) => {
    if (b.score !== a.score) return b.score - a.score;
    return b.timestamp - a.timestamp;
  });
}

function updateTabBadge(tabId) {
  const count = tabMedia.get(tabId)?.size || 0;
  chrome.action.setBadgeText({ tabId, text: count > 0 ? String(Math.min(count, 99)) : "" }).catch(() => {});
  chrome.action.setBadgeBackgroundColor({ tabId, color: "#D4AF37" }).catch(() => {});
  chrome.action.setBadgeTextColor?.({ tabId, color: "#110E05" }).catch?.(() => {});
}

let notifyTimers = new Map();
function notifyTabMedia(tabId) {
  if (notifyTimers.has(tabId)) return;
  notifyTimers.set(
    tabId,
    setTimeout(() => {
      notifyTimers.delete(tabId);
      const list = getSortedTabMedia(tabId);
      chrome.tabs.sendMessage(tabId, { type: "TAB_MEDIA_UPDATED", items: list }).catch(() => {});
    }, 300)
  );
}

// Parse HLS Master playlist to extract exact highest resolution variant!
async function inspectHlsMaster(tabId, m3u8Url, headers) {
  try {
    const resp = await fetch(m3u8Url, {
      credentials: "include",
      headers: headers.referer ? { Referer: headers.referer } : undefined,
    });
    if (!resp.ok) return;
    const text = await resp.text();
    if (!text.includes("#EXT-X-STREAM-INF")) return;

    const lines = text.split(/\r?\n/);
    for (let i = 0; i < lines.length; i++) {
      const line = lines[i].trim();
      if (!line.startsWith("#EXT-X-STREAM-INF:")) continue;
      const bwMatch = line.match(/BANDWIDTH=(\d+)/i);
      const resMatch = line.match(/RESOLUTION=(\d+)x(\d+)/i);
      const width = resMatch ? parseInt(resMatch[1], 10) : 0;
      const height = resMatch ? parseInt(resMatch[2], 10) : 0;
      const bitrate = bwMatch ? parseInt(bwMatch[1], 10) : 0;

      for (let j = i + 1; j < lines.length; j++) {
        const uri = lines[j].trim();
        if (!uri || uri.startsWith("#")) continue;
        try {
          const resolved = new URL(uri, m3u8Url).href;
          addMediaItem(tabId, {
            url: resolved,
            type: "hls",
            width,
            height,
            bitrate,
            qualityLabel: height >= 2160 ? "4K HLS" : height > 0 ? `${height}P HLS` : "HLS 流",
            referer: headers.referer,
            origin: headers.origin,
            userAgent: headers.userAgent,
            sourceTag: "hls-variant",
          });
        } catch {
          // ignore invalid relative URL
        }
        break;
      }
    }
  } catch {
    // CORS or network error; keep master m3u8 url which PikRush Rust engine also auto-selects highest res for
  }
}

// Capture outgoing request headers so we know exact Referer/Origin/UA for each media request
chrome.webRequest.onBeforeSendHeaders.addListener(
  (details) => {
    if (details.tabId < 0) return;
    const h = {};
    for (const hdr of details.requestHeaders || []) {
      const name = hdr.name.toLowerCase();
      if (name === "referer") h.referer = hdr.value;
      else if (name === "origin") h.origin = hdr.value;
      else if (name === "user-agent") h.userAgent = hdr.value;
    }
    reqHeadersCache.set(details.requestId, h);
    if (reqHeadersCache.size > 400) {
      const firstKey = reqHeadersCache.keys().next().value;
      reqHeadersCache.delete(firstKey);
    }
  },
  { urls: ["http://*/*", "https://*/*"] },
  ["requestHeaders", "extraHeaders"]
);

// Sniff video / HLS / media responses across all tabs
chrome.webRequest.onHeadersReceived.addListener(
  (details) => {
    if (details.tabId < 0) return;
    if (details.statusCode < 200 || details.statusCode >= 300) return;

    const url = details.url;
    if (url.startsWith("http://127.0.0.1")) return;

    const reqHdrs = reqHeadersCache.get(details.requestId) || {};
    reqHeadersCache.delete(details.requestId);

    let contentType = "";
    let contentLength = 0;
    let contentRangeTotal = 0;

    for (const hdr of details.responseHeaders || []) {
      const name = hdr.name.toLowerCase();
      if (name === "content-type") contentType = (hdr.value || "").toLowerCase();
      else if (name === "content-length") contentLength = parseInt(hdr.value || "0", 10) || 0;
      else if (name === "content-range") {
        const m = String(hdr.value || "").match(/\/(\d+)$/);
        if (m) contentRangeTotal = parseInt(m[1], 10) || 0;
      }
    }

    const totalSize = Math.max(contentLength, contentRangeTotal);
    const isHls =
      contentType.includes("mpegurl") ||
      /\.m3u8(\?|$|#)/i.test(url);
    const isVideoMime =
      contentType.startsWith("video/") && !contentType.includes("mp2t");
    const isMediaUrl = MEDIA_URL_RE.test(url) && !IGNORE_URL_RE.test(url);

    if (!isHls && !isVideoMime && !isMediaUrl) return;

    // Ignore tiny non-HLS clips (< 150 KB, usually ad trackers or thumbnails)
    if (!isHls && totalSize > 0 && totalSize < 150 * 1024) return;

    // Skip single chunk range requests of raw .m4s segments unless from known player hook
    if (!isHls && /\.m4s(\?|$)/i.test(url)) return;

    const type = isHls ? "hls" : url.toLowerCase().includes(".webm") ? "webm" : "mp4";
    addMediaItem(details.tabId, {
      url,
      type,
      size: totalSize,
      referer: reqHdrs.referer || details.initiator || "",
      origin: reqHdrs.origin || "",
      userAgent: reqHdrs.userAgent || "",
      sourceTag: "network",
    });

    if (isHls) {
      inspectHlsMaster(details.tabId, url, reqHdrs);
    }
  },
  { urls: ["http://*/*", "https://*/*"] },
  ["responseHeaders"]
);

// Clean up tab cache on navigation / close
chrome.tabs.onRemoved.addListener((tabId) => {
  tabMedia.delete(tabId);
});

chrome.tabs.onUpdated.addListener((tabId, changeInfo) => {
  if (changeInfo.status === "loading" && changeInfo.url) {
    tabMedia.delete(tabId);
    updateTabBadge(tabId);
  }
});

// Build Cookie header for a URL using chrome.cookies so authenticated/Douyin/Bilibili downloads never 403
async function getCookieHeaderForUrl(targetUrl, refererUrl) {
  const cookieMap = new Map();
  const urlsToCheck = [targetUrl];
  if (refererUrl && /^https?:\/\//i.test(refererUrl)) {
    urlsToCheck.push(refererUrl);
  }
  for (const u of urlsToCheck) {
    try {
      const list = await chrome.cookies.getAll({ url: u });
      for (const c of list) {
        cookieMap.set(c.name, c.value);
      }
    } catch {
      // ignore
    }
  }
  if (cookieMap.size === 0) return "";
  return Array.from(cookieMap.entries())
    .map(([k, v]) => `${k}=${v}`)
    .join("; ");
}

async function pingBridge(bridgeUrl) {
  try {
    const ctrl = new AbortController();
    const timer = setTimeout(() => ctrl.abort(), 900);
    const resp = await fetch(`${bridgeUrl.replace(/\/$/, "")}/api/ping`, {
      signal: ctrl.signal,
    });
    clearTimeout(timer);
    if (!resp.ok) return { online: false };
    const data = await resp.json();
    return { online: true, ...data };
  } catch {
    return { online: false };
  }
}

async function sendToPikRush({ url, audioUrl, fileName, referer, origin, userAgent, focusWindow }) {
  const settings = await getSettings();
  const bridge = settings.bridgeUrl.replace(/\/$/, "");

  const headers = {};
  if (referer) headers["Referer"] = referer;
  if (origin) headers["Origin"] = origin;
  if (userAgent) headers["User-Agent"] = userAgent;
  else headers["User-Agent"] = navigator.userAgent;

  if (/^https?:\/\//i.test(url)) {
    const cookie = await getCookieHeaderForUrl(url, referer);
    if (cookie) headers["Cookie"] = cookie;
  }

  const payload = {
    source: url,
    file_name: fileName || undefined,
    start_immediately: true,
    headers: Object.keys(headers).length > 0 ? headers : undefined,
    audio_url: audioUrl || undefined,
    focus_window: typeof focusWindow === "boolean" ? focusWindow : settings.focusWindowOnSend,
  };

  const resp = await fetch(`${bridge}/api/tasks`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(payload),
  });

  if (!resp.ok) {
    const text = await resp.text();
    throw new Error(text || `HTTP ${resp.status}`);
  }
  return resp.json();
}

// Auto-intercept browser file downloads and hand off to PikRush 16-thread desktop engine!
chrome.downloads.onCreated.addListener(async (downloadItem) => {
  try {
    const url = downloadItem.finalUrl || downloadItem.url;
    if (!url || !/^https?:\/\//i.test(url)) return;
    if (bypassedUrls.has(url)) {
      bypassedUrls.delete(url);
      return;
    }

    const settings = await getSettings();
    if (!settings.autoInterceptDownloads) return;

    // Determine whether this download qualifies for interception
    const minBytes = (settings.minInterceptSizeMB || 3) * 1024 * 1024;
    const extMatch = (downloadItem.filename || url).match(/\.([a-z0-9]{2,8})(?:\?|$)/i);
    const ext = extMatch ? extMatch[1].toLowerCase() : "";
    const qualifiesBySize = downloadItem.totalBytes > 0 && downloadItem.totalBytes >= minBytes;
    const qualifiesByExt = FILE_EXT_INTERCEPT.has(ext);

    if (!qualifiesBySize && !qualifiesByExt) return;

    const status = await pingBridge(settings.bridgeUrl);
    if (!status.online) return; // PikRush desktop is not running -> let Chrome download normally

    // Cancel Chrome's download and send to PikRush with full Referer + Cookie + UA!
    await chrome.downloads.cancel(downloadItem.id);
    chrome.downloads.erase({ id: downloadItem.id }).catch(() => {});

    let fileName = "";
    if (downloadItem.filename) {
      const parts = downloadItem.filename.replace(/\\/g, "/").split("/");
      fileName = parts[parts.length - 1] || "";
    }

    await sendToPikRush({
      url,
      fileName: fileName || undefined,
      referer: downloadItem.referrer || "",
      focusWindow: true,
    });
  } catch (err) {
    console.warn("[PikRush] auto-intercept fallback:", err);
  }
});

// Right-click Context Menu
chrome.runtime.onInstalled.addListener(() => {
  chrome.contextMenus.removeAll(() => {
    chrome.contextMenus.create({
      id: "pikrush-download-link",
      title: "使用 PikRush 高速下载",
      contexts: ["link", "video", "audio"],
    });
  });
});

chrome.contextMenus.onClicked.addListener(async (info, tab) => {
  if (info.menuItemId !== "pikrush-download-link") return;
  const targetUrl = info.linkUrl || info.srcUrl;
  if (!targetUrl) return;
  try {
    await sendToPikRush({
      url: targetUrl,
      referer: info.pageUrl || tab?.url || "",
      focusWindow: true,
    });
  } catch (err) {
    console.error("[PikRush] context menu send failed:", err);
  }
});

// Message bus for content scripts & popup
chrome.runtime.onMessage.addListener((msg, sender, sendResponse) => {
  (async () => {
    try {
      if (msg.type === "REPORT_PAGE_MEDIA") {
        const tabId = sender.tab?.id;
        if (tabId && Array.isArray(msg.items)) {
          for (const item of msg.items) {
            addMediaItem(tabId, {
              ...item,
              referer: item.referer || sender.tab?.url || "",
            });
          }
        }
        sendResponse({ ok: true, count: tabId ? tabMedia.get(tabId)?.size || 0 : 0 });
        return;
      }

      if (msg.type === "GET_TAB_MEDIA") {
        const tabId = msg.tabId ?? sender.tab?.id;
        sendResponse({ ok: true, items: getSortedTabMedia(tabId) });
        return;
      }

      if (msg.type === "SEND_TO_PIKRUSH") {
        const fileName = msg.fileName
          ? sanitizeFileName(msg.fileName, msg.ext || "mp4")
          : undefined;
        const result = await sendToPikRush({
          url: msg.url,
          audioUrl: msg.audioUrl,
          fileName,
          referer: msg.referer || sender.tab?.url || "",
          origin: msg.origin || "",
          userAgent: msg.userAgent || "",
          focusWindow: msg.focusWindow,
        });
        sendResponse({ ok: true, result });
        return;
      }

      if (msg.type === "FALLBACK_BROWSER_DOWNLOAD") {
        bypassedUrls.add(msg.url);
        await chrome.downloads.download({
          url: msg.url,
          filename: msg.fileName ? sanitizeFileName(msg.fileName) : undefined,
        });
        sendResponse({ ok: true });
        return;
      }

      if (msg.type === "CHECK_BRIDGE") {
        const settings = await getSettings();
        const status = await pingBridge(settings.bridgeUrl);
        sendResponse(status);
        return;
      }

      if (msg.type === "GET_SETTINGS") {
        sendResponse(await getSettings());
        return;
      }

      if (msg.type === "SAVE_SETTINGS") {
        sendResponse(await saveSettings(msg.settings || {}));
        return;
      }

      if (msg.type === "CLEAR_TAB_MEDIA") {
        if (msg.tabId) {
          tabMedia.delete(msg.tabId);
          updateTabBadge(msg.tabId);
        }
        sendResponse({ ok: true });
        return;
      }

      sendResponse({ ok: false, error: "unknown message" });
    } catch (err) {
      sendResponse({ ok: false, error: err instanceof Error ? err.message : String(err) });
    }
  })();
  return true;
});
