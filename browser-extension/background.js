// PikRush Background Service Worker v0.7.1 (MV3)
// - Laser-focused active-video media sniffer (frameId + active streaming segment correlation + URL deduplication)
// - Filters ad / hover-preview / tiny noise videos so ONLY the video currently playing is prioritized
// - Cross-frame active video aggregation (works seamlessly even when <video> lives inside an <iframe>!)
// - Smart cross-origin header hygiene + universal post-JS & post-302-redirect interception via onDeterminingFilename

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

const CLOUD_DIRECT_DOWNLOAD_RE =
  /(?:^https?:\/\/[^/]*(?:\.webgetstore\.com\/|objects\.githubusercontent\.com\/|github\.com\/[^/]+\/[^/]+\/releases\/download\/|\.nvidia\.(?:cn|com)\/.*driverdownloads\/confirmation\.php))|(?:[?&](?:fn|attname|filename)=[^&]+\.[a-z0-9]{2,6}(?:&|$))|(?:response-content-disposition=attachment)/i;

const MEDIA_URL_RE = /\.(m3u8|mp4|webm|flv|mpd|mov|mkv|m4v)(\?|$|#)/i;
const SEGMENT_URL_RE = /\.(ts|m4s|m4a|cmfv|cmfa)(\?|$|#)/i;
const IGNORE_URL_RE = /\.(ts|m4s|jpg|jpeg|png|gif|webp|svg|css|js|woff2?|ico|vtt|srt)(\?|$)/i;
const AD_OR_PREVIEW_URL_RE =
  /(?:doubleclick\.net|googlesyndication\.com|googleadservices\.com|imasdk\.googleapis\.com|adservice\.|\/(?:ads?|advert|preroll|midroll|vast|vpaid|storyboard|thumb|preview_clip)[/_.-])/i;

const tabMedia = new Map();
const tabActiveFrames = new Map(); // tabId -> Map<frameId, activeFrameReport>
const reqHeadersCache = new Map();
const bypassedUrls = new Set();
const handledDownloadIds = new Set();

let cachedSettings = null;

chrome.storage.onChanged.addListener((changes, areaName) => {
  if (areaName === "local" && changes.pikrushSettings) {
    cachedSettings = {
      ...DEFAULT_SETTINGS,
      ...(changes.pikrushSettings.newValue || {}),
    };
  }
});

async function getSettings() {
  if (cachedSettings) return cachedSettings;
  const stored = await chrome.storage.local.get("pikrushSettings");
  cachedSettings = { ...DEFAULT_SETTINGS, ...(stored.pikrushSettings || {}) };
  return cachedSettings;
}

async function saveSettings(next) {
  const merged = { ...(await getSettings()), ...next };
  cachedSettings = merged;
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

function urlBasePath(raw) {
  try {
    const u = new URL(raw);
    return `${u.origin}${u.pathname}`;
  } catch {
    return String(raw || "").split("?")[0].split("#")[0];
  }
}

function urlDirPrefix(raw) {
  const base = urlBasePath(raw);
  const idx = base.lastIndexOf("/");
  return idx > 8 ? base.slice(0, idx + 1) : base;
}

function normalizeKey(url, videoId, quality) {
  try {
    const u = new URL(url);
    for (const p of ["range", "rbuf", "rn", "r", "ts", "_", "t"]) {
      u.searchParams.delete(p);
    }
    return `${videoId || ""}|${quality || ""}|${u.origin}${u.pathname}${u.search ? u.search.slice(0, 96) : ""}`;
  } catch {
    return `${videoId || ""}|${quality || ""}|${url.slice(0, 160)}`;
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

function sanitizeFileName(raw, fallbackExt = "") {
  let clean = String(raw || "")
    .replace(/[\\/:*?"<>|\r\n\t]+/g, " ")
    .replace(/\s+/g, " ")
    .trim()
    .slice(0, 120);
  if (!clean) clean = `PikRush_File_${Date.now()}`;
  if (fallbackExt && !/\.[a-z0-9]{2,6}$/i.test(clean)) {
    clean = `${clean}.${fallbackExt}`;
  }
  return clean;
}

function addMediaItem(tabId, item) {
  if (!tabId || tabId < 0 || !item || !item.url) return;
  if (!/^https?:\/\//i.test(item.url)) return;
  if (!item.isYoutube && AD_OR_PREVIEW_URL_RE.test(item.url)) return;

  const store = getTabStore(tabId);
  const incomingBase = urlBasePath(item.url);
  const now = Date.now();

  // Deduplicate raw untagged network capture against structured page_hook entries with the same URL path!
  if (!item.videoId && !item.isYoutube) {
    for (const [k, v] of store.entries()) {
      if (v.videoId && urlBasePath(v.url) === incomingBase) {
        v.size = Math.max(v.size || 0, item.size || 0);
        if (typeof item.frameId === "number" && v.frameId == null) v.frameId = item.frameId;
        if (item.lastActiveAt) {
          v.lastActiveAt = Math.max(v.lastActiveAt || 0, item.lastActiveAt);
          v.activeHits = (v.activeHits || 0) + (item.activeHits || 1);
        }
        v.score = qualityScore(v);
        store.set(k, v);
        notifyTabMedia(tabId);
        return;
      }
    }
  } else if (item.videoId && !item.isYoutube) {
    // If structured item arrives after raw network capture, absorb its size/activity and remove the raw duplicate
    for (const [k, v] of store.entries()) {
      if (!v.videoId && urlBasePath(v.url) === incomingBase) {
        item.size = Math.max(item.size || 0, v.size || 0);
        item.lastActiveAt = Math.max(item.lastActiveAt || 0, v.lastActiveAt || 0);
        item.activeHits = (item.activeHits || 0) + (v.activeHits || 0);
        if (item.frameId == null && typeof v.frameId === "number") item.frameId = v.frameId;
        store.delete(k);
      }
    }
  }

  const key = normalizeKey(item.url, item.videoId, item.quality);
  const existing = store.get(key);

  const merged = {
    url: item.url,
    audioUrl: item.audioUrl || existing?.audioUrl || null,
    masterUrl: item.masterUrl || existing?.masterUrl || "",
    quality: item.quality || existing?.quality || "",
    qualityRank: item.qualityRank || existing?.qualityRank || 0,
    isYoutube: Boolean(item.isYoutube || existing?.isYoutube),
    videoId: item.videoId || existing?.videoId || "",
    descText: item.descText || existing?.descText || "",
    durationSec: item.durationSec || existing?.durationSec || 0,
    isDetail: Boolean(item.isDetail || existing?.isDetail),
    isFeedPreload: Boolean(item.isFeedPreload && !item.isDetail && !existing?.isDetail),
    frameId: typeof item.frameId === "number" ? item.frameId : existing?.frameId ?? null,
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
    lastActiveAt: Math.max(item.lastActiveAt || 0, existing?.lastActiveAt || 0),
    activeHits: (existing?.activeHits || 0) + (item.activeHits || 0),
    timestamp: now,
  };
  merged.badge = formatQualityBadge(merged);
  merged.score = qualityScore(merged);

  store.set(key, merged);

  if (store.size > 90) {
    const sorted = Array.from(store.entries()).sort((a, b) => {
      const actDiff = (b[1].lastActiveAt || 0) - (a[1].lastActiveAt || 0);
      if (Math.abs(actDiff) > 5000) return actDiff;
      return b[1].timestamp - a[1].timestamp;
    });
    store.clear();
    for (const [k, v] of sorted.slice(0, 65)) {
      store.set(k, v);
    }
  }

  updateTabBadge(tabId);
  notifyTabMedia(tabId);
}

/**
 * Correlate live media segment fetches (.ts / .m4s / 206 Partial Content) back to the exact
 * HLS playlist or MP4 stream currently being played in that tab/frame!
 */
function markStreamActivity(tabId, frameId, reqUrl) {
  const store = tabMedia.get(tabId);
  if (!store || store.size === 0) return;

  const segBase = urlBasePath(reqUrl);
  const segDir = urlDirPrefix(reqUrl);
  let segOrigin = "";
  try {
    segOrigin = new URL(reqUrl).origin;
  } catch {
    return;
  }

  const now = Date.now();
  let matchedAny = false;

  // Pass 1: exact URL path match (MP4 206 Range streaming) or exact HLS directory prefix match
  for (const v of store.values()) {
    if (v.isYoutube) continue;
    const sameFrame = frameId == null || v.frameId == null || v.frameId === frameId;
    if (!sameFrame) continue;

    const itemBase = urlBasePath(v.url);
    const itemDir = urlDirPrefix(v.url);
    const masterDir = v.masterUrl ? urlDirPrefix(v.masterUrl) : "";

    if (
      itemBase === segBase ||
      (v.type === "hls" &&
        (segDir === itemDir ||
          segBase.startsWith(itemDir) ||
          (masterDir && segBase.startsWith(masterDir))))
    ) {
      v.lastActiveAt = now;
      v.activeHits = (v.activeHits || 0) + 1;
      matchedAny = true;
    }
  }

  // Pass 2: if a CDN serves .ts/.m4s segments from a sibling path on the same origin in the same frame,
  // bump only the most recently seen HLS stream on that exact frame+origin
  if (!matchedAny && SEGMENT_URL_RE.test(reqUrl)) {
    let bestHls = null;
    for (const v of store.values()) {
      if (v.type !== "hls") continue;
      const sameFrame = frameId == null || v.frameId == null || v.frameId === frameId;
      if (!sameFrame) continue;
      try {
        if (new URL(v.url).origin === segOrigin) {
          if (!bestHls || v.timestamp > bestHls.timestamp) bestHls = v;
        }
      } catch {
        // ignore
      }
    }
    if (bestHls) {
      bestHls.lastActiveAt = now;
      bestHls.activeHits = (bestHls.activeHits || 0) + 1;
      // Also bump sibling variants from the same master playlist
      if (bestHls.masterUrl) {
        for (const v of store.values()) {
          if (v.masterUrl === bestHls.masterUrl || v.url === bestHls.masterUrl) {
            v.lastActiveAt = now;
          }
        }
      }
      matchedAny = true;
    }
  }

  if (matchedAny) {
    notifyTabMedia(tabId);
  }
}

function getSortedTabMedia(tabId) {
  const store = tabMedia.get(tabId);
  if (!store) return [];
  return Array.from(store.values()).sort((a, b) => {
    if (b.score !== a.score) return b.score - a.score;
    return (b.lastActiveAt || b.timestamp) - (a.lastActiveAt || a.timestamp);
  });
}

function countDistinctVideos(tabId) {
  const activeWin = getWinningActiveFrame(tabId);
  if (activeWin && activeWin.focused && activeWin.focused.length > 0) {
    return 1;
  }
  const store = tabMedia.get(tabId);
  if (!store || store.size === 0) return 0;
  const groups = new Set();
  for (const v of store.values()) {
    groups.add(v.videoId || v.masterUrl || urlBasePath(v.url));
  }
  return groups.size;
}

function updateTabBadge(tabId) {
  const count = countDistinctVideos(tabId);
  chrome.action.setBadgeText({ tabId, text: count > 0 ? String(Math.min(count, 99)) : "" }).catch(() => {});
  chrome.action.setBadgeBackgroundColor({ tabId, color: "#D4AF37" }).catch(() => {});
  chrome.action.setBadgeTextColor?.({ tabId, color: "#110E05" }).catch?.(() => {});
}

function recordActiveFrameState(tabId, frameId, payload) {
  if (tabId == null || tabId < 0) return;
  if (!tabActiveFrames.has(tabId)) {
    tabActiveFrames.set(tabId, new Map());
  }
  const frameMap = tabActiveFrames.get(tabId);
  if (!payload || !payload.hasVideo) {
    frameMap.delete(frameId);
  } else {
    frameMap.set(frameId, {
      frameId,
      score: Number(payload.score || 0),
      isPlaying: Boolean(payload.isPlaying),
      unmuted: Boolean(payload.unmuted),
      focused: Array.isArray(payload.focused) ? payload.focused : [],
      others: Array.isArray(payload.others) ? payload.others : [],
      updatedAt: Date.now(),
    });
  }
  updateTabBadge(tabId);
}

function getWinningActiveFrame(tabId) {
  const frameMap = tabActiveFrames.get(tabId);
  if (!frameMap || frameMap.size === 0) return null;
  const now = Date.now();
  let winner = null;
  let winnerRank = -1;
  for (const [fid, info] of frameMap.entries()) {
    if (now - info.updatedAt > 45_000) {
      frameMap.delete(fid);
      continue;
    }
    const rank =
      (info.isPlaying && info.unmuted ? 1e9 : info.isPlaying ? 1e8 : 0) +
      (info.focused.length > 0 ? 1e7 : 0) +
      info.score;
    if (rank > winnerRank) {
      winnerRank = rank;
      winner = info;
    }
  }
  return winner;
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

async function inspectHlsMaster(tabId, frameId, m3u8Url, headers, pageUrl) {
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
            masterUrl: m3u8Url,
            type: "hls",
            width,
            height,
            bitrate,
            frameId,
            qualityLabel: height >= 2160 ? "4K HLS" : height > 0 ? `${height}P HLS` : "HLS 流",
            referer: headers.referer,
            origin: headers.origin,
            userAgent: headers.userAgent,
            pageUrl: pageUrl || headers.referer || "",
            sourceTag: "hls-variant",
            lastActiveAt: Date.now(),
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
    if (AD_OR_PREVIEW_URL_RE.test(url)) return;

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

    // Track live segment fetches (.ts / .m4s / video/mp2t) to pinpoint WHICH exact HLS stream is playing!
    if (contentType.includes("mp2t") || SEGMENT_URL_RE.test(url)) {
      markStreamActivity(details.tabId, details.frameId, url);
      return;
    }

    const totalSize = Math.max(contentLength, contentRangeTotal);
    const isHls = contentType.includes("mpegurl") || /\.m3u8(\?|$|#)/i.test(url);
    const isVideoMime = contentType.startsWith("video/") && !contentType.includes("mp2t");
    const isMediaUrl = MEDIA_URL_RE.test(url) && !IGNORE_URL_RE.test(url);

    if (!isHls && !isVideoMime && !isMediaUrl) return;
    // Filter out tiny hover-preview GIF-videos & ads (< 350 KB)
    if (!isHls && totalSize > 0 && totalSize < 350 * 1024) return;
    if (!isHls && /\.m4s(\?|$)/i.test(url)) return;

    const isStreamingRange = details.statusCode === 206 || contentRangeTotal > 0;
    const type = isHls ? "hls" : url.toLowerCase().includes(".webm") ? "webm" : "mp4";
    addMediaItem(details.tabId, {
      url,
      masterUrl: isHls ? url : "",
      type,
      size: totalSize,
      frameId: details.frameId,
      referer: reqHdrs.referer || details.initiator || "",
      origin: reqHdrs.origin || "",
      userAgent: reqHdrs.userAgent || "",
      pageUrl: reqHdrs.referer || "",
      sourceTag: "network",
      lastActiveAt: isStreamingRange || isHls ? Date.now() : 0,
      activeHits: isStreamingRange ? 1 : 0,
    });

    if (isStreamingRange) {
      markStreamActivity(details.tabId, details.frameId, url);
    }

    if (isHls) {
      inspectHlsMaster(details.tabId, details.frameId, url, reqHdrs, reqHdrs.referer || "");
    }
  },
  { urls: ["http://*/*", "https://*/*"] },
  ["responseHeaders"]
);

chrome.tabs.onRemoved.addListener((tabId) => {
  tabMedia.delete(tabId);
  tabActiveFrames.delete(tabId);
});

chrome.tabs.onUpdated.addListener((tabId, changeInfo) => {
  if (changeInfo.status === "loading" && changeInfo.url) {
    tabMedia.delete(tabId);
    tabActiveFrames.delete(tabId);
    updateTabBadge(tabId);
  }
});

// Only read cookies actually matching the target URL (never leak unrelated site cookies onto CDNs!)
async function getCookieHeaderForUrl(targetUrl, refererUrl, isMediaStream) {
  const cookieMap = new Map();
  const urlsToCheck = new Set([targetUrl]);
  if (/(?:youtube\.com|youtu\.be|youtube-nocookie\.com)/i.test(targetUrl)) {
    urlsToCheck.add("https://www.youtube.com/");
    urlsToCheck.add("https://youtube.com/");
  }
  // Only include referer cookies for same-site or protected video streams (e.g., Bilibili/Douyin/YouTube)
  if (isMediaStream && refererUrl && /^https?:\/\//i.test(refererUrl)) {
    urlsToCheck.add(refererUrl);
  } else if (refererUrl && sameRootSite(targetUrl, refererUrl)) {
    urlsToCheck.add(refererUrl);
  }
  const lists = await Promise.all(
    Array.from(urlsToCheck).map((u) => chrome.cookies.getAll({ url: u }).catch(() => []))
  );
  for (const list of lists) {
    for (const c of list) {
      cookieMap.set(c.name, c.value);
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

function extractFileNameFromDownloadItem(downloadItem, url) {
  if (downloadItem?.filename) {
    const parts = String(downloadItem.filename).replace(/\\/g, "/").split("/");
    const base = (parts[parts.length - 1] || "").trim();
    if (base) return base;
  }
  try {
    const u = new URL(url);
    for (const key of ["fn", "attname", "filename"]) {
      const val = u.searchParams.get(key);
      if (val && val.trim()) {
        try {
          return decodeURIComponent(val).trim();
        } catch {
          return val.trim();
        }
      }
    }
  } catch {
    // ignore
  }
  return "";
}

async function sendToPikRush({
  url,
  audioUrl,
  quality,
  fileName,
  fileSize,
  referer,
  origin,
  userAgent,
  isMediaStream,
  focusWindow,
  promptConfirm = false,
  timeoutMs = 3500,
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
  } else if (
    referer &&
    CLOUD_DIRECT_DOWNLOAD_RE.test(cleanUrl) &&
    !/nvidia\.(?:cn|com)/i.test(cleanUrl)
  ) {
    headers["Referer"] = referer;
  }

  if (/^https?:\/\//i.test(cleanUrl)) {
    const cookie = await getCookieHeaderForUrl(cleanUrl, referer, Boolean(isMediaStream));
    if (cookie) headers["Cookie"] = cookie;
  }

  const payload = {
    source: cleanUrl,
    file_name: fileName || undefined,
    file_size: fileSize && fileSize > 0 ? fileSize : undefined,
    start_immediately: true,
    headers: Object.keys(headers).length > 0 ? headers : undefined,
    audio_url: audioUrl || undefined,
    quality: quality || undefined,
    focus_window:
      Boolean(promptConfirm) ||
      (typeof focusWindow === "boolean" ? focusWindow : settings.focusWindowOnSend),
    prompt_confirm: Boolean(promptConfirm),
  };

  const ctrl = new AbortController();
  const timer = setTimeout(() => ctrl.abort(), timeoutMs);
  let resp;
  try {
    resp = await fetch(`${bridge}/api/tasks`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(payload),
      signal: ctrl.signal,
    });
  } finally {
    clearTimeout(timer);
  }

  if (!resp.ok) {
    const text = await resp.text();
    throw new Error(text || `HTTP ${resp.status}`);
  }
  return resp.json();
}

async function prewarmYouTube({ url, quality, referer }) {
  try {
    const settings = await getSettings();
    const bridge = settings.bridgeUrl.replace(/\/$/, "");
    const headers = {
      "User-Agent": navigator.userAgent,
    };
    if (referer) headers["Referer"] = referer;
    const cookie = await getCookieHeaderForUrl(url, referer, true);
    if (cookie) headers["Cookie"] = cookie;

    const ctrl = new AbortController();
    const timer = setTimeout(() => ctrl.abort(), 2000);
    try {
      await fetch(`${bridge}/api/yt-prewarm`, {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({
          url,
          quality: quality || "best",
          headers,
        }),
        signal: ctrl.signal,
      });
    } finally {
      clearTimeout(timer);
    }
    return { ok: true };
  } catch {
    return { ok: false };
  }
}

async function closeDanglingRedirectTabs() {
  try {
    const tabs = await chrome.tabs.query({});
    for (const tab of tabs) {
      if (!tab.id || !tab.url) continue;
      if (
        /^https?:\/\/[^/]*(?:\.lanrar\.com\/file\/|lanzou[a-z0-9]*\.com\/file\/|\.woozooo\.com\/file\/)/i.test(
          tab.url
        )
      ) {
        chrome.tabs.remove(tab.id).catch(() => {});
      }
    }
  } catch {
    // ignore
  }
}

// Universal post-JS & post-302-redirect download interceptor (100% IDM/MDM architecture!):
// Fires AFTER Chrome/Edge executes any HTML/JS jump (e.g. Lanzou's 2.65 KB developer4.lanrar.com/file/?...)
// and follows 302 redirects to the REAL binary CDN URL (e.g. exe2.webgetstore.com/...exe?fn=..., 45.4 MB)!
chrome.downloads.onDeterminingFilename.addListener((downloadItem, suggest) => {
  let suggested = false;
  const safeSuggest = () => {
    if (!suggested) {
      suggested = true;
      try {
        suggest();
      } catch {
        // ignore if already finalized
      }
    }
  };

  if (handledDownloadIds.has(downloadItem.id)) {
    safeSuggest();
    return false;
  }

  const url = downloadItem.finalUrl || downloadItem.url;
  if (!url || !/^https?:\/\//i.test(url)) {
    safeSuggest();
    return false;
  }
  if (bypassedUrls.has(url)) {
    bypassedUrls.delete(url);
    safeSuggest();
    return false;
  }

  // Never intercept HTML web pages as binary downloads
  const mime = String(downloadItem.mime || "").toLowerCase();
  if (mime.startsWith("text/html") || mime.startsWith("application/xhtml")) {
    safeSuggest();
    return false;
  }

  handledDownloadIds.add(downloadItem.id);
  setTimeout(() => handledDownloadIds.delete(downloadItem.id), 60_000);

  (async () => {
    try {
      const settings = await getSettings();
      if (!settings.autoInterceptDownloads) {
        safeSuggest();
        return;
      }

      const minBytes = (settings.minInterceptSizeMB || 3) * 1024 * 1024;
      const candidateName = extractFileNameFromDownloadItem(downloadItem, url);
      const extMatch = (candidateName || downloadItem.filename || url).match(
        /\.([a-z0-9]{2,8})(?:\?|$)/i
      );
      const ext = extMatch ? extMatch[1].toLowerCase() : "";
      const sizeBytes = Math.max(downloadItem.fileSize || 0, downloadItem.totalBytes || 0);
      const qualifiesBySize = sizeBytes > 0 && sizeBytes >= minBytes;
      const qualifiesByExt = FILE_EXT_INTERCEPT.has(ext);
      const qualifiesByCloud = CLOUD_DIRECT_DOWNLOAD_RE.test(url);

      if (!qualifiesBySize && !qualifiesByExt && !qualifiesByCloud) {
        safeSuggest();
        return;
      }

      // Send real post-redirect CDN URL + file size to PikRush first; if PikRush is closed, let browser continue!
      await sendToPikRush({
        url,
        fileName: candidateName || undefined,
        fileSize: sizeBytes > 0 ? sizeBytes : undefined,
        referer: downloadItem.referrer || "",
        isMediaStream: false,
        focusWindow: true,
        promptConfirm: true,
        timeoutMs: 1800,
      });

      await chrome.downloads.cancel(downloadItem.id).catch(() => {});
      chrome.downloads.erase({ id: downloadItem.id }).catch(() => {});
      safeSuggest();
      closeDanglingRedirectTabs();
    } catch (err) {
      console.warn("[PikRush] onDeterminingFilename fallback to browser:", err);
      safeSuggest();
    }
  })();

  return true;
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
  const isMedia = info.mediaType === "video" || info.mediaType === "audio";
  try {
    await sendToPikRush({
      url: targetUrl,
      referer: info.pageUrl || tab?.url || "",
      isMediaStream: isMedia,
      focusWindow: true,
      promptConfirm: !isMedia && !/^magnet:\?|^thunder:\/\//i.test(targetUrl),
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
        const frameId = typeof sender.frameId === "number" ? sender.frameId : 0;
        if (tabId && Array.isArray(msg.items)) {
          for (const item of msg.items) {
            addMediaItem(tabId, {
              ...item,
              frameId,
              referer: item.referer || sender.tab?.url || "",
            });
          }
        }
        sendResponse({ ok: true, count: tabId ? tabMedia.get(tabId)?.size || 0 : 0 });
        return;
      }

      if (msg.type === "REPORT_ACTIVE_VIDEO_STATE") {
        const tabId = sender.tab?.id;
        const frameId = typeof sender.frameId === "number" ? sender.frameId : 0;
        if (tabId) {
          recordActiveFrameState(tabId, frameId, msg.state);
        }
        sendResponse({ ok: true });
        return;
      }

      if (msg.type === "GET_MY_FRAME_ID") {
        sendResponse({ ok: true, frameId: typeof sender.frameId === "number" ? sender.frameId : 0 });
        return;
      }

      if (msg.type === "GET_ACTIVE_VIDEO_STATE") {
        const tabId = msg.tabId ?? sender.tab?.id;
        if (!tabId) {
          sendResponse({ ok: true, focused: [], others: [], locked: false });
          return;
        }
        const winner = getWinningActiveFrame(tabId);
        const targetFrameId = winner ? winner.frameId : 0;
        // Ask the winning frame (supports cross-origin video iframes!) for a fresh real-time split
        try {
          const live = await chrome.tabs.sendMessage(
            tabId,
            { type: "GET_ACTIVE_VIDEO_MEDIA" },
            { frameId: targetFrameId }
          );
          if (live?.ok) {
            sendResponse({
              ok: true,
              focused: Array.isArray(live.focused) ? live.focused : [],
              others: Array.isArray(live.others) ? live.others : [],
              locked: Boolean(live.focused && live.focused.length > 0),
              activeFrameId: targetFrameId,
            });
            return;
          }
        } catch {
          // fall back to cached winning frame report or raw tab media
        }
        if (winner && (winner.focused.length > 0 || winner.others.length > 0)) {
          sendResponse({
            ok: true,
            focused: winner.focused,
            others: winner.others,
            locked: winner.focused.length > 0,
            activeFrameId: winner.frameId,
          });
          return;
        }
        sendResponse({
          ok: true,
          focused: [],
          others: getSortedTabMedia(tabId),
          locked: false,
          activeFrameId: 0,
        });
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
          tabActiveFrames.delete(tabId);
          updateTabBadge(tabId);
        }
        sendResponse({ ok: true });
        return;
      }

      if (msg.type === "GET_TAB_MEDIA") {
        const tabId = msg.tabId ?? sender.tab?.id;
        sendResponse({
          ok: true,
          items: getSortedTabMedia(tabId),
          frameId: typeof sender.frameId === "number" ? sender.frameId : 0,
        });
        return;
      }

      if (msg.type === "SEND_TO_PIKRUSH") {
        const fallbackExt = msg.ext || (msg.isMediaStream ? "mp4" : "");
        const fileName = msg.fileName
          ? sanitizeFileName(msg.fileName, fallbackExt)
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
          promptConfirm: Boolean(msg.promptConfirm),
        });
        sendResponse({ ok: true, result });
        return;
      }

      if (msg.type === "PREWARM_YOUTUBE" && msg.url) {
        const result = await prewarmYouTube({
          url: msg.url,
          quality: msg.quality,
          referer: msg.referer || sender.tab?.url || "",
        });
        sendResponse(result);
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
