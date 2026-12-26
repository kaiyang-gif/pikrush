// PikRush Background Service Worker v0.6.0 (MV3)
// - Active-video-aware media sniffer (preserves videoId / descText / durationSec / pageUrl)
// - Smart cross-origin header hygiene (prevents leaking page Cookies/Origin onto CDN downloads like NVIDIA -> zero 403!)
// - Automatic NVIDIA confirmation.php unwrapping + browser download interception to PikRush (127.0.0.1:16889)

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

const tabMedia = new Map();
const reqHeadersCache = new Map();
const bypassedUrls = new Set();

async function getSettings() {
  const stored = await chrome.storage.local.get("pikrushSettings");
  return { ...DEFAULT_SETTINGS, ...(stored.pikrushSettings || {}) };
}

async function saveSettings(next) {
  const merged = { ...(await getSettings()), ...next };
  await chrome.storage.local.set({ pikrushSettings: merged });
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

function normalizeSpecialUrl(raw) {
  try {
    const u = new URL(raw);
    const host = u.hostname.toLowerCase();
    if (
      (host.endsWith(".nvidia.cn") || host.endsWith(".nvidia.com")) &&
      u.pathname.toLowerCase().includes("driverdownloads/confirmation.php")
    ) {
      const inner = u.searchParams.get("url");
      if (inner) {
        if (/^https?:\/\//i.test(inner)) return inner;
        const p = inner.startsWith("/") ? inner : `/${inner}`;
        const cdn = host.endsWith(".nvidia.cn") ? "cn.download.nvidia.com" : "us.download.nvidia.com";
        return `https://${cdn}${p}`;
      }
    }
  } catch {
    // ignore
  }
  return raw;
}

function sameRootSite(urlA, urlB) {
  try {
    const a = new URL(urlA).hostname.toLowerCase().split(".").slice(-2).join(".");
    const b = new URL(urlB).hostname.toLowerCase().split(".").slice(-2).join(".");
    return a && b && a === b;
  } catch {
    return false;
  }
}

function normalizeKey(url, videoId, quality) {
  try {
    const u = new URL(url);
    u.searchParams.delete("range");
    u.searchParams.delete("rbuf");
    return `${videoId || ""}|${quality || ""}|${u.origin}${u.pathname}${u.search ? u.search.slice(0, 120) : ""}`;
  } catch {
    return `${videoId || ""}|${quality || ""}|${url.slice(0, 180)}`;
  }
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

function qualityScore(item) {
  if (item.isYoutube || item.type === "youtube") {
    const rankMap = {
      best: 9000,
      "2160p": 8500,
      "1440p": 8000,
      "1080p": 7500,
      "720p": 7000,
      audio: 6500,
    };
    const rank = item.qualityRank || rankMap[item.quality || "best"] || 7000;
    return rank * 1e12;
  }
  const pixels = (item.width || 0) * (item.height || 0);
  const height = item.height || guessHeightFromLabel(item.qualityLabel) || guessHeightFromUrl(item.url);
  const bitrate = item.bitrate || 0;
  const size = item.size || 0;
  const isMasterHls = item.type === "hls" ? 1 : 0;
  return height * 1e11 + pixels * 1e3 + bitrate * 10 + Math.min(size, 1e10) / 100 + isMasterHls * 5e10;
}

function formatQualityBadge(item) {
  if (item.qualityLabel) return item.qualityLabel;
  if (item.isYoutube || item.type === "youtube") return "YouTube 最高画质";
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
  const key = normalizeKey(item.url, item.videoId, item.quality);
  const existing = store.get(key);

  const merged = {
    url: item.url,
    audioUrl: item.audioUrl || existing?.audioUrl || null,
    quality: item.quality || existing?.quality || "",
    qualityRank: item.qualityRank || existing?.qualityRank || 0,
    isYoutube: Boolean(item.isYoutube || existing?.isYoutube),
    videoId: item.videoId || existing?.videoId || "",
    descText: item.descText || existing?.descText || "",
    durationSec: item.durationSec || existing?.durationSec || 0,
    isDetail: Boolean(item.isDetail || existing?.isDetail),
    pageUrl: item.pageUrl || existing?.pageUrl || "",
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

  if (store.size > 100) {
    const sorted = Array.from(store.entries()).sort((a, b) => b[1].timestamp - a[1].timestamp);
    store.clear();
    for (const [k, v] of sorted.slice(0, 75)) {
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
  const store = tabMedia.get(tabId);
  const count = store ? store.size : 0;
  chrome.action.setBadgeText({ tabId, text: count > 0 ? String(Math.min(count, 99)) : "" }).catch(() => {});
  chrome.action.setBadgeBackgroundColor({ tabId, color: "#D4AF37" }).catch(() => {});
  chrome.action.setBadgeTextColor?.({ tabId, color: "#110E05" }).catch?.(() => {});
}

const notifyTimers = new Map();
function notifyTabMedia(tabId) {
  if (notifyTimers.has(tabId)) return;
  notifyTimers.set(
    tabId,
    setTimeout(() => {
      notifyTimers.delete(tabId);
      const list = getSortedTabMedia(tabId);
      chrome.tabs.sendMessage(tabId, { type: "TAB_MEDIA_UPDATED", items: list }).catch(() => {});
    }, 220)
  );
}

async function inspectHlsMaster(tabId, m3u8Url, headers, pageUrl) {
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
            pageUrl: pageUrl || headers.referer || "",
            sourceTag: "hls-variant",
          });
        } catch {
          // ignore
        }
        break;
      }
    }
  } catch {
    // keep master m3u8 fallback
  }
}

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

chrome.webRequest.onHeadersReceived.addListener(
  (details) => {
    if (details.tabId < 0) return;
    if (details.statusCode < 200 || details.statusCode >= 300) return;

    const url = details.url;
    if (url.startsWith("http://127.0.0.1")) return;
    // Skip YouTube SABR/UMP chunked videoplayback URLs (handled cleanly via native yt-dlp engine)
    if (/\.googlevideo\.com\/videoplayback/i.test(url)) return;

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
    const isHls = contentType.includes("mpegurl") || /\.m3u8(\?|$|#)/i.test(url);
    const isVideoMime = contentType.startsWith("video/") && !contentType.includes("mp2t");
    const isMediaUrl = MEDIA_URL_RE.test(url) && !IGNORE_URL_RE.test(url);

    if (!isHls && !isVideoMime && !isMediaUrl) return;
    if (!isHls && totalSize > 0 && totalSize < 150 * 1024) return;
    if (!isHls && /\.m4s(\?|$)/i.test(url)) return;

    const type = isHls ? "hls" : url.toLowerCase().includes(".webm") ? "webm" : "mp4";
    addMediaItem(details.tabId, {
      url,
      type,
      size: totalSize,
      referer: reqHdrs.referer || details.initiator || "",
      origin: reqHdrs.origin || "",
      userAgent: reqHdrs.userAgent || "",
      pageUrl: reqHdrs.referer || "",
      sourceTag: "network",
    });

    if (isHls) {
      inspectHlsMaster(details.tabId, url, reqHdrs, reqHdrs.referer || "");
    }
  },
  { urls: ["http://*/*", "https://*/*"] },
  ["responseHeaders"]
);

chrome.tabs.onRemoved.addListener((tabId) => {
  tabMedia.delete(tabId);
});

chrome.tabs.onUpdated.addListener((tabId, changeInfo) => {
  if (changeInfo.status === "loading" && changeInfo.url) {
    tabMedia.delete(tabId);
    updateTabBadge(tabId);
  }
});

// Only read cookies actually matching the target URL (never leak unrelated site cookies onto CDNs!)
async function getCookieHeaderForUrl(targetUrl, refererUrl, isMediaStream) {
  const cookieMap = new Map();
  const urlsToCheck = [targetUrl];
  // Only include referer cookies for same-site or protected video streams (e.g., Bilibili/Douyin/YouTube)
  if (isMediaStream && refererUrl && /^https?:\/\//i.test(refererUrl)) {
    urlsToCheck.push(refererUrl);
  } else if (refererUrl && sameRootSite(targetUrl, refererUrl)) {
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

async function sendToPikRush({
  url,
  audioUrl,
  quality,
  fileName,
  referer,
  origin,
  userAgent,
  isMediaStream,
  focusWindow,
}) {
  const settings = await getSettings();
  const bridge = settings.bridgeUrl.replace(/\/$/, "");
  const cleanUrl = normalizeSpecialUrl(url);

  const headers = {};
  if (userAgent) headers["User-Agent"] = userAgent;
  else headers["User-Agent"] = navigator.userAgent;

  // Header hygiene: send Referer/Origin/Cookie for video streams or same-site links,
  // avoid sending cross-origin Origin/Cookie onto public CDN binaries like NVIDIA Akamai!
  if (isMediaStream) {
    if (referer) headers["Referer"] = referer;
    if (origin) headers["Origin"] = origin;
  } else if (referer && sameRootSite(cleanUrl, referer)) {
    headers["Referer"] = referer;
  }

  if (/^https?:\/\//i.test(cleanUrl)) {
    const cookie = await getCookieHeaderForUrl(cleanUrl, referer, Boolean(isMediaStream));
    if (cookie) headers["Cookie"] = cookie;
  }

  const payload = {
    source: cleanUrl,
    file_name: fileName || undefined,
    start_immediately: true,
    headers: Object.keys(headers).length > 0 ? headers : undefined,
    audio_url: audioUrl || undefined,
    quality: quality || undefined,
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

    const minBytes = (settings.minInterceptSizeMB || 3) * 1024 * 1024;
    const extMatch = (downloadItem.filename || url).match(/\.([a-z0-9]{2,8})(?:\?|$)/i);
    const ext = extMatch ? extMatch[1].toLowerCase() : "";
    const qualifiesBySize = downloadItem.totalBytes > 0 && downloadItem.totalBytes >= minBytes;
    const qualifiesByExt = FILE_EXT_INTERCEPT.has(ext);

    if (!qualifiesBySize && !qualifiesByExt) return;

    const status = await pingBridge(settings.bridgeUrl);
    if (!status.online) return;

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
      isMediaStream: false,
      focusWindow: true,
    });
  } catch (err) {
    console.warn("[PikRush] auto-intercept fallback:", err);
  }
});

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
      isMediaStream: info.mediaType === "video" || info.mediaType === "audio",
      focusWindow: true,
    });
  } catch (err) {
    console.error("[PikRush] context menu send failed:", err);
  }
});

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

      if (msg.type === "PAGE_ROUTE_CHANGED") {
        const tabId = sender.tab?.id;
        if (tabId && tabMedia.has(tabId)) {
          // Prune stale un-tagged network streams from old route while keeping structured feed catalog (videoId)
          const store = tabMedia.get(tabId);
          for (const [k, v] of store.entries()) {
            if (!v.videoId && v.pageUrl && v.pageUrl !== msg.url) {
              store.delete(k);
            }
          }
          updateTabBadge(tabId);
        }
        sendResponse({ ok: true });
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
          quality: msg.quality,
          fileName,
          referer: msg.referer || sender.tab?.url || "",
          origin: msg.origin || "",
          userAgent: msg.userAgent || "",
          isMediaStream: Boolean(msg.isMediaStream),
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
