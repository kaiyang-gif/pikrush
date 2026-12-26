// ==UserScript==
// @name         PikRush 黑金视频嗅探与高速下载助手（免开发者模式）
// @namespace    https://github.com/kaiyang-gif/pikrush
// @version      0.6.0
// @description  无需开启浏览器开发者模式！精准锁定当前正在播放/点开的视频最高画质（彻底过滤推荐流杂音），支持抖音无水印原画、B站 4K DASH 音画合并、HLS m3u8、MP4，并自动接管磁力与文件链接至 PikRush 客户端。
// @author       PikRush
// @match        *://*/*
// @updateURL    https://raw.githubusercontent.com/kaiyang-gif/pikrush/main/userscript/pikrush-helper.user.js
// @downloadURL  https://raw.githubusercontent.com/kaiyang-gif/pikrush/main/userscript/pikrush-helper.user.js
// @grant        GM_xmlhttpRequest
// @grant        GM_getValue
// @grant        GM_setValue
// @grant        GM_registerMenuCommand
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

  const BRIDGE_BASE = "http://127.0.0.1:16889";
  const FILE_EXT_RE =
    /\.(exe|msi|zip|rar|7z|tar|gz|xz|iso|dmg|deb|rpm|apk|mp4|mkv|mov|avi|flv|webm|mp3|flac|wav|pdf|torrent)(\?|$|#)/i;

  let showFloatingBar = GM_getValue("showFloatingBar", true);
  let interceptLinks = GM_getValue("interceptLinks", true);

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

  async function sendToPikRush({
    url,
    audioUrl,
    fileName,
    ext,
    referer,
    origin,
    isMediaStream = false,
    focusWindow = false,
  }) {
    const cleanUrl = normalizeSpecialUrl(url);
    const headers = {
      "User-Agent": navigator.userAgent,
    };

    // Only attach Referer / Origin / Cookie for video streams or same-site links;
    // never leak page cookies/Origin onto third-party CDNs like NVIDIA Akamai!
    if (isMediaStream) {
      headers.Referer = referer || location.href;
      headers.Origin = origin || location.origin;
      if (document.cookie) headers.Cookie = document.cookie;
    } else if (/^https?:\/\//i.test(cleanUrl) && sameRootSite(cleanUrl, location.href)) {
      headers.Referer = referer || location.href;
      if (document.cookie) headers.Cookie = document.cookie;
    }

    const payload = {
      source: cleanUrl,
      file_name: fileName ? sanitizeFileName(fileName, ext) : undefined,
      start_immediately: true,
      headers,
      audio_url: audioUrl || undefined,
      focus_window: focusWindow,
    };

    return bridgeRequest("POST", "/api/tasks", payload);
  }

  // ---------------------------------------------------------------------------
  // 2. Luxury Black-Gold Toast Notification
  // ---------------------------------------------------------------------------
  function showToast(message, isError = false) {
    if (!document.documentElement) return;
    if (!toastHost) {
      toastHost = document.createElement("div");
      toastHost.id = "pikrush-toast-host";
      toastHost.style.cssText =
        "position:fixed;right:20px;bottom:20px;z-index:2147483647;pointer-events:none;font-family:-apple-system,BlinkMacSystemFont,'PingFang SC','Microsoft YaHei',sans-serif;";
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
  // 3. Tagged Highest-Resolution Media Sniffer + Active-Video Isolation
  // ---------------------------------------------------------------------------
  function cleanTitle(raw) {
    return String(raw || document.title || "")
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

  function extractBilibiliVideoId() {
    const bv = location.pathname.match(/\/video\/(BV[a-zA-Z0-9]+)/i)?.[1];
    const p = new URLSearchParams(location.search).get("p") || "1";
    if (bv) return `${bv.toUpperCase()}_p${p}`;
    const ep = location.pathname.match(/\/bangumi\/play\/(ep\d+|ss\d+)/i)?.[1];
    return ep ? ep.toLowerCase() : "";
  }

  function scoreMedia(item) {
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
      const key = `${raw.videoId || ""}|${raw.url}|${raw.height || 0}|${raw.audioUrl || ""}`;
      const existing = mediaMap.get(key);
      const entry = {
        ...raw,
        badge: buildBadge(raw),
        score: scoreMedia(raw),
        timestamp: Date.now(),
      };
      if (!existing || entry.score > existing.score || (entry.isDetail && !existing.isDetail)) {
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
        scanDouyinObject(obj[k], depth + 1, isDetailCtx);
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
    for (const [k, v] of mediaMap.entries()) {
      if (!v.videoId && v.pageUrl && v.pageUrl !== location.href) {
        mediaMap.delete(k);
      }
    }
    sortedMedia = Array.from(mediaMap.values()).sort((a, b) => b.score - a.score);
    setTimeout(refreshFloatingUI, 250);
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

  function scanPageGlobals() {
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
      if (src && /^https?:\/\//i.test(src)) {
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

  function extractActiveVideoContext(video) {
    const ctx = {
      videoId: "",
      caption: "",
      directUrl: "",
      durationSec: 0,
      width: 0,
      height: 0,
    };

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

    if (video) {
      if (video.currentSrc && /^https?:\/\//i.test(video.currentSrc)) {
        ctx.directUrl = video.currentSrc;
      }
      if (Number.isFinite(video.duration) && video.duration > 0) {
        ctx.durationSec = Math.round(video.duration);
      }
      ctx.width = video.videoWidth || 0;
      ctx.height = video.videoHeight || 0;

      let cur = video.parentElement;
      for (let depth = 0; cur && depth < 10; depth++, cur = cur.parentElement) {
        if (!ctx.videoId) {
          const attrId =
            cur.getAttribute?.("data-e2e-vid") ||
            cur.getAttribute?.("data-aweme-id") ||
            cur.dataset?.e2eVid ||
            cur.dataset?.awemeId;
          if (attrId && /^\d{10,}$/.test(attrId)) {
            ctx.videoId = attrId;
          }
        }
        if (!ctx.caption) {
          const descEl = cur.querySelector?.(
            '[data-e2e="video-desc"], [data-e2e="detail-video-info"], .video-info-detail, h1'
          );
          const txt = descEl?.textContent?.trim() || "";
          if (txt.length >= 3) ctx.caption = txt.slice(0, 120);
        }
        if (ctx.videoId && ctx.caption) break;
      }
    }

    if (!ctx.caption) {
      const docT = cleanTitle(document.title);
      if (docT && !/^(抖音|精选|推荐|首页|bilibili|哔哩哔哩)$/i.test(docT)) {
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

  function splitFocusedAndOtherMedia(video, allItems) {
    const list = Array.isArray(allItems) ? allItems : [];
    const ctx = extractActiveVideoContext(video);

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

    const partition = (pred) => {
      const focused = [];
      const others = [];
      for (const it of list) {
        if (pred(it)) focused.push(it);
        else others.push(it);
      }
      return { focused, others };
    };

    if (ctx.videoId) {
      const r = partition((it) => it.videoId && it.videoId === ctx.videoId);
      if (r.focused.length > 0) return r;
    }

    if (ctx.directUrl) {
      const base = stripUrlQuery(ctx.directUrl);
      const r = partition((it) => it.url === ctx.directUrl || stripUrlQuery(it.url) === base);
      if (r.focused.length > 0) return r;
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
      const r = partition((it) => {
        const nd = normalizeText(it.descText || it.title);
        return nd.length >= 4 && (nd.includes(probe) || probe.includes(nd.slice(0, 14)));
      });
      if (r.focused.length > 0) return r;
    }

    if (ctx.durationSec >= 2) {
      const portrait = ctx.height > ctx.width && ctx.width > 0;
      const landscape = ctx.width > ctx.height && ctx.height > 0;
      const r = partition((it) => {
        if (!it.durationSec || Math.abs(it.durationSec - ctx.durationSec) > 2) return false;
        if (it.width > 0 && it.height > 0) {
          if (portrait && it.width > it.height) return false;
          if (landscape && it.height > it.width) return false;
        }
        return true;
      });
      if (r.focused.length > 0) {
        const topVid = r.focused[0].videoId;
        return topVid ? partition((it) => it.videoId === topVid) : r;
      }
    }

    const curPool = list.filter((it) => it.pageUrl === location.href);
    const pool = curPool.length > 0 ? curPool : list;
    const anchor =
      pool.find((it) => it.isDetail) ||
      [...pool].sort((a, b) => (b.timestamp || 0) - (a.timestamp || 0))[0];
    if (anchor?.videoId) {
      return partition((it) => it.videoId === anchor.videoId);
    }
    return partition((it) => it.url === anchor?.url);
  }

  // ---------------------------------------------------------------------------
  // 4. Black-Gold Floating Video Download Capsule (Shadow DOM)
  // ---------------------------------------------------------------------------
  function formatBytes(bytes) {
    if (!bytes || bytes <= 0) return "";
    const units = ["B", "KB", "MB", "GB"];
    const i = Math.min(Math.floor(Math.log(bytes) / Math.log(1024)), units.length - 1);
    const v = bytes / Math.pow(1024, i);
    return `${v >= 100 ? v.toFixed(0) : v.toFixed(1)} ${units[i]}`;
  }

  function escapeHtml(s) {
    return String(s || "")
      .replace(/&/g, "&amp;")
      .replace(/</g, "&lt;")
      .replace(/>/g, "&gt;")
      .replace(/"/g, "&quot;");
  }

  function ensureShadowHost() {
    if (hostEl || !document.documentElement) return;
    hostEl = document.createElement("div");
    hostEl.id = "pikrush-userscript-bar-host";
    hostEl.style.cssText =
      "position:fixed;z-index:2147483646;display:none;pointer-events:auto;font-family:-apple-system,BlinkMacSystemFont,'PingFang SC','Microsoft YaHei',sans-serif;";
    shadow = hostEl.attachShadow({ mode: "open" });

    shadow.innerHTML = `
      <style>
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
          display: none; position: absolute; top: 38px; right: 0; width: 350px;
          max-height: 350px; overflow-y: auto; background: #101014;
          border: 1px solid rgba(212,175,55,0.45); border-radius: 10px;
          box-shadow: 0 16px 40px rgba(0,0,0,0.75); padding: 8px; color: #f5f0e6;
        }
        .dropdown.open { display: block; }
        .dd-header {
          display: flex; align-items: center; justify-content: space-between;
          padding: 2px 4px 8px; border-bottom: 1px solid rgba(212,175,55,0.18);
          margin-bottom: 6px; font-size: 11.5px; color: #ebd07c; font-weight: 600;
        }
        .dd-item {
          display: flex; align-items: center; justify-content: space-between; gap: 8px;
          padding: 7px 8px; border-radius: 7px; border: 1px solid transparent;
          background: #17171d; margin-bottom: 5px;
        }
        .dd-item:hover { border-color: rgba(212,175,55,0.42); background: #1e1d24; }
        .dd-info { min-width: 0; flex: 1; }
        .dd-badges { display: flex; align-items: center; gap: 5px; margin-bottom: 3px; }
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
      </style>
      <div class="capsule">
        <button class="btn-main" id="pk-dl-best" title="一键发送当前播放视频的最高画质到 PikRush 客户端下载">
          <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.6" stroke-linecap="round" stroke-linejoin="round"><path d="M13 2L4 14h7l-1 8 9-12h-7l1-8z"/></svg>
          <span id="pk-label">下载当前视频</span>
        </button>
        <button class="btn-icon" id="pk-toggle-dd" title="切换当前视频清晰度">▾</button>
        <button class="btn-icon btn-close" id="pk-close" title="暂时隐藏">×</button>
      </div>
      <div class="dropdown" id="pk-dropdown"></div>
    `;

    shadow.getElementById("pk-dl-best").addEventListener("click", (e) => {
      e.stopPropagation();
      const { focused } = splitFocusedAndOtherMedia(activeVideo, sortedMedia);
      if (focused[0]) triggerVideoDownload(focused[0], shadow.getElementById("pk-label"));
    });

    shadow.getElementById("pk-toggle-dd").addEventListener("click", (e) => {
      e.stopPropagation();
      dropdownOpen = !dropdownOpen;
      renderDropdown();
    });

    shadow.getElementById("pk-close").addEventListener("click", (e) => {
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

    const ext = item.type === "webm" ? "webm" : "mp4";
    const res = await sendToPikRush({
      url: item.url,
      audioUrl: item.audioUrl || undefined,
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

  function renderDropdown() {
    if (!shadow) return;
    const dd = shadow.getElementById("pk-dropdown");
    if (!dropdownOpen) {
      dd.classList.remove("open");
      return;
    }
    dd.classList.add("open");

    const { focused, others } = splitFocusedAndOtherMedia(activeVideo, sortedMedia);
    if (focused.length === 0) {
      dd.innerHTML = `<div class="dd-header">当前播放视频</div><div style="font-size:12px;color:#a8a090;padding:8px 4px;">播放当前视频 1-2 秒后将自动锁定最高画质流...</div>`;
      return;
    }

    const renderRow = (item, key, isBest) => `
      <div class="dd-item">
        <div class="dd-info">
          <div class="dd-badges">
            <span class="q-badge">${isBest ? "★ 最高 · " : ""}${escapeHtml(item.badge || "视频")}</span>
            ${item.size > 0 ? `<span class="q-size">${formatBytes(item.size)}</span>` : ""}
            ${item.audioUrl ? `<span class="q-size">音画合并</span>` : ""}
          </div>
          <div class="dd-title" title="${escapeHtml(item.url)}">${escapeHtml(item.title || item.url)}</div>
        </div>
        <button class="dd-dl-btn" data-key="${key}">下载</button>
      </div>`;

    const allMap = new Map();
    const focusedHtml = focused
      .slice(0, 8)
      .map((item, idx) => {
        const k = `f_${idx}`;
        allMap.set(k, item);
        return renderRow(item, k, idx === 0);
      })
      .join("");

    let othersHtml = "";
    if (others.length > 0) {
      othersHtml = `<button class="dd-others-toggle" id="pk-toggle-others">${
        showOtherVideos ? "收起其他预加载视频 ▲" : `查看页面其他预加载视频 (${others.length}) ▾`
      }</button>`;
      if (showOtherVideos) {
        othersHtml += others
          .slice(0, 8)
          .map((item, idx) => {
            const k = `o_${idx}`;
            allMap.set(k, item);
            return renderRow(item, k, false);
          })
          .join("");
      }
    }

    dd.innerHTML = `
      <div class="dd-header">
        <span>🎯 已锁定当前视频（${focused.length} 个可选画质）</span>
      </div>
      ${focusedHtml}
      ${othersHtml}
    `;

    dd.querySelectorAll(".dd-dl-btn").forEach((btn) => {
      btn.addEventListener("click", (e) => {
        e.stopPropagation();
        const target = allMap.get(btn.getAttribute("data-key"));
        if (target) triggerVideoDownload(target, btn);
      });
    });

    const toggleBtn = dd.querySelector("#pk-toggle-others");
    if (toggleBtn) {
      toggleBtn.addEventListener("click", (e) => {
        e.stopPropagation();
        showOtherVideos = !showOtherVideos;
        renderDropdown();
      });
    }
  }

  function refreshFloatingUI() {
    if (location.href !== lastHref) handleRouteChange();
    if (!shadow) {
      updatePosition();
      return;
    }
    const { focused } = splitFocusedAndOtherMedia(activeVideo, sortedMedia);
    const best = focused[0];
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
      if (rect.width < 200 || rect.height < 110) continue;
      if (rect.bottom < 40 || rect.top > window.innerHeight - 40) continue;

      const area = rect.width * rect.height;
      const playingBoost = !v.paused && v.readyState >= 2 ? 4.0 : 1.0;
      const interactedBoost =
        v === lastInteractedVideo && now - lastInteractedAt < 60_000 ? 3.0 : 1.0;
      const modalBoost = v.closest?.('[role="dialog"], [class*="modal"], [class*="Modal"]')
        ? 3.0
        : 1.0;
      const vx = rect.left + rect.width / 2;
      const vy = rect.top + rect.height / 2;
      const dist = Math.hypot(vx - cx, vy - cy);
      const centerBoost = Math.max(0.5, 1.8 - dist / Math.max(window.innerWidth, 1));

      const score = area * playingBoost * interactedBoost * modalBoost * centerBoost;
      if (score > bestScore) {
        bestScore = score;
        best = v;
      }
    }
    return best;
  }

  function updatePosition() {
    if (location.href !== lastHref) handleRouteChange();
    if (!showFloatingBar || !document.body) {
      if (hostEl) hostEl.style.display = "none";
      return;
    }

    const v = findPrimaryVideo();
    activeVideo = v;

    if (!v) {
      if (hostEl && !dropdownOpen) hostEl.style.display = "none";
      return;
    }

    const { focused } = splitFocusedAndOtherMedia(v, sortedMedia);
    const candidate = focused[0];
    if (!candidate) {
      if (hostEl && !dropdownOpen) hostEl.style.display = "none";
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
        ".xgplayer, .bpx-player-container, [data-e2e='feed-active-video'], [role='dialog'], article"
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
  document.addEventListener("pointerdown", (e) => markInteractedVideo(e.target), true);

  // ---------------------------------------------------------------------------
  // 5. Smart Click Interception for Magnet / Thunder / Direct File Links
  // ---------------------------------------------------------------------------
  document.addEventListener(
    "click",
    async (e) => {
      if (dropdownOpen && !e.composedPath().includes(hostEl)) {
        dropdownOpen = false;
        renderDropdown();
      }
      if (!interceptLinks || e.defaultPrevented || e.button !== 0 || e.ctrlKey || e.metaKey || e.altKey) {
        return;
      }
      const anchor = e.target?.closest?.("a[href]");
      if (!anchor) return;
      const href = anchor.href || anchor.getAttribute("href") || "";
      if (!href) return;

      const low = href.toLowerCase();
      const isMagnet = low.startsWith("magnet:?") || low.startsWith("thunder://");
      const isDirectFile =
        /^https?:\/\//i.test(href) && (anchor.hasAttribute("download") || FILE_EXT_RE.test(href));
      if (!isMagnet && !isDirectFile) return;

      e.preventDefault();
      e.stopPropagation();

      const res = await sendToPikRush({
        url: href,
        referer: location.href,
        origin: location.origin,
        isMediaStream: false,
        focusWindow: isMagnet,
      });

      if (res.ok) {
        showToast(isMagnet ? "⚡ 已自动发送磁力链接到 PikRush" : "⚡ 已接管文件链接至 PikRush 高速下载");
      } else {
        if (isDirectFile) window.open(href, "_blank");
        else location.href = href;
      }
    },
    true
  );

  // ---------------------------------------------------------------------------
  // 6. Tampermonkey / ScriptCat Menu Controls
  // ---------------------------------------------------------------------------
  if (typeof GM_registerMenuCommand === "function") {
    GM_registerMenuCommand(
      `${showFloatingBar ? "✓ 已开启" : "✗ 已关闭"} 网页视频悬浮下载条`,
      () => {
        showFloatingBar = !showFloatingBar;
        GM_setValue("showFloatingBar", showFloatingBar);
        if (!showFloatingBar && hostEl) hostEl.style.display = "none";
        else updatePosition();
        showToast(showFloatingBar ? "已开启网页视频悬浮下载条" : "已关闭网页视频悬浮下载条");
      }
    );

    GM_registerMenuCommand(
      `${interceptLinks ? "✓ 已开启" : "✗ 已关闭"} 自动接管文件/磁力链点击`,
      () => {
        interceptLinks = !interceptLinks;
        GM_setValue("interceptLinks", interceptLinks);
        showToast(interceptLinks ? "已开启自动接管链接点击" : "已关闭自动接管链接点击");
      }
    );

    GM_registerMenuCommand("🔍 检测 PikRush 客户端连接状态", async () => {
      const ping = await bridgeRequest("GET", "/api/ping");
      if (ping.ok) {
        const eng = ping.data?.bt_engine === "aria2" ? "aria2 加密引擎" : "DHT 引擎";
        showToast(`✓ PikRush v${ping.data?.version || "0.6.0"} 已连接（${eng}）`);
      } else {
        showToast("未连接到 PikRush 桌面端，请确认客户端正在运行", true);
      }
    });
  }

  const startPolling = () => {
    setTimeout(scanPageGlobals, 500);
    setInterval(scanPageGlobals, 2500);
    window.addEventListener("scroll", updatePosition, { passive: true });
    window.addEventListener("resize", updatePosition, { passive: true });
    setInterval(updatePosition, 800);
  };

  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", startPolling);
  } else {
    startPolling();
  }
})();
