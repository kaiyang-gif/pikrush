// PikRush Page Hook v0.6.0 (MAIN world)
// Extracts highest-resolution media streams tagged with exact videoId, caption, duration, and SPA URL
// so the active playing video is cleanly isolated from preloaded feed/recommended videos.

(function () {
  if (window.__PIKRUSH_PAGE_HOOK__) return;
  window.__PIKRUSH_PAGE_HOOK__ = true;

  const reported = new Set();

  function emitMedia(items) {
    const fresh = [];
    for (const it of items) {
      if (!it || !it.url || !/^https?:\/\//i.test(it.url)) continue;
      const key = `${it.videoId || ""}|${it.url}|${it.height || 0}|${it.audioUrl || ""}`;
      if (reported.has(key)) continue;
      reported.add(key);
      if (reported.size > 400) reported.clear();
      fresh.push(it);
    }
    if (fresh.length > 0) {
      window.postMessage(
        {
          __pikrush: true,
          type: "PIKRUSH_PAGE_MEDIA",
          items: fresh,
        },
        "*"
      );
    }
  }

  function cleanTitle(raw) {
    return String(raw || document.title || "")
      .replace(/\s*[-|_·]\s*(抖音|哔哩哔哩|bilibili|YouTube|小红书).*$/i, "")
      .replace(/[\\/:*?"<>|\r\n\t]+/g, " ")
      .replace(/\s+/g, " ")
      .trim()
      .slice(0, 80);
  }

  function extractBilibiliVideoId() {
    const bv = location.pathname.match(/\/video\/(BV[a-zA-Z0-9]+)/i)?.[1];
    const p = new URLSearchParams(location.search).get("p") || "1";
    if (bv) return `${bv.toUpperCase()}_p${p}`;
    const ep = location.pathname.match(/\/bangumi\/play\/(ep\d+|ss\d+)/i)?.[1];
    return ep ? ep.toLowerCase() : "";
  }

  // 1. Extract Douyin highest-resolution watermark-free MP4 tagged with exact aweme_id & duration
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
          const gear = br.gear_name || "";
          const codec = br.is_h265 === 1 ? "HEVC" : "H264";
          const label =
            height >= 2160
              ? `4K ${codec}`
              : height >= 1440
              ? `2K ${codec}`
              : height > 0
              ? `${height}P ${codec}`
              : gear || "高清";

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

      if (found.length > 0) emitMedia(found);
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

  // 2. Extract Bilibili highest-resolution DASH video + audio stream pair tagged with bvid+p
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
      if (items.length > 0) emitMedia(items);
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
        emitMedia(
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

  // Hook fetch()
  const origFetch = window.fetch;
  if (typeof origFetch === "function") {
    window.fetch = async function (...args) {
      const res = await origFetch.apply(this, args);
      try {
        const reqUrl = typeof args[0] === "string" ? args[0] : args[0]?.url || "";
        const ct = (res.headers?.get("content-type") || "").toLowerCase();
        if (ct.includes("json") || /playurl|aweme|feed|detail|video/i.test(reqUrl)) {
          res
            .clone()
            .text()
            .then((txt) => inspectJsonPayload(txt, reqUrl))
            .catch(() => {});
        }
      } catch {
        // never interfere with page
      }
      return res;
    };
  }

  // Hook XMLHttpRequest
  const origOpen = XMLHttpRequest.prototype.open;
  const origSend = XMLHttpRequest.prototype.send;
  XMLHttpRequest.prototype.open = function (method, url, ...rest) {
    this.__pikrushUrl = String(url || "");
    return origOpen.call(this, method, url, ...rest);
  };
  XMLHttpRequest.prototype.send = function (...args) {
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

  // Notify content script on SPA route changes so active video locks immediately
  const notifyRouteChange = () => {
    window.postMessage(
      { __pikrush: true, type: "PIKRUSH_ROUTE_CHANGE", href: location.href },
      "*"
    );
  };
  const origPush = history.pushState;
  const origReplace = history.replaceState;
  if (typeof origPush === "function") {
    history.pushState = function (...args) {
      const ret = origPush.apply(this, args);
      notifyRouteChange();
      return ret;
    };
  }
  if (typeof origReplace === "function") {
    history.replaceState = function (...args) {
      const ret = origReplace.apply(this, args);
      notifyRouteChange();
      return ret;
    };
  }
  window.addEventListener("popstate", notifyRouteChange);

  // Scan initial page globals (Bilibili __playinfo__, Douyin RENDER_DATA, direct HTML5 <video>)
  function scanPageGlobals() {
    if (window.__playinfo__) {
      scanBilibiliPlayInfo(window.__playinfo__);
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
    if (domItems.length > 0) emitMedia(domItems);
  }

  if (document.readyState === "loading") {
    document.addEventListener("DOMContentLoaded", () => setTimeout(scanPageGlobals, 500));
  } else {
    setTimeout(scanPageGlobals, 500);
  }
  setInterval(scanPageGlobals, 2500);
})();
