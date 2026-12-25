// ==UserScript==
// @name         PikRush 黑金视频嗅探与高速下载助手（免开发者模式）
// @namespace    https://github.com/kaiyang-gif/pikrush
// @version      0.5.0
// @description  无需开启浏览器开发者模式！自动嗅探网页最高分辨率视频（抖音无水印原画 / B站 4K DASH 音画合并 / HLS m3u8 / MP4）并接管磁力与文件链接至 PikRush 黑金桌面客户端高速下载。
// @author       PikRush
// @match        *://*/*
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

  // Per-page sniffed media map sorted by highest resolution
  const mediaMap = new Map();
  let sortedMedia = [];
  let dismissedVideos = new WeakSet();
  let activeVideo = null;
  let dropdownOpen = false;
  let hostEl = null;
  let shadow = null;
  let toastHost = null;

  // ---------------------------------------------------------------------------
  // 1. Bridge Communication via GM_xmlhttpRequest (no CORS / PNA issues)
  // ---------------------------------------------------------------------------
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

  async function sendToPikRush({ url, audioUrl, fileName, ext, referer, origin, focusWindow = false }) {
    const headers = {
      "User-Agent": navigator.userAgent,
      Referer: referer || location.href,
      Origin: origin || location.origin,
    };
    if (document.cookie) {
      headers.Cookie = document.cookie;
    }

    const payload = {
      source: url,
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
  // 3. Highest-Resolution Media Sniffer (Douyin / Bilibili / HLS / MP4)
  // ---------------------------------------------------------------------------
  function cleanTitle(raw) {
    return String(raw || document.title || "")
      .replace(/\s*[-|_·]\s*(抖音|哔哩哔哩|bilibili|YouTube).*$/i, "")
      .replace(/[\\/:*?"<>|\r\n\t]+/g, " ")
      .replace(/\s+/g, " ")
      .trim()
      .slice(0, 80);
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
    if (item.type === "hls") return "HLS 自动最高画质";
    if (item.type === "dash") return "DASH 高清";
    return "MP4 视频";
  }

  function addSniffedMedia(items) {
    let changed = false;
    for (const raw of items) {
      if (!raw || !raw.url || !/^https?:\/\//i.test(raw.url)) continue;
      if (/\.(ts|m4s|jpg|jpeg|png|webp|gif|svg|css|js|woff2?)(\?|$)/i.test(raw.url)) continue;
      const key = `${raw.url}|${raw.height || 0}|${raw.audioUrl || ""}`;
      const existing = mediaMap.get(key);
      const entry = {
        ...raw,
        badge: buildBadge(raw),
        score: scoreMedia(raw),
      };
      if (!existing || entry.score > existing.score) {
        mediaMap.set(key, entry);
        changed = true;
      }
    }
    if (mediaMap.size > 150) {
      const top = Array.from(mediaMap.entries())
        .sort((a, b) => b[1].score - a[1].score)
        .slice(0, 80);
      mediaMap.clear();
      for (const [k, v] of top) mediaMap.set(k, v);
    }
    if (changed) {
      sortedMedia = Array.from(mediaMap.values()).sort((a, b) => b.score - a.score);
      refreshFloatingUI();
    }
  }

  function scanDouyinObject(obj, depth = 0) {
    if (!obj || typeof obj !== "object" || depth > 7) return;
    if (Array.isArray(obj)) {
      for (let i = 0; i < Math.min(obj.length, 40); i++) {
        scanDouyinObject(obj[i], depth + 1);
      }
      return;
    }

    if (obj.video && (Array.isArray(obj.video.bit_rate) || obj.video.play_addr)) {
      const title = cleanTitle(obj.desc || obj.preview_title || document.title);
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
            title,
            type: "mp4",
            width,
            height,
            bitrate,
            size,
            qualityLabel: label,
            referer: location.href,
            origin: location.origin,
            sourceTag: "douyin-hd",
          });
        }
      }

      if (found.length === 0 && obj.video.play_addr?.url_list?.length) {
        const url = obj.video.play_addr.url_list.find((u) => /^https?:\/\//i.test(u));
        if (url) {
          found.push({
            url,
            title,
            type: "mp4",
            width: obj.video.width || 0,
            height: obj.video.height || 0,
            size: obj.video.play_addr.data_size || 0,
            qualityLabel: obj.video.height ? `${obj.video.height}P` : "原画",
            referer: location.href,
            origin: location.origin,
            sourceTag: "douyin-hd",
          });
        }
      }

      if (found.length > 0) addSniffedMedia(found);
      return;
    }

    for (const k of Object.keys(obj)) {
      if (
        k === "aweme_list" ||
        k === "aweme_detail" ||
        k === "data" ||
        k === "item_list" ||
        k === "aweme"
      ) {
        scanDouyinObject(obj[k], depth + 1);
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
          title,
          type: "dash",
          width: w,
          height: h,
          bitrate: v.bandwidth || 0,
          qualityLabel: label,
          referer: location.href,
          origin: location.origin,
          sourceTag: "bilibili-dash",
        });
      }
      if (items.length > 0) addSniffedMedia(items);
    } catch {
      // ignore
    }
  }

  function inspectJsonPayload(text) {
    if (!text || text.length < 40 || text.length > 6_000_000) return;
    if (
      !text.includes("bit_rate") &&
      !text.includes("play_addr") &&
      !text.includes('"dash"') &&
      !text.includes(".m3u8")
    ) {
      return;
    }
    try {
      const json = JSON.parse(text);
      scanDouyinObject(json);
      scanBilibiliPlayInfo(json);
    } catch {
      const m3u8s = text.match(/https?:\/\/[^\s"'\\<>]+\.m3u8(?:\?[^\s"'\\<>]*)?/gi);
      if (m3u8s) {
        addSniffedMedia(
          m3u8s.slice(0, 6).map((u) => ({
            url: u.replace(/\\\//g, "/"),
            title: cleanTitle(document.title),
            type: "hls",
            referer: location.href,
            origin: location.origin,
            sourceTag: "page-json",
          }))
        );
      }
    }
  }

  // Hook page fetch()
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
              sourceTag: "fetch-hls",
            },
          ]);
        } else if (ct.includes("json") || /playurl|aweme|feed|detail|video/i.test(reqUrl)) {
          res
            .clone()
            .text()
            .then(inspectJsonPayload)
            .catch(() => {});
        }
      } catch {
        // ignore
      }
      return res;
    };
  }

  // Hook page XMLHttpRequest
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
            inspectJsonPayload(this.responseText);
          }
        } catch {
          // ignore
        }
      });
      return origSend.apply(this, args);
    };
  }

  function scanPageGlobals() {
    if (win.__playinfo__) {
      scanBilibiliPlayInfo(win.__playinfo__);
    }
    try {
      const renderEl = document.getElementById("RENDER_DATA");
      if (renderEl && renderEl.textContent) {
        inspectJsonPayload(decodeURIComponent(renderEl.textContent));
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
          type: /\.m3u8(\?|$)/i.test(src) ? "hls" : "mp4",
          width: v.videoWidth || 0,
          height: v.videoHeight || 0,
          qualityLabel: v.videoHeight ? `${v.videoHeight}P` : "网页视频",
          referer: location.href,
          origin: location.origin,
          sourceTag: "dom-video",
        });
      }
      for (const s of v.querySelectorAll("source")) {
        if (s.src && /^https?:\/\//i.test(s.src)) {
          domItems.push({
            url: s.src,
            title: cleanTitle(document.title),
            type: /\.m3u8(\?|$)/i.test(s.src) ? "hls" : "mp4",
            width: v.videoWidth || 0,
            height: v.videoHeight || 0,
            referer: location.href,
            origin: location.origin,
            sourceTag: "dom-source",
          });
        }
      }
    }
    if (domItems.length > 0) addSniffedMedia(domItems);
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

  function getBestCandidateForVideo(video) {
    if (sortedMedia.length > 0) return sortedMedia[0];
    if (video && video.currentSrc && /^https?:\/\//i.test(video.currentSrc)) {
      return {
        url: video.currentSrc,
        title: cleanTitle(document.title),
        type: /\.m3u8(\?|$)/i.test(video.currentSrc) ? "hls" : "mp4",
        width: video.videoWidth || 0,
        height: video.videoHeight || 0,
        badge: video.videoHeight ? `${video.videoHeight}P` : "网页视频",
        referer: location.href,
      };
    }
    return null;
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
          display: none; position: absolute; top: 38px; right: 0; width: 340px;
          max-height: 320px; overflow-y: auto; background: #101014;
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
      </style>
      <div class="capsule">
        <button class="btn-main" id="pk-dl-best" title="一键发送最高画质视频到 PikRush 客户端下载">
          <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.6" stroke-linecap="round" stroke-linejoin="round"><path d="M13 2L4 14h7l-1 8 9-12h-7l1-8z"/></svg>
          <span id="pk-label">下载视频</span>
        </button>
        <button class="btn-icon" id="pk-toggle-dd" title="选择清晰度 / 查看所有嗅探流">▾</button>
        <button class="btn-icon btn-close" id="pk-close" title="暂时隐藏">×</button>
      </div>
      <div class="dropdown" id="pk-dropdown"></div>
    `;

    shadow.getElementById("pk-dl-best").addEventListener("click", (e) => {
      e.stopPropagation();
      const best = getBestCandidateForVideo(activeVideo);
      if (best) triggerVideoDownload(best, shadow.getElementById("pk-label"));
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
      focusWindow: false,
    });

    if (res.ok) {
      if (labelEl) labelEl.textContent = "✓ 已发至 PikRush";
      showToast(`⚡ 已发送到 PikRush 高速下载：${item.badge || "最高画质"}`);
    } else {
      if (labelEl) labelEl.textContent = "请先启动 PikRush";
      showToast("未检测到 PikRush 客户端，请先打开桌面端 PikRush", true);
    }

    setTimeout(() => {
      if (labelEl) labelEl.textContent = oldText || "下载视频";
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

    const list =
      sortedMedia.length > 0
        ? sortedMedia
        : (() => {
            const c = getBestCandidateForVideo(activeVideo);
            return c ? [c] : [];
          })();

    if (list.length === 0) {
      dd.innerHTML = `<div class="dd-header">PikRush 嗅探列表</div><div style="font-size:12px;color:#a8a090;padding:8px 4px;">播放视频几秒后将自动捕获最高画质流...</div>`;
      return;
    }

    dd.innerHTML = `
      <div class="dd-header">
        <span>已嗅探 ${list.length} 个视频流（按最高画质排序）</span>
      </div>
      ${list
        .slice(0, 12)
        .map(
          (item, idx) => `
        <div class="dd-item">
          <div class="dd-info">
            <div class="dd-badges">
              <span class="q-badge">${idx === 0 ? "★ 最高 · " : ""}${escapeHtml(item.badge || "视频")}</span>
              ${item.size > 0 ? `<span class="q-size">${formatBytes(item.size)}</span>` : ""}
              ${item.audioUrl ? `<span class="q-size">音画合并</span>` : ""}
            </div>
            <div class="dd-title" title="${escapeHtml(item.url)}">${escapeHtml(item.title || item.url)}</div>
          </div>
          <button class="dd-dl-btn" data-idx="${idx}">下载</button>
        </div>`
        )
        .join("")}
    `;

    dd.querySelectorAll(".dd-dl-btn").forEach((btn) => {
      btn.addEventListener("click", (e) => {
        e.stopPropagation();
        const idx = parseInt(btn.getAttribute("data-idx") || "0", 10);
        const target = list[idx];
        if (target) triggerVideoDownload(target, btn);
      });
    });
  }

  function refreshFloatingUI() {
    if (!shadow) {
      updatePosition();
      return;
    }
    const best = getBestCandidateForVideo(activeVideo);
    const label = shadow.getElementById("pk-label");
    if (label && !label.textContent.includes("✓") && !label.textContent.includes("发送")) {
      label.textContent = best?.badge ? `下载视频 · ${best.badge}` : "下载视频";
    }
    if (dropdownOpen) renderDropdown();
    updatePosition();
  }

  function findPrimaryVideo() {
    const videos = Array.from(document.querySelectorAll("video"));
    let best = null;
    let bestArea = 0;

    for (const v of videos) {
      if (dismissedVideos.has(v)) continue;
      const rect = v.getBoundingClientRect();
      if (rect.width < 220 || rect.height < 120) continue;
      if (rect.bottom < 40 || rect.top > window.innerHeight - 40) continue;
      const area = rect.width * rect.height;
      const playingBoost = !v.paused ? 2.5 : 1.0;
      const score = area * playingBoost;
      if (score > bestArea) {
        bestArea = score;
        best = v;
      }
    }
    return best;
  }

  function updatePosition() {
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

    const candidate = getBestCandidateForVideo(v);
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
      label.textContent = candidate.badge ? `下载视频 · ${candidate.badge}` : "下载视频";
    }
  }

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
      const isDirectFile = /^https?:\/\//i.test(href) && (anchor.hasAttribute("download") || FILE_EXT_RE.test(href));
      if (!isMagnet && !isDirectFile) return;

      e.preventDefault();
      e.stopPropagation();

      const res = await sendToPikRush({
        url: href,
        referer: location.href,
        origin: location.origin,
        focusWindow: isMagnet,
      });

      if (res.ok) {
        showToast(isMagnet ? "⚡ 已自动发送磁力链接到 PikRush" : "⚡ 已接管文件链接至 PikRush 高速下载");
      } else {
        // Fallback gracefully to browser if PikRush isn't running
        if (isDirectFile) {
          window.open(href, "_blank");
        } else {
          location.href = href;
        }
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
        showToast(`✓ PikRush v${ping.data?.version || "0.5.0"} 已连接（${eng}）`);
      } else {
        showToast("未连接到 PikRush 桌面端，请确认客户端正在运行", true);
      }
    });
  }

  // Lifecycle timers
  const startPolling = () => {
    setTimeout(scanPageGlobals, 600);
    setInterval(scanPageGlobals, 3000);
    window.addEventListener("scroll", updatePosition, { passive: true });
    window.addEventListener("resize", updatePosition, { passive: true });
    setInterval(updatePosition, 1000);
  };

  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", startPolling);
  } else {
    startPolling();
  }
})();
