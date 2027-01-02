// ==UserScript==
// @name         PikRush 黑金视频嗅探与高速下载助手（免开发者模式）
// @namespace    https://github.com/kaiyang-gif/pikrush
// @version      1.0.1
// @description  无需开启浏览器开发者模式！100% 兼容 YouTube Trusted Types 安全策略，精准锁定当前播放视频最高画质（YouTube 4K/1080P/M4A 抗风控解析、抖音无水印、B站 4K、HLS、MP4），智能屏蔽推荐与广告视频；精准接管真实文件直链与磁力链接。
// @author       PikRush
// @match        *://*/*
// @updateURL    https://raw.githubusercontent.com/kaiyang-gif/pikrush/main/userscript/pikrush-helper.user.js
// @downloadURL  https://raw.githubusercontent.com/kaiyang-gif/pikrush/main/userscript/pikrush-helper.user.js
// @grant        GM_xmlhttpRequest
// @grant        GM_getValue
// @grant        GM_setValue
// @grant        GM_registerMenuCommand
// @grant        GM_cookie
// @grant        unsafeWindow
// @connect      127.0.0.1
// @connect      localhost
// @run-at       document-start
// ==/UserScript==

(function () {
  "use strict";

  const win = typeof unsafeWindow !== "undefined" ? unsafeWindow : window;
  if (win.__PIKRUSH_USERSCRIPT_ACTIVE__) return;
  win.__PIKRUSH_USERSCRIPT_ACTIVE__ = true;

  const IS_TOP_FRAME = (() => {
    try {
      return window.self === window.top;
    } catch {
      return false;
    }
  })();

  const BRIDGE_BASE = "http://127.0.0.1:16889";
  const FILE_EXT_RE =
    /\.(exe|msi|zip|rar|7z|tar|gz|xz|bz2|zst|iso|img|dmg|pkg|deb|rpm|appimage|apk|mp4|mkv|mov|avi|flv|webm|mp3|flac|wav|m4a|pdf|torrent)(\?|$|#)/i;
  // ONLY true direct binary/CDN URLs — NEVER HTML/JS redirect gateways like lanrar.com/file/ or lanzou*/file/!
  const CLOUD_DIRECT_DOWNLOAD_RE =
    /(?:^https?:\/\/[^/]*(?:\.webgetstore\.com\/|objects\.githubusercontent\.com\/|github\.com\/[^/]+\/[^/]+\/releases\/download\/|\.nvidia\.(?:cn|com)\/.*driverdownloads\/confirmation\.php))|(?:[?&](?:fn|attname|filename)=[^&]+\.[a-z0-9]{2,6}(?:&|$))|(?:response-content-disposition=attachment)/i;
  const CLOUD_DOWNLOAD_HOST_RE =
    /(?:^|\.)(?:lanzou[a-z0-9]*\.com|lanrar\.com|woozooo\.com|lanzn\.com|123pan\.(?:com|cn)|ctfile\.com|feijix\.com)$/i;
  const GENERIC_BTN_LABEL_RE =
    /^(?:极速下载|普通下载|备用下载|高速下载|立即下载|直接下载|本地下载|电信下载|联通下载|移动下载|点击下载|免费下载|下载|download|click here)$/i;

  let showFloatingBar = GM_getValue("showFloatingBar", true);
  let interceptLinks = GM_getValue("interceptLinks", true);
  let bridgeOnline = true;
  let lastBridgePingAt = 0;

  const mediaMap = new Map();
  let sortedMedia = [];
  let dismissedVideos = new WeakSet();
  let activeVideo = null;
  let lastInteractedVideo = null;
  let lastInteractedAt = 0;
  let lastHref = location.href;
  let dropdownOpen = false;
  let showOtherVideos = false;
  let hostEl = null;
  let shadow = null;
  let toastHost = null;

  // File-page floating capsule state (Lanzou Cloud, GitHub Releases, software/magnet pages)
  const fileLinksMap = new Map();
  let sortedFileLinks = [];
  let fileBarDismissed = false;
  let fileDropdownOpen = false;
  let fileHostEl = null;
  let fileShadow = null;

  const SHADOW_CSS = `
    * { box-sizing: border-box; }
    .capsule {
      display: inline-flex; align-items: center; height: 32px;
      background: rgba(12, 12, 15, 0.93); backdrop-filter: blur(10px);
      border: 1px solid rgba(212, 175, 55, 0.58); border-radius: 8px;
      box-shadow: 0 6px 22px rgba(0,0,0,0.58), 0 0 0 1px rgba(212,175,55,0.14);
      overflow: hidden; color: #f5f0e6; user-select: none;
    }
    .btn-main {
      display: inline-flex; align-items: center; gap: 6px; height: 100%;
      padding: 0 11px 0 9px; border: none;
      background: linear-gradient(135deg, #f3da8a 0%, #d4af37 55%, #b0881f 100%);
      color: #120e05; font-size: 12px; font-weight: 700; cursor: pointer; white-space: nowrap;
      max-width: 270px; overflow: hidden; text-overflow: ellipsis;
    }
    .btn-main:hover { filter: brightness(1.08); }
    .btn-icon {
      display: inline-flex; align-items: center; justify-content: center;
      width: 28px; height: 100%; border: none;
      border-left: 1px solid rgba(212,175,55,0.25); background: transparent;
      color: #ebd07c; font-size: 12px; cursor: pointer;
    }
    .btn-icon:hover { background: rgba(212,175,55,0.18); color: #fff; }
    .btn-close:hover { background: rgba(220,53,53,0.85); color: #fff; }
    .dropdown {
      display: none; position: absolute; top: 38px; right: 0; width: 356px;
      max-height: 360px; overflow-y: auto; background: #101014;
      border: 1px solid rgba(212,175,55,0.45); border-radius: 10px;
      box-shadow: 0 16px 40px rgba(0,0,0,0.75); padding: 8px; color: #f5f0e6;
    }
    .dropdown.drop-up {
      top: auto; bottom: 38px;
    }
    .dropdown.open { display: block; }
    .dd-header {
      display: flex; align-items: center; justify-content: space-between;
      padding: 2px 4px 8px; border-bottom: 1px solid rgba(212,175,55,0.18);
      margin-bottom: 6px; font-size: 11.5px; color: #ebd07c; font-weight: 600;
    }
    .dd-empty { font-size: 12px; color: #a8a090; padding: 8px 4px; }
    .dd-item {
      display: flex; align-items: center; justify-content: space-between; gap: 8px;
      padding: 7px 8px; border-radius: 7px; border: 1px solid transparent;
      background: #17171d; margin-bottom: 5px;
    }
    .dd-item:hover { border-color: rgba(212,175,55,0.42); background: #1e1d24; }
    .dd-info { min-width: 0; flex: 1; }
    .dd-badges { display: flex; align-items: center; gap: 5px; margin-bottom: 3px; flex-wrap: wrap; }
    .q-badge {
      font-size: 10.5px; font-weight: 700; padding: 1px 6px; border-radius: 4px;
      background: rgba(212,175,55,0.18); color: #f3da8a;
      border: 1px solid rgba(212,175,55,0.35);
    }
    .q-size { font-size: 10.5px; color: #a8a090; }
    .dd-title {
      font-size: 11.5px; color: #e6dfd1; white-space: nowrap;
      overflow: hidden; text-overflow: ellipsis;
    }
    .dd-dl-btn {
      height: 26px; padding: 0 9px; border-radius: 6px; border: none;
      background: linear-gradient(135deg, #f3da8a, #d4af37); color: #120e05;
      font-size: 11px; font-weight: 700; cursor: pointer; flex-shrink: 0;
    }
    .dd-dl-btn:hover { filter: brightness(1.08); }
    .dd-others-toggle {
      width: 100%; margin-top: 4px; padding: 6px 8px; border-radius: 6px;
      border: 1px dashed rgba(212,175,55,0.28); background: rgba(255,255,255,0.03);
      color: #a8a090; font-size: 11px; cursor: pointer; text-align: center;
    }
    .dd-others-toggle:hover { color: #ebd07c; border-color: rgba(212,175,55,0.5); }
  `;

  // ---------------------------------------------------------------------------
  // 1. Bridge Communication & Header Hygiene (prevents cross-origin CDN 403!)
  // ---------------------------------------------------------------------------
  function sameRootSite(urlA, urlB) {
    try {
      const a = new URL(urlA).hostname.toLowerCase().split(".").slice(-2).join(".");
      const b = new URL(urlB).hostname.toLowerCase().split(".").slice(-2).join(".");
      return a && b && a === b;
    } catch {
      return false;
    }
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

  function bridgeRequest(method, path, body) {
    return new Promise((resolve) => {
      try {
        GM_xmlhttpRequest({
          method,
          url: `${BRIDGE_BASE}${path}`,
          headers: body ? { "Content-Type": "application/json" } : {},
          data: body ? JSON.stringify(body) : undefined,
          timeout: 3500,
          onload(res) {
            try {
              const json = JSON.parse(res.responseText || "{}");
              resolve({ ok: res.status >= 200 && res.status < 300 && json.ok !== false, data: json });
            } catch {
              resolve({ ok: res.status >= 200 && res.status < 300, data: {} });
            }
          },
          onerror() {
            resolve({ ok: false, error: "无法连接 PikRush 桌面客户端 (127.0.0.1:16889)" });
          },
          ontimeout() {
            resolve({ ok: false, error: "连接 PikRush 超时" });
          },
        });
      } catch (e) {
        resolve({ ok: false, error: String(e) });
      }
    });
  }

  function sanitizeFileName(raw, fallbackExt) {
    let name = String(raw || "")
      .replace(/[\\/:*?"<>|\r\n\t]+/g, " ")
      .replace(/\s+/g, " ")
      .trim()
      .slice(0, 80);
    if (!name) name = `pikrush_video_${Date.now()}`;
    if (fallbackExt && !/\.[a-z0-9]{2,5}$/i.test(name)) {
      name = `${name}.${fallbackExt}`;
    }
    return name;
  }

  async function refreshBridgeStatus(force = false) {
    const now = Date.now();
    if (!force && now - lastBridgePingAt < 15000) return bridgeOnline;
    lastBridgePingAt = now;
    const ping = await bridgeRequest("GET", "/api/ping");
    bridgeOnline = Boolean(ping.ok);
    return bridgeOnline;
  }

  function isCloudRedirectDownload(url) {
    return CLOUD_DIRECT_DOWNLOAD_RE.test(String(url || ""));
  }

  function readFullYouTubeCookieHeader() {
    return new Promise((resolve) => {
      if (typeof GM_cookie === "undefined" || typeof GM_cookie.list !== "function") {
        resolve("");
        return;
      }
      let settled = false;
      const done = (cookies) => {
        if (settled) return;
        settled = true;
        if (!Array.isArray(cookies) || cookies.length === 0) {
          resolve("");
          return;
        }
        const pairs = [];
        const seen = new Set();
        for (const c of cookies) {
          if (!c || !c.name || !c.value || seen.has(c.name)) continue;
          seen.add(c.name);
          pairs.push(`${c.name}=${c.value}`);
        }
        resolve(pairs.join("; "));
      };
      const timer = setTimeout(() => done([]), 1200);
      try {
        const ret = GM_cookie.list({ url: "https://www.youtube.com/" }, (cookies, err) => {
          clearTimeout(timer);
          done(err ? [] : cookies);
        });
        if (ret && typeof ret.then === "function") {
          ret
            .then((cookies) => {
              clearTimeout(timer);
              done(cookies);
            })
            .catch(() => {
              clearTimeout(timer);
              done([]);
            });
        }
      } catch {
        clearTimeout(timer);
        done([]);
      }
    });
  }

  async function sendToPikRush({
    url,
    audioUrl,
    quality,
    fileName,
    ext,
    referer,
    origin,
    isMediaStream = false,
    focusWindow = false,
    promptConfirm = false,
  }) {
    const cleanUrl = normalizeSpecialUrl(url);
    const isYoutubeUrl = /(?:youtube\.com|youtu\.be|youtube-nocookie\.com)/i.test(cleanUrl);
    const headers = {
      "User-Agent": navigator.userAgent,
    };

    // Only attach Referer / Origin / Cookie for video streams or same-site links;
    // never leak page cookies/Origin onto third-party CDNs like NVIDIA Akamai!
    // Crucial for YouTube: NEVER pass incomplete document.cookie (missing HttpOnly HSID/SSID/__Secure-1PSID),
    // which poisons YouTube's InnerTube API! Only pass full HttpOnly cookies via GM_cookie (ScriptCat / TM Beta).
    if (isYoutubeUrl) {
      headers.Referer = referer || location.href;
      const fullYtCookies = await readFullYouTubeCookieHeader();
      if (fullYtCookies) headers.Cookie = fullYtCookies;
    } else if (isMediaStream) {
      headers.Referer = referer || location.href;
      headers.Origin = origin || location.origin;
      if (document.cookie) headers.Cookie = document.cookie;
    } else if (/^https?:\/\//i.test(cleanUrl) && sameRootSite(cleanUrl, location.href)) {
      headers.Referer = referer || location.href;
      if (document.cookie) headers.Cookie = document.cookie;
    } else if (/^https?:\/\//i.test(cleanUrl) && isCloudRedirectDownload(cleanUrl) && !/nvidia\.(?:cn|com)/i.test(cleanUrl)) {
      headers.Referer = referer || location.href;
    }

    const payload = {
      source: cleanUrl,
      file_name: fileName ? sanitizeFileName(fileName, ext) : undefined,
      start_immediately: true,
      headers,
      audio_url: audioUrl || undefined,
      quality: quality || undefined,
      focus_window: Boolean(focusWindow || promptConfirm),
      prompt_confirm: Boolean(promptConfirm),
    };

    const res = await bridgeRequest("POST", "/api/tasks", payload);
    bridgeOnline = Boolean(res.ok);
    lastBridgePingAt = Date.now();
    return res;
  }

  async function prewarmYouTube(item) {
    if (!item || !item.url || !bridgeOnline) return;
    try {
      const headers = {
        "User-Agent": navigator.userAgent,
        Referer: item.referer || location.href,
      };
      const fullYtCookies = await readFullYouTubeCookieHeader();
      if (fullYtCookies) headers.Cookie = fullYtCookies;
      await bridgeRequest("POST", "/api/yt-prewarm", {
        url: item.url,
        quality: item.quality || "best",
        headers,
      });
    } catch {
      // ignore prewarm errors silently
    }
  }

  // ---------------------------------------------------------------------------
  // 2. Luxury Black-Gold Toast Notification
  // ---------------------------------------------------------------------------
  function showToast(message, isError = false) {
    if (!IS_TOP_FRAME) {
      try {
        window.top.postMessage({ __pikrushToast: true, message, isError }, "*");
        return;
      } catch {
        // fallback to local frame
      }
    }
    if (!document.documentElement) return;
    if (!toastHost) {
      toastHost = document.createElement("div");
      toastHost.id = "pikrush-toast-host";
      toastHost.style.cssText =
        "position:fixed;right:20px;bottom:64px;z-index:2147483647;pointer-events:none;font-family:-apple-system,BlinkMacSystemFont,'PingFang SC','Microsoft YaHei',sans-serif;";
      document.documentElement.appendChild(toastHost);
    }
    const el = document.createElement("div");
    el.textContent = message;
    el.style.cssText = `
      margin-top:8px;padding:10px 15px;border-radius:10px;font-size:12.5px;font-weight:600;
      color:${isError ? "#ffd2d2" : "#f7e29a"};
      background:rgba(13,13,17,0.95);
      border:1px solid ${isError ? "rgba(239,68,68,0.55)" : "rgba(212,175,55,0.55)"};
      box-shadow:0 12px 30px rgba(0,0,0,0.65);
      backdrop-filter:blur(10px);
      transition:opacity .25s ease,transform .25s ease;
    `;
    toastHost.appendChild(el);
    setTimeout(() => {
      el.style.opacity = "0";
      el.style.transform = "translateY(6px)";
      setTimeout(() => el.remove(), 260);
    }, 2800);
  }

  // ---------------------------------------------------------------------------
  // 3. Tagged Highest-Resolution Media Sniffer + YouTube Native + Active Isolation
  // ---------------------------------------------------------------------------
  function cleanTitle(raw) {
    return String(raw || document.title || "")
      .replace(/^\(\d+\)\s*/, "")
      .replace(/\s*[-|_·]\s*(抖音|哔哩哔哩|bilibili|YouTube|小红书).*$/i, "")
      .replace(/[\\/:*?"<>|\r\n\t]+/g, " ")
      .replace(/\s+/g, " ")
      .trim()
      .slice(0, 80);
  }

  function normalizeText(str) {
    return String(str || "")
      .replace(/[#@\s\p{P}]+/gu, "")
      .toLowerCase();
  }

  function extractYouTubeVideoId(href = location.href) {
    try {
      const u = new URL(href);
      const host = u.hostname.toLowerCase();
      if (
        host !== "youtube.com" &&
        !host.endsWith(".youtube.com") &&
        host !== "youtube-nocookie.com" &&
        !host.endsWith(".youtube-nocookie.com")
      ) {
        return "";
      }
      if (u.pathname === "/watch" || u.pathname === "/watch/") {
        return u.searchParams.get("v") || "";
      }
      const m = u.pathname.match(/^\/(?:shorts|live|embed)\/([a-zA-Z0-9_-]{6,32})/);
      return m ? m[1] : "";
    } catch {
      return "";
    }
  }

  function readYouTubePlayerItems(vid) {
    if (!vid) return [];
    let playerResp = null;
    try {
      const mp = document.getElementById("movie_player");
      if (mp && typeof mp.getPlayerResponse === "function") {
        const pr = mp.getPlayerResponse();
        if (pr?.videoDetails?.videoId === vid) playerResp = pr;
      }
    } catch {
      // ignore
    }
    if (!playerResp && win.ytInitialPlayerResponse?.videoDetails?.videoId === vid) {
      playerResp = win.ytInitialPlayerResponse;
    }

    const domTitle =
      document
        .querySelector(
          "h1.ytd-watch-metadata yt-formatted-string, ytd-watch-metadata h1, #title h1 yt-formatted-string, .ytd-reel-player-header-renderer h2"
        )
        ?.textContent?.trim() || "";
    const title =
      cleanTitle(playerResp?.videoDetails?.title || domTitle || document.title) || `YouTube_${vid}`;
    const durationSec = Number(playerResp?.videoDetails?.lengthSeconds || 0);

    const heights = new Set();
    const formats = [
      ...(playerResp?.streamingData?.adaptiveFormats || []),
      ...(playerResp?.streamingData?.formats || []),
    ];
    for (const f of formats) {
      if (f && typeof f.height === "number" && f.height >= 360) {
        heights.add(f.height);
      }
    }
    const maxH = heights.size > 0 ? Math.max(...heights) : 0;
    const canonicalUrl = `https://www.youtube.com/watch?v=${vid}`;
    const taggedId = `yt_${vid}`;

    const bestLabel =
      maxH >= 2160
        ? "YouTube 4K 最高画质"
        : maxH >= 1440
        ? "YouTube 2K 最高画质"
        : maxH >= 1080
        ? "YouTube 1080P 最高画质"
        : maxH >= 720
        ? "YouTube 720P 高清"
        : "YouTube 最高画质 MP4";

    const baseFields = {
      url: canonicalUrl,
      videoId: taggedId,
      descText: title,
      durationSec,
      isDetail: true,
      isYoutube: true,
      title,
      type: "youtube",
      referer: location.href,
      origin: location.origin,
      pageUrl: location.href,
      sourceTag: "youtube-native",
    };

    const items = [
      {
        ...baseFields,
        quality: "best",
        qualityRank: 9000,
        height: maxH || 2160,
        qualityLabel: bestLabel,
      },
    ];
    if (maxH === 0 || maxH >= 2160) {
      items.push({
        ...baseFields,
        quality: "2160p",
        qualityRank: 8500,
        height: 2160,
        qualityLabel: "YouTube 4K 2160P MP4",
      });
    }
    if (maxH >= 1440) {
      items.push({
        ...baseFields,
        quality: "1440p",
        qualityRank: 8000,
        height: 1440,
        qualityLabel: "YouTube 2K 1440P MP4",
      });
    }
    if (maxH === 0 || maxH >= 1080) {
      items.push({
        ...baseFields,
        quality: "1080p",
        qualityRank: 7500,
        height: 1080,
        qualityLabel: "YouTube 1080P 高清 MP4",
      });
    }
    if (maxH === 0 || maxH >= 720) {
      items.push({
        ...baseFields,
        quality: "720p",
        qualityRank: 7000,
        height: 720,
        qualityLabel: "YouTube 720P MP4",
      });
    }
    items.push({
      ...baseFields,
      quality: "audio",
      qualityRank: 6500,
      height: 0,
      qualityLabel: "YouTube 高音质音频 M4A",
    });

    return items.map((it) => ({
      ...it,
      badge: buildBadge(it),
      score: scoreMedia(it),
    }));
  }

  function extractBilibiliVideoId() {
    const bv = location.pathname.match(/\/video\/(BV[a-zA-Z0-9]+)/i)?.[1];
    const p = new URLSearchParams(location.search).get("p") || "1";
    if (bv) return `${bv.toUpperCase()}_p${p}`;
    const ep = location.pathname.match(/\/bangumi\/play\/(ep\d+|ss\d+)/i)?.[1];
    return ep ? ep.toLowerCase() : "";
  }

  function scoreMedia(item) {
    if (item.isYoutube || item.type === "youtube") {
      return (item.qualityRank || 7000) * 1e12;
    }
    const pixels = (item.width || 0) * (item.height || 0);
    const heightScore = (item.height || 0) * 1_000_000;
    const bitrateScore = (item.bitrate || 0) * 10;
    const sizeScore = (item.size || 0) / 1024;
    const typeBoost =
      item.type === "dash"
        ? 500_000
        : item.type === "mp4" && item.sourceTag === "douyin-hd"
        ? 600_000
        : item.type === "hls"
        ? 250_000
        : 0;
    return pixels * 100 + heightScore + bitrateScore + sizeScore + typeBoost;
  }

  function buildBadge(item) {
    if (item.qualityLabel) return item.qualityLabel;
    if (item.isYoutube || item.type === "youtube") return "YouTube 最高画质";
    if (item.height >= 2160) return "4K";
    if (item.height >= 1440) return "2K";
    if (item.height > 0) return `${item.height}P`;
    if (item.type === "hls") return "HLS 最高画质";
    if (item.type === "dash") return "DASH 高清";
    return "MP4 视频";
  }

  function addSniffedMedia(items) {
    let changed = false;
    for (const raw of items) {
      if (!raw || !raw.url || !/^https?:\/\//i.test(raw.url)) continue;
      if (/\.(ts|m4s|jpg|jpeg|png|webp|gif|svg|css|js|woff2?)(\?|$)/i.test(raw.url)) continue;
      if (/\.googlevideo\.com\/videoplayback/i.test(raw.url)) continue;
      const key = `${raw.videoId || ""}|${raw.quality || ""}|${raw.url}|${raw.height || 0}|${raw.audioUrl || ""}`;
      const existing = mediaMap.get(key);
      const entry = {
        ...raw,
        badge: buildBadge(raw),
        score: scoreMedia(raw),
        timestamp: Date.now(),
      };
      if (
        !existing ||
        entry.score > existing.score ||
        (entry.isDetail && !existing.isDetail) ||
        (entry.title && entry.title !== existing.title)
      ) {
        mediaMap.set(key, entry);
        changed = true;
      }
    }
    if (mediaMap.size > 160) {
      const top = Array.from(mediaMap.entries())
        .sort((a, b) => b[1].timestamp - a[1].timestamp)
        .slice(0, 100);
      mediaMap.clear();
      for (const [k, v] of top) mediaMap.set(k, v);
    }
    if (changed) {
      sortedMedia = Array.from(mediaMap.values()).sort((a, b) => b.score - a.score);
      refreshFloatingUI();
    }
  }

  function scanDouyinObject(obj, depth = 0, isDetailCtx = false) {
    if (!obj || typeof obj !== "object" || depth > 7) return;
    if (Array.isArray(obj)) {
      for (let i = 0; i < Math.min(obj.length, 40); i++) {
        scanDouyinObject(obj[i], depth + 1, isDetailCtx);
      }
      return;
    }

    if (obj.video && (Array.isArray(obj.video.bit_rate) || obj.video.play_addr)) {
      const awemeId = String(obj.aweme_id || obj.awemeId || obj.group_id || "").trim();
      const rawDesc = String(obj.desc || obj.preview_title || "").trim();
      const title = cleanTitle(rawDesc || document.title);
      const rawDur = Number(obj.video.duration || obj.duration || 0);
      const durationSec = rawDur > 1000 ? Math.round(rawDur / 1000) : Math.round(rawDur);
      const found = [];

      if (Array.isArray(obj.video.bit_rate)) {
        for (const br of obj.video.bit_rate) {
          const addr = br.play_addr || br.play_addr_265 || br.play_addr_bytevc1;
          const url = addr?.url_list?.find((u) => /^https?:\/\//i.test(u));
          if (!url) continue;
          const width = addr.width || br.width || obj.video.width || 0;
          const height = addr.height || br.height || obj.video.height || 0;
          const bitrate = br.bit_rate || 0;
          const size = addr.data_size || 0;
          const codec = br.is_h265 === 1 ? "HEVC" : "H264";
          const label =
            height >= 2160
              ? `4K ${codec}`
              : height >= 1440
              ? `2K ${codec}`
              : height > 0
              ? `${height}P ${codec}`
              : br.gear_name || "高清";

          found.push({
            url,
            videoId: awemeId,
            descText: rawDesc.slice(0, 120),
            durationSec,
            isDetail: isDetailCtx,
            isFeedPreload: !isDetailCtx,
            title,
            type: "mp4",
            width,
            height,
            bitrate,
            size,
            qualityLabel: label,
            referer: location.href,
            origin: location.origin,
            pageUrl: location.href,
            sourceTag: "douyin-hd",
          });
        }
      }

      if (found.length === 0 && obj.video.play_addr?.url_list?.length) {
        const url = obj.video.play_addr.url_list.find((u) => /^https?:\/\//i.test(u));
        if (url) {
          found.push({
            url,
            videoId: awemeId,
            descText: rawDesc.slice(0, 120),
            durationSec,
            isDetail: isDetailCtx,
            isFeedPreload: !isDetailCtx,
            title,
            type: "mp4",
            width: obj.video.width || 0,
            height: obj.video.height || 0,
            size: obj.video.play_addr.data_size || 0,
            qualityLabel: obj.video.height ? `${obj.video.height}P` : "原画",
            referer: location.href,
            origin: location.origin,
            pageUrl: location.href,
            sourceTag: "douyin-hd",
          });
        }
      }

      if (found.length > 0) addSniffedMedia(found);
      return;
    }

    for (const k of Object.keys(obj)) {
      if (k === "aweme_detail" || k === "aweme") {
        scanDouyinObject(obj[k], depth + 1, true);
      } else if (k === "aweme_list" || k === "data" || k === "item_list" || k === "cards") {
        scanDouyinObject(obj[k], depth + 1, false);
      }
    }
  }

  function scanBilibiliPlayInfo(info) {
    try {
      const dash = info?.data?.dash || info?.result?.dash || info?.dash;
      if (!dash || !Array.isArray(dash.video) || dash.video.length === 0) return;

      const bestAudio =
        Array.isArray(dash.audio) && dash.audio.length > 0
          ? [...dash.audio].sort((a, b) => (b.bandwidth || 0) - (a.bandwidth || 0))[0]
          : null;
      const audioUrl =
        bestAudio?.baseUrl || bestAudio?.base_url || bestAudio?.backupUrl?.[0] || null;

      const title = cleanTitle(document.title);
      const videoId = extractBilibiliVideoId();
      const durationSec = Number(dash.duration || 0);
      const items = [];
      for (const v of dash.video) {
        const url = v.baseUrl || v.base_url || v.backupUrl?.[0];
        if (!url) continue;
        const h = v.height || 0;
        const w = v.width || 0;
        const fps = v.frameRate ? Math.round(parseFloat(v.frameRate)) : 0;
        const codec = /hev|hvc/i.test(v.codecs || "")
          ? "HEVC"
          : /av01/i.test(v.codecs || "")
          ? "AV1"
          : "AVC";
        const label = `${h >= 2160 ? "4K" : h + "P"}${fps >= 50 ? " " + fps + "fps" : ""} ${codec}`;
        items.push({
          url,
          audioUrl,
          videoId,
          descText: title,
          durationSec,
          isDetail: true,
          title,
          type: "dash",
          width: w,
          height: h,
          bitrate: v.bandwidth || 0,
          qualityLabel: label,
          referer: location.href,
          origin: location.origin,
          pageUrl: location.href,
          sourceTag: "bilibili-dash",
        });
      }
      if (items.length > 0) addSniffedMedia(items);
    } catch {
      // ignore
    }
  }

  function inspectJsonPayload(text, reqUrl = "") {
    if (!text || text.length < 40 || text.length > 6_000_000) return;
    if (
      !text.includes("bit_rate") &&
      !text.includes("play_addr") &&
      !text.includes('"dash"') &&
      !text.includes(".m3u8")
    ) {
      return;
    }
    const isDetailReq = /aweme\/detail|playurl/i.test(reqUrl);
    try {
      const json = JSON.parse(text);
      scanDouyinObject(json, 0, isDetailReq);
      scanBilibiliPlayInfo(json);
    } catch {
      const m3u8s = text.match(/https?:\/\/[^\s"'\\<>]+\.m3u8(?:\?[^\s"'\\<>]*)?/gi);
      if (m3u8s) {
        addSniffedMedia(
          m3u8s.slice(0, 4).map((u) => ({
            url: u.replace(/\\\//g, "/"),
            title: cleanTitle(document.title),
            type: "hls",
            referer: location.href,
            origin: location.origin,
            pageUrl: location.href,
            sourceTag: "page-json",
          }))
        );
      }
    }
  }

  const origFetch = win.fetch;
  if (typeof origFetch === "function") {
    win.fetch = async function (...args) {
      const reqUrl = typeof args[0] === "string" ? args[0] : args[0]?.url || "";
      if (/\.m3u8(\?|$)/i.test(reqUrl) && /^https?:\/\//i.test(reqUrl)) {
        addSniffedMedia([
          {
            url: reqUrl,
            title: cleanTitle(document.title),
            type: "hls",
            referer: location.href,
            origin: location.origin,
            pageUrl: location.href,
            sourceTag: "fetch-hls",
          },
        ]);
      }
      const res = await origFetch.apply(this, args);
      try {
        const ct = (res.headers?.get("content-type") || "").toLowerCase();
        if (ct.includes("mpegurl") && /^https?:\/\//i.test(res.url || reqUrl)) {
          addSniffedMedia([
            {
              url: res.url || reqUrl,
              title: cleanTitle(document.title),
              type: "hls",
              referer: location.href,
              origin: location.origin,
              pageUrl: location.href,
              sourceTag: "fetch-hls",
            },
          ]);
        } else if (ct.includes("json") || /playurl|aweme|feed|detail|video/i.test(reqUrl)) {
          res
            .clone()
            .text()
            .then((txt) => inspectJsonPayload(txt, reqUrl))
            .catch(() => {});
        }
      } catch {
        // ignore
      }
      return res;
    };
  }

  const origOpen = win.XMLHttpRequest?.prototype?.open;
  const origSend = win.XMLHttpRequest?.prototype?.send;
  if (origOpen && origSend) {
    win.XMLHttpRequest.prototype.open = function (method, url, ...rest) {
      this.__pikrushUrl = String(url || "");
      if (/\.m3u8(\?|$)/i.test(this.__pikrushUrl) && /^https?:\/\//i.test(this.__pikrushUrl)) {
        addSniffedMedia([
          {
            url: this.__pikrushUrl,
            title: cleanTitle(document.title),
            type: "hls",
            referer: location.href,
            origin: location.origin,
            pageUrl: location.href,
            sourceTag: "xhr-hls",
          },
        ]);
      }
      return origOpen.call(this, method, url, ...rest);
    };
    win.XMLHttpRequest.prototype.send = function (...args) {
      this.addEventListener("load", function () {
        try {
          if (this.responseType === "" || this.responseType === "text") {
            inspectJsonPayload(this.responseText, this.__pikrushUrl || "");
          }
        } catch {
          // ignore
        }
      });
      return origSend.apply(this, args);
    };
  }

  function handleRouteChange() {
    if (location.href === lastHref) return;
    lastHref = location.href;
    dismissedVideos = new WeakSet();
    dropdownOpen = false;
    showOtherVideos = false;
    fileBarDismissed = false;
    fileDropdownOpen = false;
    fileLinksMap.clear();
    sortedFileLinks = [];
    if (fileHostEl) fileHostEl.style.display = "none";
    for (const [k, v] of mediaMap.entries()) {
      if (!v.videoId && v.pageUrl && v.pageUrl !== location.href) {
        mediaMap.delete(k);
      }
    }
    sortedMedia = Array.from(mediaMap.values()).sort((a, b) => b.score - a.score);
    setTimeout(() => {
      scanPageGlobals();
      scanFileLinks();
      refreshFloatingUI();
    }, 250);
  }

  const origPush = win.history?.pushState;
  const origReplace = win.history?.replaceState;
  if (typeof origPush === "function") {
    win.history.pushState = function (...args) {
      const r = origPush.apply(this, args);
      handleRouteChange();
      return r;
    };
  }
  if (typeof origReplace === "function") {
    win.history.replaceState = function (...args) {
      const r = origReplace.apply(this, args);
      handleRouteChange();
      return r;
    };
  }
  window.addEventListener("popstate", handleRouteChange);
  window.addEventListener("yt-navigate-finish", () => {
    handleRouteChange();
    setTimeout(() => {
      scanPageGlobals();
      refreshFloatingUI();
    }, 350);
  });
  window.addEventListener("yt-page-data-updated", () => {
    setTimeout(() => {
      scanPageGlobals();
      refreshFloatingUI();
    }, 250);
  });

  function scanPageGlobals() {
    const ytId = extractYouTubeVideoId(location.href);
    if (ytId) {
      const ytItems = readYouTubePlayerItems(ytId);
      if (ytItems.length > 0) addSniffedMedia(ytItems);
    }
    if (win.__playinfo__) {
      scanBilibiliPlayInfo(win.__playinfo__);
    }
    try {
      const renderEl = document.getElementById("RENDER_DATA");
      if (renderEl && renderEl.textContent) {
        inspectJsonPayload(decodeURIComponent(renderEl.textContent), location.href);
      }
    } catch {
      // ignore
    }

    const videos = document.querySelectorAll("video");
    const domItems = [];
    for (const v of videos) {
      const src = v.currentSrc || v.src;
      if (src && /^https?:\/\//i.test(src) && !/\.googlevideo\.com\/videoplayback/i.test(src)) {
        domItems.push({
          url: src,
          title: cleanTitle(document.title),
          durationSec: Number.isFinite(v.duration) ? Math.round(v.duration) : 0,
          type: /\.m3u8(\?|$)/i.test(src) ? "hls" : "mp4",
          width: v.videoWidth || 0,
          height: v.videoHeight || 0,
          qualityLabel: v.videoHeight ? `${v.videoHeight}P` : "网页视频",
          referer: location.href,
          origin: location.origin,
          pageUrl: location.href,
          sourceTag: "dom-video",
        });
      }
      for (const s of v.querySelectorAll("source")) {
        if (s.src && /^https?:\/\//i.test(s.src)) {
          domItems.push({
            url: s.src,
            title: cleanTitle(document.title),
            durationSec: Number.isFinite(v.duration) ? Math.round(v.duration) : 0,
            type: /\.m3u8(\?|$)/i.test(s.src) ? "hls" : "mp4",
            width: v.videoWidth || 0,
            height: v.videoHeight || 0,
            referer: location.href,
            origin: location.origin,
            pageUrl: location.href,
            sourceTag: "dom-source",
          });
        }
      }
    }
    if (domItems.length > 0) addSniffedMedia(domItems);
  }

  function extractReactAndPlayerInfo(video) {
    const out = { videoId: "", title: "", playUrl: "" };
    if (!video) return out;
    let cur = video;
    for (let depth = 0; cur && depth < 12; depth++, cur = cur.parentElement) {
      try {
        for (const k of Object.keys(cur)) {
          if (!k.startsWith("__reactFiber$") && !k.startsWith("__reactProps$")) continue;
          let node = cur[k];
          for (let step = 0; node && step < 16; step++) {
            const props = node.memoizedProps || node.pendingProps || node;
            for (const c of [props?.awemeInfo, props?.aweme, props?.videoInfo, props?.item, props?.data, props]) {
              if (!c || typeof c !== "object") continue;
              const rawId = c.awemeId || c.aweme_id || c.group_id || c.bvid || c.noteId;
              if (rawId && (/^\d{10,}$/.test(String(rawId)) || /^BV[a-zA-Z0-9]+$/i.test(String(rawId)))) {
                out.videoId = String(rawId);
                const desc = String(c.desc || c.title || c.preview_title || "").trim();
                if (desc) out.title = cleanTitle(desc);
                break;
              }
            }
            if (out.videoId) break;
            node = node.return;
          }
          if (out.videoId) break;
        }
      } catch {
        // ignore
      }
      if (
        out.videoId ||
        cur.matches?.('[data-e2e="feed-active-video"], article, ytd-reel-video-renderer, [role="dialog"], .xgplayer, .bpx-player-container')
      ) {
        break;
      }
    }
    const probes = [
      video.player,
      video._player,
      video.hls,
      video._hls,
      video.parentElement?.player,
      video.closest?.(".xgplayer")?.player,
      win.xgplayer,
      win.dp,
      win.dplayer,
      win.art,
      win.player,
    ];
    for (const p of probes) {
      if (!p || typeof p !== "object") continue;
      for (const u of [
        p.url,
        p.src,
        p.config?.url,
        p.options?.video?.url,
        p.hls?.url,
        p.hls?.levels?.[p.hls?.currentLevel]?.url?.[0],
        p.video?.url,
      ]) {
        if (typeof u === "string" && /^https?:\/\//i.test(u) && !/\.googlevideo\.com\/videoplayback/i.test(u)) {
          out.playUrl = u;
          break;
        }
      }
      if (out.playUrl) break;
    }
    return out;
  }

  function extractActiveVideoContext(video) {
    const ctx = {
      videoId: "",
      ytId: "",
      caption: "",
      directUrl: "",
      durationSec: 0,
      width: 0,
      height: 0,
    };

    const ytId = extractYouTubeVideoId(location.href);
    if (ytId) {
      ctx.ytId = ytId;
      ctx.videoId = `yt_${ytId}`;
    }

    if (!ctx.videoId) {
      try {
        const u = new URL(location.href);
        const modalId = u.searchParams.get("modal_id");
        if (modalId && /^\d{10,}$/.test(modalId)) {
          ctx.videoId = modalId;
        } else {
          const dyMatch = u.pathname.match(/\/(?:video|note)\/(\d{10,})/);
          if (dyMatch) ctx.videoId = dyMatch[1];
        }
        if (!ctx.videoId) {
          const bv = extractBilibiliVideoId();
          if (bv) ctx.videoId = bv;
        }
      } catch {
        // ignore
      }
    }

    if (video) {
      if (
        video.currentSrc &&
        /^https?:\/\//i.test(video.currentSrc) &&
        !/\.googlevideo\.com\/videoplayback/i.test(video.currentSrc)
      ) {
        ctx.directUrl = video.currentSrc;
      }
      if (Number.isFinite(video.duration) && video.duration > 0) {
        ctx.durationSec = Math.round(video.duration);
      }
      ctx.width = video.videoWidth || 0;
      ctx.height = video.videoHeight || 0;

      const BOUNDARY_SEL =
        '[data-e2e="feed-active-video"], ytd-reel-video-renderer, article, [role="dialog"], .xgplayer, .bpx-player-container';
      let cur = video.parentElement;
      for (let depth = 0; cur && depth < 10; depth++, cur = cur.parentElement) {
        const hitBoundary = Boolean(cur.matches?.(BOUNDARY_SEL));
        if (!ctx.videoId) {
          const attrId =
            cur.getAttribute?.("data-e2e-vid") ||
            cur.getAttribute?.("data-aweme-id") ||
            cur.dataset?.e2eVid ||
            cur.dataset?.awemeId;
          if (attrId && /^\d{10,}$/.test(attrId)) {
            ctx.videoId = attrId;
          } else if (hitBoundary) {
            const linkEl = cur.querySelector?.('a[href*="/video/"], a[href*="modal_id="]');
            const linkHref = linkEl?.getAttribute?.("href") || "";
            const mId =
              linkHref.match(/modal_id=(\d{10,})/)?.[1] ||
              linkHref.match(/\/video\/(\d{10,})/)?.[1] ||
              linkHref.match(/\/video\/(BV[a-zA-Z0-9]+)/i)?.[1];
            if (mId) ctx.videoId = mId;
          }
        }
        if (!ctx.caption) {
          const descEl = cur.querySelector?.(
            '[data-e2e="video-desc"], [data-e2e="detail-video-info"], .video-info-detail, h1'
          );
          const txt = descEl?.textContent?.trim() || "";
          if (txt.length >= 3) ctx.caption = txt.slice(0, 120);
        }
        if (hitBoundary || (ctx.videoId && ctx.caption)) break;
      }

      const rp = extractReactAndPlayerInfo(video);
      if (!ctx.videoId && rp.videoId) ctx.videoId = rp.videoId;
      if (!ctx.directUrl && rp.playUrl) ctx.directUrl = rp.playUrl;
      if (!ctx.caption && rp.title) ctx.caption = rp.title;
    }

    if (!ctx.caption) {
      const docT = cleanTitle(document.title);
      if (docT && !/^(抖音|精选|推荐|首页|bilibili|哔哩哔哩|youtube)$/i.test(docT)) {
        ctx.caption = docT;
      }
    }

    return ctx;
  }

  function stripUrlQuery(u) {
    try {
      const p = new URL(u);
      return p.origin + p.pathname;
    } catch {
      return u;
    }
  }

  function deduplicateFocusedQualities(items) {
    if (!Array.isArray(items) || items.length <= 1) return items || [];
    const seen = new Map();
    for (const it of items) {
      if (it.isYoutube || it.type === "youtube") {
        const k = `yt|${it.quality || it.badge}`;
        if (!seen.has(k)) seen.set(k, it);
        continue;
      }
      const h = it.height || 0;
      const tierKey =
        h > 0
          ? `${it.type || "mp4"}|${h}|${it.badge || ""}`
          : `${it.type || "mp4"}|${stripUrlQuery(it.url)}`;
      const prev = seen.get(tierKey);
      if (!prev || (it.score || 0) > (prev.score || 0)) {
        seen.set(tierKey, it);
      }
    }
    return Array.from(seen.values()).sort((a, b) => (b.score || 0) - (a.score || 0));
  }

  function splitFocusedAndOtherMedia(video, allItems) {
    const list = Array.isArray(allItems) ? allItems : [];
    const ctx = extractActiveVideoContext(video);

    const partition = (pred) => {
      const focused = [];
      const others = [];
      for (const it of list) {
        if (pred(it)) focused.push(it);
        else others.push(it);
      }
      return { focused: deduplicateFocusedQualities(focused), others };
    };

    // Tier 0: Native YouTube active video (always available instantaneously!)
    if (ctx.ytId) {
      const ytItems = readYouTubePlayerItems(ctx.ytId);
      if (ytItems.length > 0) return { focused: ytItems, others: [] };
      const r = partition((it) => it.videoId === ctx.videoId);
      if (r.focused.length > 0) return { focused: r.focused, others: [] };
    }

    if (list.length === 0) {
      if (ctx.directUrl) {
        return {
          focused: [
            {
              url: ctx.directUrl,
              title: ctx.caption || cleanTitle(document.title),
              type: /\.m3u8(\?|$)/i.test(ctx.directUrl) ? "hls" : "mp4",
              width: ctx.width,
              height: ctx.height,
              badge: ctx.height ? `${ctx.height}P` : "当前视频",
              referer: location.href,
            },
          ],
          others: [],
        };
      }
      return { focused: [], others: [] };
    }

    if (ctx.videoId) {
      const r = partition((it) => it.videoId && it.videoId === ctx.videoId);
      if (r.focused.length > 0) return r;
    }

    if (ctx.directUrl) {
      const base = stripUrlQuery(ctx.directUrl);
      const exact = list.find((it) => it.url === ctx.directUrl || stripUrlQuery(it.url) === base);
      if (exact) {
        if (exact.videoId) return partition((it) => it.videoId === exact.videoId);
        return partition((it) => it.url === ctx.directUrl || stripUrlQuery(it.url) === base);
      }
      return {
        focused: [
          {
            url: ctx.directUrl,
            title: ctx.caption || cleanTitle(document.title),
            type: /\.m3u8(\?|$)/i.test(ctx.directUrl) ? "hls" : "mp4",
            width: ctx.width,
            height: ctx.height,
            badge: ctx.height ? `${ctx.height}P` : "当前视频",
            referer: location.href,
          },
        ],
        others: list,
      };
    }

    const normCap = normalizeText(ctx.caption);
    if (normCap.length >= 4) {
      const probe = normCap.slice(0, 18);
      const capMatches = list.filter((it) => {
        const nd = normalizeText(it.descText || it.title);
        return nd.length >= 4 && (nd.includes(probe) || probe.includes(nd.slice(0, 14)));
      });
      if (capMatches.length > 0) {
        const anchor = capMatches[0];
        return anchor.videoId
          ? partition((it) => it.videoId === anchor.videoId)
          : partition((it) => stripUrlQuery(it.url) === stripUrlQuery(anchor.url));
      }
    }

    if (ctx.durationSec >= 3) {
      const portrait = ctx.height > ctx.width && ctx.width > 0;
      const landscape = ctx.width > ctx.height && ctx.height > 0;
      const durMatches = list
        .filter((it) => {
          if (!it.durationSec || Math.abs(it.durationSec - ctx.durationSec) > 1) return false;
          if (it.width > 0 && it.height > 0) {
            if (portrait && it.width > it.height) return false;
            if (landscape && it.height > it.width) return false;
          }
          return true;
        })
        .sort((a, b) => {
          const dDiff =
            Math.abs((a.durationSec || 0) - ctx.durationSec) -
            Math.abs((b.durationSec || 0) - ctx.durationSec);
          if (dDiff !== 0) return dDiff;
          return (b.timestamp || 0) - (a.timestamp || 0);
        });
      if (durMatches.length > 0) {
        const top = durMatches[0];
        return top.videoId
          ? partition((it) => it.videoId === top.videoId)
          : partition((it) => stripUrlQuery(it.url) === stripUrlQuery(top.url));
      }
    }

    const nonPreload = list.filter((it) => !it.isFeedPreload);
    const curPool = (nonPreload.length > 0 ? nonPreload : list).filter(
      (it) => it.pageUrl === location.href
    );
    const pool = curPool.length > 0 ? curPool : nonPreload.length > 0 ? nonPreload : list;
    const anchor =
      pool.find((it) => it.isDetail) ||
      [...pool].sort((a, b) => (b.timestamp || 0) - (a.timestamp || 0))[0];
    if (!anchor) return { focused: [], others: list };
    if (anchor.videoId) {
      return partition((it) => it.videoId === anchor.videoId);
    }
    return partition((it) => stripUrlQuery(it.url) === stripUrlQuery(anchor.url));
  }

  // ---------------------------------------------------------------------------
  // 4. Black-Gold Floating Video Download Capsule (100% Trusted Types Safe DOM!)
  // ---------------------------------------------------------------------------
  function formatBytes(bytes) {
    if (!bytes || bytes <= 0) return "";
    const units = ["B", "KB", "MB", "GB"];
    const i = Math.min(Math.floor(Math.log(bytes) / Math.log(1024)), units.length - 1);
    const v = bytes / Math.pow(1024, i);
    return `${v >= 100 ? v.toFixed(0) : v.toFixed(1)} ${units[i]}`;
  }

  function createBoltSvg() {
    const ns = "http://www.w3.org/2000/svg";
    const svg = document.createElementNS(ns, "svg");
    svg.setAttribute("width", "14");
    svg.setAttribute("height", "14");
    svg.setAttribute("viewBox", "0 0 24 24");
    svg.setAttribute("fill", "none");
    svg.setAttribute("stroke", "currentColor");
    svg.setAttribute("stroke-width", "2.6");
    svg.setAttribute("stroke-linecap", "round");
    svg.setAttribute("stroke-linejoin", "round");
    const path = document.createElementNS(ns, "path");
    path.setAttribute("d", "M13 2L4 14h7l-1 8 9-12h-7l1-8z");
    svg.appendChild(path);
    return svg;
  }

  function ensureShadowHost() {
    if (hostEl || !document.documentElement) return;
    hostEl = document.createElement("div");
    hostEl.id = "pikrush-userscript-bar-host";
    hostEl.style.cssText =
      "position:fixed;z-index:2147483646;display:none;pointer-events:auto;font-family:-apple-system,BlinkMacSystemFont,'PingFang SC','Microsoft YaHei',sans-serif;";
    shadow = hostEl.attachShadow({ mode: "open" });

    const styleEl = document.createElement("style");
    styleEl.textContent = SHADOW_CSS;
    shadow.appendChild(styleEl);

    const capsule = document.createElement("div");
    capsule.className = "capsule";

    const btnMain = document.createElement("button");
    btnMain.className = "btn-main";
    btnMain.id = "pk-dl-best";
    btnMain.title = "一键发送当前播放视频的最高画质到 PikRush 客户端下载";
    btnMain.appendChild(createBoltSvg());

    const labelSpan = document.createElement("span");
    labelSpan.id = "pk-label";
    labelSpan.textContent = "下载当前视频";
    btnMain.appendChild(labelSpan);

    const btnToggle = document.createElement("button");
    btnToggle.className = "btn-icon";
    btnToggle.id = "pk-toggle-dd";
    btnToggle.title = "切换当前视频清晰度";
    btnToggle.textContent = "▾";

    const btnClose = document.createElement("button");
    btnClose.className = "btn-icon btn-close";
    btnClose.id = "pk-close";
    btnClose.title = "暂时隐藏";
    btnClose.textContent = "×";

    capsule.appendChild(btnMain);
    capsule.appendChild(btnToggle);
    capsule.appendChild(btnClose);

    const dropdown = document.createElement("div");
    dropdown.className = "dropdown";
    dropdown.id = "pk-dropdown";

    shadow.appendChild(capsule);
    shadow.appendChild(dropdown);

    capsule.addEventListener("mouseenter", () => {
      if (!/\/(watch|shorts)\b/i.test(location.pathname)) return;
      const { focused } = splitFocusedAndOtherMedia(activeVideo, sortedMedia);
      triggerYoutubePrewarm(focused[0]);
    });

    btnMain.addEventListener("click", (e) => {
      e.stopPropagation();
      const { focused } = splitFocusedAndOtherMedia(activeVideo, sortedMedia);
      if (focused[0]) triggerVideoDownload(focused[0], labelSpan);
    });

    btnToggle.addEventListener("click", (e) => {
      e.stopPropagation();
      dropdownOpen = !dropdownOpen;
      renderDropdown();
    });

    btnClose.addEventListener("click", (e) => {
      e.stopPropagation();
      if (activeVideo) dismissedVideos.add(activeVideo);
      dropdownOpen = false;
      hostEl.style.display = "none";
    });

    document.documentElement.appendChild(hostEl);
  }

  async function triggerVideoDownload(item, labelEl) {
    const oldText = labelEl ? labelEl.textContent : "";
    if (labelEl) labelEl.textContent = "发送中...";

    const ext =
      item.quality === "audio" ? "m4a" : item.type === "webm" ? "webm" : "mp4";
    const res = await sendToPikRush({
      url: item.url,
      audioUrl: item.audioUrl || undefined,
      quality: item.quality || undefined,
      fileName: item.title || cleanTitle(document.title),
      ext,
      referer: item.referer || location.href,
      origin: item.origin || location.origin,
      isMediaStream: true,
      focusWindow: false,
    });

    if (res.ok) {
      if (labelEl) labelEl.textContent = "✓ 已发至 PikRush";
      showToast(`⚡ 已发送当前视频到 PikRush：${item.badge || "最高画质"}`);
    } else {
      if (labelEl) labelEl.textContent = "请先启动 PikRush";
      showToast("未检测到 PikRush 客户端，请先打开桌面端 PikRush", true);
    }

    setTimeout(() => {
      if (labelEl) labelEl.textContent = oldText || "下载当前视频";
    }, 2400);
  }

  function createDropdownRow(item, isBest) {
    const row = document.createElement("div");
    row.className = "dd-item";

    const info = document.createElement("div");
    info.className = "dd-info";

    const badges = document.createElement("div");
    badges.className = "dd-badges";

    const qBadge = document.createElement("span");
    qBadge.className = "q-badge";
    qBadge.textContent = `${isBest ? "★ 最高 · " : ""}${item.badge || "视频"}`;
    badges.appendChild(qBadge);

    if (item.size > 0) {
      const sz = document.createElement("span");
      sz.className = "q-size";
      sz.textContent = formatBytes(item.size);
      badges.appendChild(sz);
    }

    if (item.audioUrl || (item.isYoutube && item.quality !== "audio")) {
      const tag = document.createElement("span");
      tag.className = "q-size";
      tag.textContent = "音画合并";
      badges.appendChild(tag);
    }

    const titleEl = document.createElement("div");
    titleEl.className = "dd-title";
    titleEl.title = item.url || "";
    titleEl.textContent = item.title || item.url || "";

    info.appendChild(badges);
    info.appendChild(titleEl);

    const dlBtn = document.createElement("button");
    dlBtn.className = "dd-dl-btn";
    dlBtn.textContent = "下载";
    dlBtn.addEventListener("click", (e) => {
      e.stopPropagation();
      triggerVideoDownload(item, dlBtn);
    });

    row.appendChild(info);
    row.appendChild(dlBtn);
    return row;
  }

  function renderDropdown() {
    if (!shadow) return;
    const dd = shadow.getElementById("pk-dropdown");
    if (!dropdownOpen) {
      dd.classList.remove("open");
      return;
    }
    dd.classList.add("open");
    dd.replaceChildren();

    const { focused, others } = splitFocusedAndOtherMedia(activeVideo, sortedMedia);
    if (focused.length === 0) {
      const hdr = document.createElement("div");
      hdr.className = "dd-header";
      hdr.textContent = "当前播放视频";
      const empty = document.createElement("div");
      empty.className = "dd-empty";
      empty.textContent = "播放当前视频 1-2 秒后将自动锁定最高画质流...";
      dd.appendChild(hdr);
      dd.appendChild(empty);
      return;
    }

    const hdr = document.createElement("div");
    hdr.className = "dd-header";
    const hdrSpan = document.createElement("span");
    hdrSpan.textContent = `🎯 已锁定当前视频（${focused.length} 个可选画质）`;
    hdr.appendChild(hdrSpan);
    dd.appendChild(hdr);

    focused.slice(0, 8).forEach((item, idx) => {
      dd.appendChild(createDropdownRow(item, idx === 0));
    });

    if (others.length > 0) {
      const toggleBtn = document.createElement("button");
      toggleBtn.className = "dd-others-toggle";
      toggleBtn.textContent = showOtherVideos
        ? "收起其他预加载视频 ▲"
        : `查看页面其他预加载视频 (${others.length}) ▾`;
      toggleBtn.addEventListener("click", (e) => {
        e.stopPropagation();
        showOtherVideos = !showOtherVideos;
        renderDropdown();
      });
      dd.appendChild(toggleBtn);

      if (showOtherVideos) {
        others.slice(0, 8).forEach((item) => {
          dd.appendChild(createDropdownRow(item, false));
        });
      }
    }
  }

  const prewarmedYoutubeKeys = new Set();
  let autoPrewarmTimer = null;
  let pendingPrewarmKey = "";

  function triggerYoutubePrewarm(top) {
    if (!top || (!top.isYoutube && top.type !== "youtube")) return;
    if (!/\/(watch|shorts)\b/i.test(location.pathname)) return;
    const key = `${top.url}|${top.quality || "best"}`;
    if (prewarmedYoutubeKeys.has(key)) return;
    prewarmedYoutubeKeys.add(key);
    prewarmYouTube(top);
  }

  function scheduleAutoYoutubePrewarm(top) {
    if (!top || (!top.isYoutube && top.type !== "youtube")) return;
    if (!/\/(watch|shorts)\b/i.test(location.pathname)) return;
    const key = `${top.url}|${top.quality || "best"}`;
    if (prewarmedYoutubeKeys.has(key) || pendingPrewarmKey === key) return;
    if (autoPrewarmTimer) clearTimeout(autoPrewarmTimer);
    pendingPrewarmKey = key;
    const snapshot = top;
    autoPrewarmTimer = setTimeout(() => {
      autoPrewarmTimer = null;
      if (pendingPrewarmKey === key) {
        triggerYoutubePrewarm(snapshot);
      }
    }, 1400);
  }

  function refreshFloatingUI() {
    if (location.href !== lastHref) handleRouteChange();
    if (!shadow) {
      updatePosition();
      return;
    }
    const { focused } = splitFocusedAndOtherMedia(activeVideo, sortedMedia);
    const best = focused[0];
    scheduleAutoYoutubePrewarm(best);
    const label = shadow.getElementById("pk-label");
    if (label && !label.textContent.includes("✓") && !label.textContent.includes("发送")) {
      label.textContent = best?.badge ? `下载当前 · ${best.badge}` : "下载当前视频";
    }
    if (dropdownOpen) renderDropdown();
    updatePosition();
  }

  function findPrimaryVideo() {
    const videos = Array.from(document.querySelectorAll("video"));
    const now = Date.now();
    const cx = window.innerWidth / 2;
    const cy = window.innerHeight / 2;
    let best = null;
    let bestScore = 0;

    for (const v of videos) {
      if (dismissedVideos.has(v)) continue;
      const rect = v.getBoundingClientRect();
      if (rect.width < 180 || rect.height < 100) continue;
      const visW = Math.max(0, Math.min(rect.right, window.innerWidth) - Math.max(rect.left, 0));
      const visH = Math.max(0, Math.min(rect.bottom, window.innerHeight) - Math.max(rect.top, 0));
      if (visW < 140 || visH < 85) continue;

      const visibleArea = visW * visH;
      const isPlaying = !v.paused && !v.ended && v.readyState >= 2;
      const isUnmuted = !v.muted && v.volume > 0;
      const isLoopPreview = v.muted && v.loop && rect.width < 360;

      const playingBoost = isPlaying && isUnmuted ? 16.0 : isPlaying && v.currentTime > 0.3 ? 4.5 : 1.0;
      const interactedBoost =
        v === lastInteractedVideo && now - lastInteractedAt < 120_000 ? 10.0 : 1.0;
      const previewPenalty = isLoopPreview ? 0.15 : 1.0;
      const durationBoost = Number.isFinite(v.duration) && v.duration >= 5 ? 1.5 : 1.0;
      const ytMainBoost = v.closest?.("#movie_player, ytd-player, ytd-reel-video-renderer[is-active]")
        ? 4.0
        : 1.0;
      const modalBoost = v.closest?.('[role="dialog"], [class*="modal"], [class*="Modal"]')
        ? 3.0
        : 1.0;
      const vx = rect.left + rect.width / 2;
      const vy = rect.top + rect.height / 2;
      const dist = Math.hypot(vx - cx, vy - cy);
      const centerBoost = Math.max(0.45, 1.8 - dist / Math.max(window.innerWidth, 1));

      const score =
        visibleArea *
        playingBoost *
        interactedBoost *
        previewPenalty *
        durationBoost *
        ytMainBoost *
        modalBoost *
        centerBoost;
      if (score > bestScore) {
        bestScore = score;
        best = v;
      }
    }
    return best;
  }

  let observedVideoEl = null;
  const videoResizeObserver =
    typeof ResizeObserver === "function"
      ? new ResizeObserver(() => schedulePositionUpdate())
      : null;

  function updatePosition() {
    if (document.hidden) return;
    if (location.href !== lastHref) handleRouteChange();
    if (!showFloatingBar || !document.body || document.fullscreenElement) {
      if (hostEl) hostEl.style.display = "none";
      if (fileHostEl) fileHostEl.style.display = "none";
      return;
    }

    const v = findPrimaryVideo();
    activeVideo = v;
    if (videoResizeObserver && v !== observedVideoEl) {
      if (observedVideoEl) videoResizeObserver.unobserve(observedVideoEl);
      if (v) videoResizeObserver.observe(v);
      observedVideoEl = v;
    }

    if (!v) {
      if (hostEl && !dropdownOpen) hostEl.style.display = "none";
      updateFileCapsuleVisibility();
      return;
    }

    const { focused } = splitFocusedAndOtherMedia(v, sortedMedia);
    const candidate = focused[0];
    if (!candidate) {
      if (hostEl && !dropdownOpen) hostEl.style.display = "none";
      updateFileCapsuleVisibility();
      return;
    }

    ensureShadowHost();
    if (!hostEl) return;
    const rect = v.getBoundingClientRect();
    const top = Math.max(10, Math.min(window.innerHeight - 48, rect.top + 14));
    const right = Math.max(12, window.innerWidth - rect.right + 14);

    hostEl.style.top = `${top}px`;
    hostEl.style.right = `${right}px`;
    hostEl.style.left = "auto";
    hostEl.style.display = "block";
    if (fileHostEl) fileHostEl.style.display = "none";

    const label = shadow.getElementById("pk-label");
    if (label && !label.textContent.includes("✓") && !label.textContent.includes("发送")) {
      label.textContent = candidate.badge ? `下载当前 · ${candidate.badge}` : "下载当前视频";
    }
  }

  // Track exact clicked / playing video
  const markInteractedVideo = (target) => {
    if (!target) return;
    let v = target.tagName === "VIDEO" ? target : target.closest?.("video");
    if (!v && typeof target.closest === "function") {
      const box = target.closest(
        "#movie_player, ytd-player, .html5-video-player, ytd-reel-video-renderer, .xgplayer, .bpx-player-container, [data-e2e='feed-active-video'], [role='dialog'], article"
      );
      if (box) v = box.querySelector("video");
    }
    if (v && v.tagName === "VIDEO") {
      lastInteractedVideo = v;
      lastInteractedAt = Date.now();
      dismissedVideos.delete(v);
      updatePosition();
    }
  };
  document.addEventListener("play", (e) => markInteractedVideo(e.target), true);
  document.addEventListener("playing", (e) => markInteractedVideo(e.target), true);
  document.addEventListener("seeking", (e) => markInteractedVideo(e.target), true);
  document.addEventListener(
    "volumechange",
    (e) => {
      if (e.target?.tagName === "VIDEO" && !e.target.muted) markInteractedVideo(e.target);
    },
    true
  );
  document.addEventListener("pointerdown", (e) => markInteractedVideo(e.target), true);
  document.addEventListener("fullscreenchange", updatePosition);

  // ---------------------------------------------------------------------------
  // 5. Smart File / Cloud-Drive Capture (Lanzou, GitHub, Magnet) + Floating Capsule
  // ---------------------------------------------------------------------------
  const CAPSULE_ELIGIBLE_EXT_RE =
    /\.(exe|msi|zip|rar|7z|tar|gz|xz|bz2|zst|iso|img|dmg|pkg|deb|rpm|appimage|apk|torrent)(\?|$|#)/i;

  function extractPageCloudFileName(doc) {
    if (!doc) return "";
    try {
      const host = doc.location?.hostname || "";
      if (!CLOUD_DOWNLOAD_HOST_RE.test(host)) return "";
      const selectors = [
        ".b",
        "#file_name",
        ".file-name",
        ".filename",
        ".d2",
        ".n_box_3fn",
        ".md",
        "h1",
      ];
      for (const sel of selectors) {
        const txt = doc.querySelector(sel)?.textContent?.trim() || "";
        if (txt && txt.length <= 140 && /\.[a-z0-9]{2,6}$/i.test(txt)) {
          return txt;
        }
      }
      const rawTitle = String(doc.title || "")
        .replace(/\s*[-|_·—]\s*(蓝奏云|蓝奏|lanzou|网盘|免费高速下载).*$/i, "")
        .trim();
      if (rawTitle && rawTitle.length <= 140 && !GENERIC_BTN_LABEL_RE.test(rawTitle)) {
        if (/\.[a-z0-9]{2,6}$/i.test(rawTitle) || rawTitle.length >= 4) {
          return rawTitle;
        }
      }
    } catch {
      // cross-origin frame access ignored
    }
    return "";
  }

  function guessFileNameForLink(href, anchorEl) {
    try {
      const u = new URL(href, location.href);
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
      const dlAttr = anchorEl?.getAttribute?.("download")?.trim() || "";
      if (dlAttr && dlAttr.toLowerCase() !== "download") {
        return dlAttr;
      }
      if (CLOUD_DOWNLOAD_HOST_RE.test(location.hostname) || isCloudRedirectDownload(href)) {
        const localName = extractPageCloudFileName(document);
        if (localName) return localName;
        if (!IS_TOP_FRAME) {
          try {
            const topName = extractPageCloudFileName(window.top.document);
            if (topName) return topName;
          } catch {
            // cross-origin top
          }
        }
      }
      const seg = decodeURIComponent((u.pathname.split("/").pop() || "").trim());
      if (
        seg &&
        /\.[a-z0-9]{2,6}$/i.test(seg) &&
        !/\.(html?|php|aspx?|jsp)$/i.test(seg) &&
        !/^[0-9a-f]{24,}\.[a-z0-9]{2,6}$/i.test(seg)
      ) {
        return seg;
      }
    } catch {
      // ignore
    }
    return "";
  }

  function classifyFileLink(href, anchorEl) {
    const empty = { matched: false, kind: "", isMagnet: false, priority: 0, capsuleEligible: false };
    if (!href) return empty;
    const low = href.toLowerCase();
    if (low.startsWith("javascript:") || low.startsWith("#") || low.startsWith("mailto:")) {
      return empty;
    }
    if (low.startsWith("magnet:?")) {
      return { matched: true, kind: "Magnet 磁力", isMagnet: true, priority: 90, capsuleEligible: true };
    }
    if (low.startsWith("thunder://")) {
      return { matched: true, kind: "迅雷链接", isMagnet: true, priority: 86, capsuleEligible: true };
    }
    if (!/^https?:\/\//i.test(href)) return empty;

    // Never hijack HTML/JS redirect gateways (e.g. Lanzou developer4.lanrar.com/file/?...) in userscript;
    // those require browser JS execution + 302 redirect (captured automatically by the PikRush standalone browser extension!).
    if (
      /^https?:\/\/[^/]*(?:\.lanrar\.com\/file\/|lanzou[a-z0-9]*\.com\/file\/|\.woozooo\.com\/file\/)/i.test(
        href
      )
    ) {
      return empty;
    }

    if (CLOUD_DIRECT_DOWNLOAD_RE.test(href)) {
      const isWebGet = /webgetstore\.com/i.test(href);
      const isNvidia = /nvidia\.(?:cn|com)/i.test(href);
      const isGithub = /github\.com\/.*\/releases\/download\/|objects\.githubusercontent\.com/i.test(href);
      return {
        matched: true,
        kind: isWebGet ? "蓝奏云真实直链" : isNvidia ? "NVIDIA 驱动" : isGithub ? "GitHub 直链" : "高速直链",
        isMagnet: false,
        priority: isWebGet ? 100 : isNvidia ? 98 : 95,
        capsuleEligible: true,
      };
    }

    if (anchorEl?.hasAttribute?.("download")) {
      return { matched: true, kind: "文件直链", isMagnet: false, priority: 92, capsuleEligible: true };
    }

    if (FILE_EXT_RE.test(href)) {
      return {
        matched: true,
        kind: "文件直链",
        isMagnet: false,
        priority: 82,
        capsuleEligible: CAPSULE_ELIGIBLE_EXT_RE.test(href),
      };
    }

    return empty;
  }

  let lastRelayedFileSig = "";

  function scanFileLinks() {
    if (!document.body) return;
    const found = [];
    const seen = new Set();

    for (const a of document.querySelectorAll("a[href]")) {
      const href = a.href || a.getAttribute("href") || "";
      if (!href || seen.has(href)) continue;
      const info = classifyFileLink(href, a);
      if (!info.matched || !info.capsuleEligible) continue;
      seen.add(href);

      const rawBtnText = (a.textContent || "").replace(/\s+/g, " ").trim().slice(0, 40);
      const guessed = guessFileNameForLink(href, a);
      const label =
        rawBtnText && guessed && GENERIC_BTN_LABEL_RE.test(rawBtnText)
          ? `${rawBtnText} · ${guessed}`
          : guessed || rawBtnText || href.split("/").pop()?.split("?")[0] || "高速下载链接";

      found.push({
        url: href,
        fileName: guessed || "",
        btnText: rawBtnText || "",
        label,
        kind: info.kind,
        isMagnet: info.isMagnet,
        priority: info.priority + (/极速|高速|电信|联通/.test(rawBtnText) ? 2 : 0),
        referer: location.href,
      });
      if (found.length >= 25) break;
    }

    if (!IS_TOP_FRAME) {
      if (found.length > 0) {
        const sig = found.map((f) => `${f.url}|${f.label}`).join(";");
        if (sig !== lastRelayedFileSig) {
          lastRelayedFileSig = sig;
          try {
            window.top.postMessage(
              { __pikrushFileLinks: true, frameHref: location.href, items: found },
              "*"
            );
          } catch {
            // ignore
          }
        }
      }
      return;
    }

    mergeDiscoveredFileLinks(found);
  }

  function mergeDiscoveredFileLinks(items) {
    if (!Array.isArray(items) || items.length === 0) return;
    const topCloudName = extractPageCloudFileName(document);
    let changed = false;

    for (const raw of items) {
      if (!raw || !raw.url) continue;
      const fileName = raw.fileName || topCloudName || "";
      const label =
        raw.btnText && fileName && GENERIC_BTN_LABEL_RE.test(raw.btnText)
          ? `${raw.btnText} · ${fileName}`
          : raw.label || fileName || raw.url;
      const entry = {
        ...raw,
        fileName,
        label,
      };
      const existing = fileLinksMap.get(entry.url);
      if (
        !existing ||
        entry.priority > existing.priority ||
        (entry.fileName && !existing.fileName) ||
        entry.label !== existing.label
      ) {
        fileLinksMap.set(entry.url, entry);
        changed = true;
      }
    }

    if (changed) {
      sortedFileLinks = Array.from(fileLinksMap.values()).sort((a, b) => b.priority - a.priority);
      updateFileCapsuleVisibility();
      if (fileDropdownOpen) renderFileDropdown();
    }
  }

  if (IS_TOP_FRAME) {
    window.addEventListener("message", (event) => {
      const data = event.data;
      if (!data || typeof data !== "object") return;
      if (data.__pikrushToast && data.message) {
        showToast(String(data.message), Boolean(data.isError));
      } else if (data.__pikrushFileLinks && Array.isArray(data.items)) {
        mergeDiscoveredFileLinks(data.items);
      }
    });
  }

  async function triggerFileDownload(item, labelEl) {
    const oldText = labelEl ? labelEl.textContent : "";
    if (labelEl) labelEl.textContent = "唤起 PikRush...";

    const res = await sendToPikRush({
      url: item.url,
      fileName: item.fileName || undefined,
      referer: item.referer || location.href,
      origin: location.origin,
      isMediaStream: false,
      focusWindow: true,
      promptConfirm: !item.isMagnet,
    });

    if (res.ok) {
      if (labelEl) labelEl.textContent = "✓ 已唤起确认窗";
      showToast(
        item.isMagnet
          ? "⚡ 已自动发送磁力链接到 PikRush"
          : "⚡ 已自动弹出 PikRush 黑金高速下载确认窗"
      );
    } else {
      if (labelEl) labelEl.textContent = "请先启动 PikRush";
      showToast("未检测到 PikRush 客户端，请先打开桌面端 PikRush", true);
    }

    setTimeout(() => {
      if (labelEl) labelEl.textContent = oldText || "PikRush 接管下载";
    }, 2200);
  }

  // Pure DOM Black-Gold Floating File Download Capsule (ZERO innerHTML!)
  function ensureFileShadowHost() {
    if (!IS_TOP_FRAME || fileHostEl || !document.documentElement) return;
    fileHostEl = document.createElement("div");
    fileHostEl.id = "pikrush-file-bar-host";
    fileHostEl.style.cssText =
      "position:fixed;right:22px;bottom:22px;z-index:2147483645;display:none;pointer-events:auto;font-family:-apple-system,BlinkMacSystemFont,'PingFang SC','Microsoft YaHei',sans-serif;";
    fileShadow = fileHostEl.attachShadow({ mode: "open" });

    const styleEl = document.createElement("style");
    styleEl.textContent = SHADOW_CSS;
    fileShadow.appendChild(styleEl);

    const capsule = document.createElement("div");
    capsule.className = "capsule";

    const btnMain = document.createElement("button");
    btnMain.className = "btn-main";
    btnMain.id = "pk-file-best";
    btnMain.title = "一键唤起 PikRush 黑金客户端高速下载当前页面资源";
    btnMain.appendChild(createBoltSvg());

    const labelSpan = document.createElement("span");
    labelSpan.id = "pk-file-label";
    labelSpan.textContent = "PikRush 接管下载";
    btnMain.appendChild(labelSpan);

    const btnToggle = document.createElement("button");
    btnToggle.className = "btn-icon";
    btnToggle.id = "pk-file-toggle";
    btnToggle.title = "查看本页全部可下载链接";
    btnToggle.textContent = "▾";

    const btnClose = document.createElement("button");
    btnClose.className = "btn-icon btn-close";
    btnClose.id = "pk-file-close";
    btnClose.title = "隐藏当前页悬浮窗";
    btnClose.textContent = "×";

    capsule.appendChild(btnMain);
    capsule.appendChild(btnToggle);
    capsule.appendChild(btnClose);

    const dropdown = document.createElement("div");
    dropdown.className = "dropdown drop-up";
    dropdown.id = "pk-file-dropdown";

    fileShadow.appendChild(capsule);
    fileShadow.appendChild(dropdown);

    btnMain.addEventListener("click", (e) => {
      e.stopPropagation();
      if (sortedFileLinks[0]) triggerFileDownload(sortedFileLinks[0], labelSpan);
    });

    btnToggle.addEventListener("click", (e) => {
      e.stopPropagation();
      fileDropdownOpen = !fileDropdownOpen;
      renderFileDropdown();
    });

    btnClose.addEventListener("click", (e) => {
      e.stopPropagation();
      fileBarDismissed = true;
      fileDropdownOpen = false;
      fileHostEl.style.display = "none";
    });

    document.documentElement.appendChild(fileHostEl);
  }

  function renderFileDropdown() {
    if (!fileShadow) return;
    const dd = fileShadow.getElementById("pk-file-dropdown");
    if (!fileDropdownOpen) {
      dd.classList.remove("open");
      return;
    }
    dd.classList.add("open");
    dd.replaceChildren();

    const hdr = document.createElement("div");
    hdr.className = "dd-header";
    const hdrSpan = document.createElement("span");
    hdrSpan.textContent = `⚡ 已嗅探本页高速下载链接（${sortedFileLinks.length}）`;
    hdr.appendChild(hdrSpan);
    dd.appendChild(hdr);

    sortedFileLinks.slice(0, 10).forEach((item, idx) => {
      const row = document.createElement("div");
      row.className = "dd-item";

      const info = document.createElement("div");
      info.className = "dd-info";

      const badges = document.createElement("div");
      badges.className = "dd-badges";

      const qBadge = document.createElement("span");
      qBadge.className = "q-badge";
      qBadge.textContent = `${idx === 0 ? "★ 推荐 · " : ""}${item.kind || "高速直链"}`;
      badges.appendChild(qBadge);

      const titleEl = document.createElement("div");
      titleEl.className = "dd-title";
      titleEl.title = item.url;
      titleEl.textContent = item.label || item.fileName || item.url;

      info.appendChild(badges);
      info.appendChild(titleEl);

      const dlBtn = document.createElement("button");
      dlBtn.className = "dd-dl-btn";
      dlBtn.textContent = "下载";
      dlBtn.addEventListener("click", (e) => {
        e.stopPropagation();
        triggerFileDownload(item, dlBtn);
      });

      row.appendChild(info);
      row.appendChild(dlBtn);
      dd.appendChild(row);
    });
  }

  function updateFileCapsuleVisibility() {
    if (!IS_TOP_FRAME) return;
    const videoBarVisible = Boolean(hostEl && hostEl.style.display === "block");
    if (
      !showFloatingBar ||
      fileBarDismissed ||
      videoBarVisible ||
      document.fullscreenElement ||
      sortedFileLinks.length === 0
    ) {
      if (fileHostEl && !fileDropdownOpen) fileHostEl.style.display = "none";
      return;
    }

    ensureFileShadowHost();
    if (!fileHostEl || !fileShadow) return;
    fileHostEl.style.display = "block";

    const best = sortedFileLinks[0];
    const label = fileShadow.getElementById("pk-file-label");
    if (label && !label.textContent.includes("✓") && !label.textContent.includes("唤起")) {
      const shortName = (best.fileName || best.label || "").slice(0, 22);
      label.textContent = shortName ? `PikRush 下载 · ${shortName}` : "PikRush 接管下载";
    }
  }

  // Intercept JS window.open() downloads (Lanzou & cloud-drive redirect buttons!)
  const origWinOpen = typeof win.open === "function" ? win.open.bind(win) : null;
  if (origWinOpen) {
    win.open = function (url, ...rest) {
      try {
        if (interceptLinks && bridgeOnline && url) {
          const targetUrl = new URL(String(url), location.href).href;
          const info = classifyFileLink(targetUrl, null);
          if (info.matched) {
            const guessed = guessFileNameForLink(targetUrl, null);
            sendToPikRush({
              url: targetUrl,
              fileName: guessed || undefined,
              referer: location.href,
              origin: location.origin,
              isMediaStream: false,
              focusWindow: true,
              promptConfirm: !info.isMagnet,
            }).then((res) => {
              if (res.ok) {
                showToast(
                  info.isMagnet
                    ? "⚡ 已自动发送磁力链接到 PikRush"
                    : "⚡ 已自动弹出 PikRush 黑金高速下载确认窗"
                );
              } else {
                origWinOpen(targetUrl, ...rest);
              }
            });
            return null;
          }
        }
      } catch {
        // fall through
      }
      return origWinOpen(url, ...rest);
    };
  }

  // Intercept programmatic detached <a href="...">.click() triggers used by cloud drives
  const origAnchorClick = win.HTMLAnchorElement?.prototype?.click;
  if (typeof origAnchorClick === "function") {
    win.HTMLAnchorElement.prototype.click = function (...args) {
      try {
        if (interceptLinks && bridgeOnline && this.href && !this.isConnected) {
          const info = classifyFileLink(this.href, this);
          if (info.matched) {
            const guessed = guessFileNameForLink(this.href, this);
            const href = this.href;
            sendToPikRush({
              url: href,
              fileName: guessed || undefined,
              referer: location.href,
              origin: location.origin,
              isMediaStream: false,
              focusWindow: true,
              promptConfirm: !info.isMagnet,
            }).then((res) => {
              if (res.ok) {
                showToast("⚡ 已自动弹出 PikRush 黑金高速下载确认窗");
              } else {
                origAnchorClick.apply(this, args);
              }
            });
            return;
          }
        }
      } catch {
        // fall through
      }
      return origAnchorClick.apply(this, args);
    };
  }

  // Capture user clicks on download links / Lanzou buttons / magnet links
  document.addEventListener(
    "click",
    async (e) => {
      const path = e.composedPath();
      if (dropdownOpen && !path.includes(hostEl)) {
        dropdownOpen = false;
        renderDropdown();
      }
      if (fileDropdownOpen && !path.includes(fileHostEl)) {
        fileDropdownOpen = false;
        renderFileDropdown();
      }
      if (!interceptLinks || e.defaultPrevented || e.button !== 0 || e.ctrlKey || e.metaKey || e.altKey) {
        return;
      }
      const anchor = e.target?.closest?.("a[href]");
      if (!anchor) return;
      const href = anchor.href || anchor.getAttribute("href") || "";
      if (!href) return;

      const info = classifyFileLink(href, anchor);
      if (!info.matched) return;

      e.preventDefault();
      e.stopPropagation();

      const guessed = guessFileNameForLink(href, anchor);
      const res = await sendToPikRush({
        url: href,
        fileName: guessed || undefined,
        referer: location.href,
        origin: location.origin,
        isMediaStream: false,
        focusWindow: true,
        promptConfirm: !info.isMagnet,
      });

      if (res.ok) {
        showToast(
          info.isMagnet
            ? "⚡ 已自动发送磁力链接到 PikRush"
            : "⚡ 已自动弹出 PikRush 黑金高速下载确认窗"
        );
      } else if (origWinOpen && !info.isMagnet) {
        origWinOpen(href, "_blank");
      } else {
        location.href = href;
      }
    },
    true
  );

  // ---------------------------------------------------------------------------
  // 6. Tampermonkey / ScriptCat Menu Controls
  // ---------------------------------------------------------------------------
  if (IS_TOP_FRAME && typeof GM_registerMenuCommand === "function") {
    GM_registerMenuCommand(
      `${showFloatingBar ? "✓ 已开启" : "✗ 已关闭"} 网页视频与文件悬浮下载条`,
      () => {
        showFloatingBar = !showFloatingBar;
        GM_setValue("showFloatingBar", showFloatingBar);
        if (!showFloatingBar) {
          if (hostEl) hostEl.style.display = "none";
          if (fileHostEl) fileHostEl.style.display = "none";
        } else {
          updatePosition();
          updateFileCapsuleVisibility();
        }
        showToast(showFloatingBar ? "已开启网页悬浮下载条" : "已关闭网页悬浮下载条");
      }
    );

    GM_registerMenuCommand(
      `${interceptLinks ? "✓ 已开启" : "✗ 已关闭"} 自动接管网盘/文件/磁力链点击`,
      () => {
        interceptLinks = !interceptLinks;
        GM_setValue("interceptLinks", interceptLinks);
        showToast(interceptLinks ? "已开启自动接管下载点击" : "已关闭自动接管下载点击");
      }
    );

    GM_registerMenuCommand("🔍 检测 PikRush 客户端连接状态", async () => {
      const ping = await bridgeRequest("GET", "/api/ping");
      bridgeOnline = Boolean(ping.ok);
      if (ping.ok) {
        const eng = ping.data?.bt_engine === "aria2" ? "aria2 加密引擎" : "DHT 引擎";
        showToast(`✓ PikRush v${ping.data?.version || "1.0.1"} 已连接（${eng}）`);
      } else {
        showToast("未连接到 PikRush 桌面端，请确认客户端正在运行", true);
      }
    });
  }

  let posRafPending = false;
  const schedulePositionUpdate = () => {
    if (posRafPending || document.hidden) return;
    posRafPending = true;
    requestAnimationFrame(() => {
      posRafPending = false;
      updatePosition();
    });
  };

  const startPolling = () => {
    refreshBridgeStatus(true);
    let linkScanTimer = null;
    const scheduleScan = () => {
      if (document.hidden || linkScanTimer) return;
      linkScanTimer = setTimeout(() => {
        linkScanTimer = null;
        if (!document.hidden) {
          scanPageGlobals();
          scanFileLinks();
        }
      }, 650);
    };

    setTimeout(() => {
      if (!document.hidden) {
        scanPageGlobals();
        scanFileLinks();
        updatePosition();
      }
    }, 350);

    if (document.body && typeof MutationObserver === "function") {
      const mo = new MutationObserver((mutations) => {
        if (document.hidden) return;
        let sawDomChange = false;
        let sawVideo = false;
        for (let i = 0; i < mutations.length; i++) {
          const added = mutations[i].addedNodes;
          for (let j = 0; j < added.length; j++) {
            const n = added[j];
            if (n.nodeType !== 1) continue;
            if (n.tagName === "VIDEO" || (n.querySelector && n.querySelector("video"))) {
              sawVideo = true;
            }
            if (n.tagName === "A" || n.childElementCount > 0) {
              sawDomChange = true;
            }
            if (sawVideo && sawDomChange) break;
          }
          if (sawVideo && sawDomChange) break;
        }
        if (sawVideo) schedulePositionUpdate();
        if (sawDomChange) scheduleScan();
      });
      mo.observe(document.body, { childList: true, subtree: true });
    }

    document.addEventListener("visibilitychange", () => {
      if (!document.hidden) {
        refreshBridgeStatus(false);
        scheduleScan();
        schedulePositionUpdate();
      }
    });
    document.addEventListener("play", schedulePositionUpdate, true);
    document.addEventListener("loadedmetadata", schedulePositionUpdate, true);
    window.addEventListener("scroll", schedulePositionUpdate, { passive: true });
    window.addEventListener("resize", schedulePositionUpdate, { passive: true });

    // Visibility-aware heartbeat: skips background tabs and avoids reflows on non-video pages
    setInterval(() => {
      if (document.hidden) return;
      if (location.href !== lastHref) {
        handleRouteChange();
        scheduleScan();
        schedulePositionUpdate();
        return;
      }
      if (activeVideo || sortedMedia.length > 0 || document.getElementsByTagName("video").length > 0) {
        updatePosition();
      }
    }, 1500);

    setInterval(() => {
      if (!document.hidden) {
        refreshBridgeStatus(false);
      }
    }, 8000);
  };

  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", startPolling);
  } else {
    startPolling();
  }
})();
