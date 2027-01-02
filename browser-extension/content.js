// PikRush Content Script v0.7.0 (ISOLATED world)
// - 100% Trusted Types CSP compliant (ZERO innerHTML!) so YouTube never blocks the Black-Gold floating capsule
// - Native YouTube 4K/2K/1080P/720P/M4A player support with instant SPA navigation tracking
// - Precisely locks onto the ACTIVE / CLICKED / PLAYING <video> on multi-video feeds (Douyin, Bilibili, etc.)
// - IDM/MDM-aligned file capsule: routes HTML redirect gateways through browser so onDeterminingFilename catches real CDN URLs!

(function () {
  if (window.__PIKRUSH_CONTENT_READY__) return;
  window.__PIKRUSH_CONTENT_READY__ = true;

  const IS_TOP_FRAME = (() => {
    try {
      return window.self === window.top;
    } catch {
      return false;
    }
  })();

  const FILE_EXT_RE =
    /\.(exe|msi|zip|rar|7z|tar|gz|xz|bz2|zst|iso|img|dmg|pkg|deb|rpm|appimage|apk|mp4|mkv|mov|avi|flv|webm|mp3|flac|wav|m4a|pdf|torrent)(\?|$|#)/i;
  const CAPSULE_ELIGIBLE_EXT_RE =
    /\.(exe|msi|zip|rar|7z|tar|gz|xz|bz2|zst|iso|img|dmg|pkg|deb|rpm|appimage|apk|torrent)(\?|$|#)/i;
  const CLOUD_DIRECT_DOWNLOAD_RE =
    /(?:^https?:\/\/[^/]*(?:\.webgetstore\.com\/|objects\.githubusercontent\.com\/|github\.com\/[^/]+\/[^/]+\/releases\/download\/|\.nvidia\.(?:cn|com)\/.*driverdownloads\/confirmation\.php))|(?:[?&](?:fn|attname|filename)=[^&]+\.[a-z0-9]{2,6}(?:&|$))|(?:response-content-disposition=attachment)/i;
  const CLOUD_DOWNLOAD_HOST_RE =
    /(?:^|\.)(?:lanzou[a-z0-9]*\.com|lanrar\.com|woozooo\.com|lanzn\.com|123pan\.(?:com|cn)|ctfile\.com|feijix\.com)$/i;
  const DOWNLOAD_BTN_TEXT_RE =
    /^(?:极速下载|普通下载|备用下载|高速下载|立即下载|直接下载|本地下载|电信下载|联通下载|移动下载|电信线路|联通线路|移动线路|点击下载|免费下载|下载文件|原速下载|电信高速|联通高速|移动高速|Direct\s*Download|Download\s*Now)$/i;
  const GENERIC_BTN_LABEL_RE =
    /^(?:极速下载|普通下载|备用下载|高速下载|立即下载|直接下载|本地下载|电信下载|联通下载|移动下载|点击下载|免费下载|下载|download|click here)$/i;

  let tabMediaItems = [];
  let myFrameId = null;
  let activeVideoHint = null;
  let lastReportedStateSig = "";
  let showFloatingBar = true;
  let autoInterceptDownloads = true;
  let dismissedVideos = new WeakSet();
  let activeVideo = null;
  let lastInteractedVideo = null;
  let lastInteractedAt = 0;
  let lastHref = location.href;
  let dropdownOpen = false;
  let showOtherVideos = false;
  let hostEl = null;
  let shadow = null;

  // File-page Black-Gold floating capsule state
  const fileLinksMap = new Map();
  let sortedFileLinks = [];
  let fileBarDismissed = false;
  let fileDropdownOpen = false;
  let fileHostEl = null;
  let fileShadow = null;
  let lastRelayedFileSig = "";

  const iconUrl = chrome.runtime.getURL("icons/icon32.png");

  const SHADOW_CSS = `
    * { box-sizing: border-box; }
    .capsule {
      display: inline-flex;
      align-items: center;
      height: 32px;
      background: rgba(12, 12, 15, 0.93);
      backdrop-filter: blur(10px);
      border: 1px solid rgba(212, 175, 55, 0.58);
      border-radius: 8px;
      box-shadow: 0 6px 22px rgba(0, 0, 0, 0.58), 0 0 0 1px rgba(212, 175, 55, 0.14);
      overflow: hidden;
      color: #f5f0e6;
      user-select: none;
    }
    .btn-main {
      display: inline-flex;
      align-items: center;
      gap: 6px;
      height: 100%;
      padding: 0 11px 0 8px;
      border: none;
      background: linear-gradient(135deg, #f3da8a 0%, #d4af37 55%, #b0881f 100%);
      color: #120e05;
      font-size: 12px;
      font-weight: 700;
      cursor: pointer;
      white-space: nowrap;
      max-width: 270px;
      overflow: hidden;
      text-overflow: ellipsis;
    }
    .btn-main:hover { filter: brightness(1.08); }
    .btn-main img { width: 17px; height: 17px; border-radius: 4px; flex-shrink: 0; }
    .btn-icon {
      display: inline-flex;
      align-items: center;
      justify-content: center;
      width: 28px;
      height: 100%;
      border: none;
      border-left: 1px solid rgba(212, 175, 55, 0.25);
      background: transparent;
      color: #ebd07c;
      font-size: 12px;
      cursor: pointer;
    }
    .btn-icon:hover { background: rgba(212, 175, 55, 0.18); color: #fff; }
    .btn-close:hover { background: rgba(220, 53, 53, 0.85); color: #fff; }
    .dropdown {
      display: none;
      position: absolute;
      top: 38px;
      right: 0;
      width: 356px;
      max-height: 360px;
      overflow-y: auto;
      background: #101014;
      border: 1px solid rgba(212, 175, 55, 0.45);
      border-radius: 10px;
      box-shadow: 0 16px 40px rgba(0, 0, 0, 0.76);
      padding: 8px;
      color: #f5f0e6;
    }
    .dropdown.drop-up { top: auto; bottom: 38px; }
    .dropdown.open { display: block; }
    .dd-header {
      display: flex;
      align-items: center;
      justify-content: space-between;
      padding: 2px 4px 8px;
      border-bottom: 1px solid rgba(212, 175, 55, 0.18);
      margin-bottom: 6px;
      font-size: 11.5px;
      color: #ebd07c;
      font-weight: 600;
    }
    .dd-empty {
      font-size: 12px;
      color: #a8a090;
      padding: 8px 4px;
    }
    .dd-item {
      display: flex;
      align-items: center;
      justify-content: space-between;
      gap: 8px;
      padding: 7px 8px;
      border-radius: 7px;
      border: 1px solid transparent;
      background: #17171d;
      margin-bottom: 5px;
    }
    .dd-item:hover {
      border-color: rgba(212, 175, 55, 0.4);
      background: #1e1d24;
    }
    .dd-info { min-width: 0; flex: 1; }
    .dd-badges { display: flex; align-items: center; gap: 5px; margin-bottom: 3px; flex-wrap: wrap; }
    .q-badge {
      font-size: 10.5px;
      font-weight: 700;
      padding: 1px 6px;
      border-radius: 4px;
      background: rgba(212, 175, 55, 0.18);
      color: #f3da8a;
      border: 1px solid rgba(212, 175, 55, 0.35);
    }
    .q-size { font-size: 10.5px; color: #a8a090; }
    .dd-title {
      font-size: 11.5px;
      color: #e6dfd1;
      white-space: nowrap;
      overflow: hidden;
      text-overflow: ellipsis;
    }
    .dd-dl-btn {
      height: 26px;
      padding: 0 9px;
      border-radius: 6px;
      border: none;
      background: linear-gradient(135deg, #f3da8a, #d4af37);
      color: #120e05;
      font-size: 11px;
      font-weight: 700;
      cursor: pointer;
      flex-shrink: 0;
    }
    .dd-dl-btn:hover { filter: brightness(1.08); }
    .dd-others-toggle {
      width: 100%;
      margin-top: 4px;
      padding: 6px 8px;
      border-radius: 6px;
      border: 1px dashed rgba(212, 175, 55, 0.28);
      background: rgba(255, 255, 255, 0.03);
      color: #a8a090;
      font-size: 11px;
      cursor: pointer;
      text-align: center;
    }
    .dd-others-toggle:hover {
      color: #ebd07c;
      border-color: rgba(212, 175, 55, 0.5);
    }
  `;

  chrome.runtime.sendMessage({ type: "GET_SETTINGS" }, (s) => {
    if (s) {
      if (typeof s.showFloatingBar === "boolean") showFloatingBar = s.showFloatingBar;
      if (typeof s.autoInterceptDownloads === "boolean") autoInterceptDownloads = s.autoInterceptDownloads;
      if (!showFloatingBar) {
        if (hostEl) hostEl.style.display = "none";
        if (fileHostEl) fileHostEl.style.display = "none";
      }
    }
  });

  chrome.runtime.sendMessage({ type: "GET_TAB_MEDIA" }, (resp) => {
    if (resp?.ok) {
      if (typeof resp.frameId === "number") myFrameId = resp.frameId;
      if (Array.isArray(resp.items)) {
        tabMediaItems = resp.items;
        refreshFloatingUI();
      }
    }
  });

  // Track the exact video the user clicks, seeks, unmutes, or starts playing (highest accuracy on multi-video pages!)
  const markInteractedVideo = (target) => {
    if (!target) return;
    let v = target.tagName === "VIDEO" ? target : target.closest?.("video");
    if (!v && typeof target.closest === "function") {
      const playerBox = target.closest(
        "#movie_player, ytd-player, .html5-video-player, ytd-reel-video-renderer, .xgplayer, .bpx-player-container, [data-e2e='feed-active-video'], [role='dialog'], article"
      );
      if (playerBox) v = playerBox.querySelector("video");
    }
    if (v && v.tagName === "VIDEO") {
      lastInteractedVideo = v;
      lastInteractedAt = Date.now();
      dismissedVideos.delete(v);
      try {
        window.postMessage({ __pikrush: true, type: "PIKRUSH_QUERY_ACTIVE_VIDEO" }, "*");
      } catch {
        // ignore
      }
      updatePosition();
    }
  };

  document.addEventListener("play", (e) => markInteractedVideo(e.target), true);
  document.addEventListener("playing", (e) => markInteractedVideo(e.target), true);
  document.addEventListener("seeking", (e) => markInteractedVideo(e.target), true);
  document.addEventListener("volumechange", (e) => {
    if (e.target?.tagName === "VIDEO" && !e.target.muted) markInteractedVideo(e.target);
  }, true);
  document.addEventListener("pointerdown", (e) => markInteractedVideo(e.target), true);

  window.addEventListener("yt-navigate-finish", () => {
    handleRouteChange();
    setTimeout(refreshFloatingUI, 350);
  });
  window.addEventListener("yt-page-data-updated", () => {
    setTimeout(refreshFloatingUI, 250);
  });

  // Receive tagged media discoveries & MAIN-world active video hints from page_hook.js AND file links from child iframes
  window.addEventListener("message", (event) => {
    const data = event.data;
    if (!data || typeof data !== "object") return;
    if (IS_TOP_FRAME && data.__pikrushExtFileLinks && Array.isArray(data.items)) {
      mergeDiscoveredFileLinks(data.items);
      return;
    }
    if (event.source !== window || !data.__pikrush) return;
    if (data.type === "PIKRUSH_ROUTE_CHANGE") {
      handleRouteChange();
      return;
    }
    if (data.type === "PIKRUSH_ACTIVE_VIDEO_HINT" && data.hint) {
      activeVideoHint = data.hint;
      refreshFloatingUI();
      return;
    }
    if (data.type === "PIKRUSH_PAGE_MEDIA" && Array.isArray(data.items)) {
      chrome.runtime.sendMessage({ type: "REPORT_PAGE_MEDIA", items: data.items }, () => {
        chrome.runtime.sendMessage({ type: "GET_TAB_MEDIA" }, (resp) => {
          if (resp?.ok) {
            if (typeof resp.frameId === "number") myFrameId = resp.frameId;
            if (Array.isArray(resp.items)) {
              tabMediaItems = resp.items;
              refreshFloatingUI();
            }
          }
        });
      });
    }
  });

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
    chrome.runtime.sendMessage({ type: "PAGE_ROUTE_CHANGED", url: location.href }, () => {
      setTimeout(() => {
        scanFileLinks();
        refreshFloatingUI();
      }, 250);
    });
  }

  chrome.runtime.onMessage.addListener((msg, _sender, sendResponse) => {
    if (msg.type === "TAB_MEDIA_UPDATED" && Array.isArray(msg.items)) {
      tabMediaItems = msg.items;
      refreshFloatingUI();
    } else if (msg.type === "SETTINGS_UPDATED" && msg.settings) {
      showFloatingBar = msg.settings.showFloatingBar !== false;
      autoInterceptDownloads = msg.settings.autoInterceptDownloads !== false;
      if (!showFloatingBar) {
        if (hostEl) hostEl.style.display = "none";
        if (fileHostEl) fileHostEl.style.display = "none";
      } else {
        updatePosition();
        updateFileCapsuleVisibility();
      }
    } else if (msg.type === "SCAN_PAGE_LINKS") {
      scanFileLinks();
      sendResponse({ ok: true, links: scanDownloadablePageLinks() });
      return true;
    } else if (msg.type === "GET_ACTIVE_VIDEO_MEDIA") {
      const v = findPrimaryVideo();
      const split = splitFocusedAndOtherMedia(v, tabMediaItems);
      sendResponse({ ok: true, focused: split.focused, others: split.others });
      return true;
    }
  });

  function formatBytes(bytes) {
    if (!bytes || bytes <= 0) return "";
    const units = ["B", "KB", "MB", "GB"];
    const i = Math.min(Math.floor(Math.log(bytes) / Math.log(1024)), units.length - 1);
    const v = bytes / Math.pow(1024, i);
    return `${v >= 100 ? v.toFixed(0) : v.toFixed(1)} ${units[i]}`;
  }

  function cleanDocTitle(raw) {
    return String(raw || document.title || "video")
      .replace(/^\(\d+\)\s*/, "")
      .replace(/\s*[-|_·]\s*(抖音|哔哩哔哩|bilibili|YouTube|小红书).*$/i, "")
      .replace(/[\\/:*?"<>|\r\n\t]+/g, " ")
      .replace(/\s+/g, " ")
      .trim()
      .slice(0, 75);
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

  function readYouTubeTitle(vid) {
    const domTitle =
      document
        .querySelector(
          "h1.ytd-watch-metadata yt-formatted-string, ytd-watch-metadata h1, #title h1 yt-formatted-string, .ytd-reel-player-header-renderer h2"
        )
        ?.textContent?.trim() || "";
    return cleanDocTitle(domTitle || document.title) || `YouTube_${vid}`;
  }

  function buildFallbackYouTubeItems(vid) {
    const title = readYouTubeTitle(vid);
    const canonicalUrl = `https://www.youtube.com/watch?v=${vid}`;
    const base = {
      url: canonicalUrl,
      videoId: `yt_${vid}`,
      title,
      descText: title,
      type: "youtube",
      isYoutube: true,
      isDetail: true,
      referer: location.href,
      origin: location.origin,
      pageUrl: location.href,
      sourceTag: "youtube-native",
    };
    return [
      { ...base, quality: "best", qualityRank: 9000, badge: "YouTube 最高画质 MP4" },
      { ...base, quality: "2160p", qualityRank: 8500, badge: "YouTube 4K 2160P MP4" },
      { ...base, quality: "1080p", qualityRank: 7500, badge: "YouTube 1080P 高清 MP4" },
      { ...base, quality: "720p", qualityRank: 7000, badge: "YouTube 720P MP4" },
      { ...base, quality: "audio", qualityRank: 6500, badge: "YouTube 高音质音频 M4A" },
    ];
  }

  function normalizeText(str) {
    return String(str || "")
      .replace(/[#@\s\p{P}]+/gu, "")
      .toLowerCase();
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
      isPlaying: false,
    };

    const ytId = extractYouTubeVideoId(location.href);
    if (ytId) {
      ctx.ytId = ytId;
      ctx.videoId = `yt_${ytId}`;
      ctx.caption = readYouTubeTitle(ytId);
    }

    // Extract explicit video ID from current URL (Douyin modal_id / /video/id, Bilibili BV...)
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
          const bv = u.pathname.match(/\/video\/(BV[a-zA-Z0-9]+)/i)?.[1];
          if (bv) {
            const p = u.searchParams.get("p") || "1";
            ctx.videoId = `${bv.toUpperCase()}_p${p}`;
          }
        }
      } catch {
        // ignore
      }
    }

    if (video) {
      ctx.isPlaying = !video.paused && !video.ended && video.readyState >= 2;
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

      // Walk up from active <video> ONLY up to its own slide/player boundary so we NEVER grab
      // another video's caption or ID from a parent feed list!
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
          if (txt.length >= 3) {
            ctx.caption = txt.slice(0, 120);
          }
        }
        if (hitBoundary || (ctx.videoId && ctx.caption)) break;
      }
    }

    // Merge fresh MAIN-world hint (React Fiber awemeId/bvid + xgplayer/hls.js live stream URL)
    if (activeVideoHint && Date.now() - (activeVideoHint.timestamp || 0) < 15_000) {
      if (!ctx.videoId && activeVideoHint.videoId) {
        ctx.videoId = activeVideoHint.videoId;
      }
      if (!ctx.directUrl && activeVideoHint.playUrl) {
        ctx.directUrl = activeVideoHint.playUrl;
      }
      if (!ctx.caption && activeVideoHint.title) {
        ctx.caption = activeVideoHint.title;
      }
      if (!ctx.durationSec && activeVideoHint.durationSec) {
        ctx.durationSec = activeVideoHint.durationSec;
      }
    }

    if (!ctx.caption) {
      const docT = cleanDocTitle();
      if (docT && !/^(抖音|精选|推荐|首页|bilibili|哔哩哔哩|youtube)$/i.test(docT)) {
        ctx.caption = docT;
      }
    }

    return ctx;
  }

  function stripUrlQuery(u) {
    try {
      const parsed = new URL(u);
      return parsed.origin + parsed.pathname;
    } catch {
      return u;
    }
  }

  /**
   * Collapses duplicate CDN mirrors / redundant entries of the same single video
   * so the dropdown presents a crisp 1-5 quality options instead of noisy duplicates.
   */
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
      if (
        !prev ||
        (it.score || 0) > (prev.score || 0) ||
        ((it.size || 0) > (prev.size || 0) && (it.score || 0) === (prev.score || 0))
      ) {
        seen.set(tierKey, it);
      }
    }
    return Array.from(seen.values()).sort((a, b) => (b.score || 0) - (a.score || 0));
  }

  /**
   * Core Active-Video Isolation v0.7.1:
   * Strictly locks onto ONLY the single video currently playing / focused by the user,
   * NEVER dumping unrelated recommended, preloaded, or ad videos into the selection list!
   */
  function splitFocusedAndOtherMedia(video, allItems) {
    const list = Array.isArray(allItems) ? allItems : [];
    const ctx = extractActiveVideoContext(video);
    const now = Date.now();

    const finish = (focusedRaw, othersRaw) => ({
      focused: deduplicateFocusedQualities(focusedRaw),
      others: othersRaw,
    });

    const partition = (predicate) => {
      const focused = [];
      const others = [];
      for (const item of list) {
        if (predicate(item)) focused.push(item);
        else others.push(item);
      }
      return finish(focused, others);
    };

    // Tier 0: Native YouTube active video (instant capsule even before page_hook round-trip!)
    if (ctx.ytId) {
      const ytMatch = partition((it) => it.videoId === ctx.videoId && (it.isYoutube || it.type === "youtube"));
      if (ytMatch.focused.length > 0) {
        const liveTitle = readYouTubeTitle(ctx.ytId);
        const enriched = ytMatch.focused.map((it) => ({
          ...it,
          title: it.title && !it.title.startsWith("YouTube_") ? it.title : liveTitle,
        }));
        return { focused: enriched, others: [] };
      }
      return { focused: buildFallbackYouTubeItems(ctx.ytId), others: [] };
    }

    if (list.length === 0) {
      if (ctx.directUrl) {
        return {
          focused: [
            {
              url: ctx.directUrl,
              title: ctx.caption || cleanDocTitle(),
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

    // Prefer items captured in the SAME frame when myFrameId is known
    const sameFrameList =
      myFrameId !== null ? list.filter((it) => it.frameId === myFrameId) : [];
    const framePool = sameFrameList.length > 0 ? sameFrameList : list;

    // Tier 1: Exact videoId match (Douyin modal_id / React aweme_id / Bilibili BV+p)
    if (ctx.videoId) {
      const res = partition((it) => it.videoId && it.videoId === ctx.videoId);
      if (res.focused.length > 0) return res;
    }

    // Tier 2: Active <video> has a direct http(s) currentSrc or MAIN-world player stream URL -> lock strictly to THAT stream & its HLS variants
    if (ctx.directUrl) {
      const baseActive = stripUrlQuery(ctx.directUrl);
      const exactMatch = list.find(
        (it) =>
          it.url === ctx.directUrl ||
          stripUrlQuery(it.url) === baseActive ||
          (it.masterUrl && stripUrlQuery(it.masterUrl) === baseActive)
      );
      if (exactMatch) {
        if (exactMatch.videoId) {
          return partition((it) => it.videoId === exactMatch.videoId);
        }
        const mUrl = exactMatch.masterUrl || (exactMatch.type === "hls" ? exactMatch.url : "");
        return partition(
          (it) =>
            it.url === ctx.directUrl ||
            stripUrlQuery(it.url) === baseActive ||
            (mUrl && (it.masterUrl === mUrl || it.url === mUrl))
        );
      }
      return {
        focused: [
          {
            url: ctx.directUrl,
            title: ctx.caption || cleanDocTitle(),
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

    // Tier 3: Live Streaming Activity Lock (for MSE / blob: HLS & MP4 players):
    // Pinpoints the ONE stream whose segments (.ts/.m4s/206 chunks) are actively streaming RIGHT NOW!
    const liveActive = framePool
      .filter((it) => it.lastActiveAt && now - it.lastActiveAt < 18_000 && !it.isFeedPreload)
      .sort((a, b) => {
        const recency = (b.lastActiveAt || 0) - (a.lastActiveAt || 0);
        if (Math.abs(recency) > 2500) return recency;
        return (b.activeHits || 0) - (a.activeHits || 0);
      });
    if (liveActive.length > 0) {
      const winner = liveActive[0];
      if (winner.videoId) {
        return partition((it) => it.videoId === winner.videoId);
      }
      if (winner.masterUrl) {
        return partition((it) => it.masterUrl === winner.masterUrl || it.url === winner.masterUrl);
      }
      const wBase = stripUrlQuery(winner.url);
      return partition((it) => stripUrlQuery(it.url) === wBase);
    }

    // Tier 4: Match active slide caption/title against item descText/title -> lock to SINGLE best videoId
    const normCap = normalizeText(ctx.caption);
    if (normCap.length >= 4) {
      const probe = normCap.slice(0, 18);
      const capMatches = framePool.filter((it) => {
        const nd = normalizeText(it.descText || it.title);
        return nd.length >= 4 && (nd.includes(probe) || probe.includes(nd.slice(0, 14)));
      });
      if (capMatches.length > 0) {
        const anchor = capMatches[0];
        if (anchor.videoId) return partition((it) => it.videoId === anchor.videoId);
        const mUrl = anchor.masterUrl || "";
        return partition((it) => it.url === anchor.url || (mUrl && it.masterUrl === mUrl));
      }
    }

    // Tier 5: Tight duration (±1s) & orientation match -> pick SINGLE closest/most-recent videoId
    if (ctx.durationSec >= 3) {
      const activeIsPortrait = ctx.height > ctx.width && ctx.width > 0;
      const activeIsLandscape = ctx.width > ctx.height && ctx.height > 0;
      const durMatches = framePool
        .filter((it) => {
          if (!it.durationSec || Math.abs(it.durationSec - ctx.durationSec) > 1) return false;
          if (it.width > 0 && it.height > 0) {
            if (activeIsPortrait && it.width > it.height) return false;
            if (activeIsLandscape && it.height > it.width) return false;
          }
          return true;
        })
        .sort((a, b) => {
          const dDiff =
            Math.abs((a.durationSec || 0) - ctx.durationSec) -
            Math.abs((b.durationSec || 0) - ctx.durationSec);
          if (dDiff !== 0) return dDiff;
          return (b.lastActiveAt || b.timestamp || 0) - (a.lastActiveAt || a.timestamp || 0);
        });
      if (durMatches.length > 0) {
        const bestMatch = durMatches[0];
        if (bestMatch.videoId) {
          return partition((it) => it.videoId === bestMatch.videoId);
        }
        const mUrl = bestMatch.masterUrl || "";
        return partition((it) => it.url === bestMatch.url || (mUrl && it.masterUrl === mUrl));
      }
    }

    // Tier 6: Strict SINGLE-video fallback (NEVER dump all .m3u8s or feed preloads into focused!)
    const nonPreload = framePool.filter((it) => !it.isFeedPreload);
    const curUrlItems = (nonPreload.length > 0 ? nonPreload : framePool).filter(
      (it) => it.pageUrl === location.href
    );
    const pool = curUrlItems.length > 0 ? curUrlItems : nonPreload.length > 0 ? nonPreload : framePool;
    const detailItem = pool.find((it) => it.isDetail);
    const anchor =
      detailItem ||
      [...pool].sort(
        (a, b) => (b.lastActiveAt || b.timestamp || 0) - (a.lastActiveAt || a.timestamp || 0)
      )[0];
    if (!anchor) return { focused: [], others: list };
    if (anchor.videoId) {
      return partition((it) => it.videoId === anchor.videoId);
    }
    if (anchor.masterUrl) {
      return partition((it) => it.masterUrl === anchor.masterUrl || it.url === anchor.masterUrl);
    }
    const anchorBase = stripUrlQuery(anchor.url);
    return partition((it) => stripUrlQuery(it.url) === anchorBase);
  }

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
      // ignore cross-origin access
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
      if (dlAttr && dlAttr.toLowerCase() !== "download") return dlAttr;

      if (CLOUD_DOWNLOAD_HOST_RE.test(location.hostname) || CLOUD_DIRECT_DOWNLOAD_RE.test(href)) {
        const localName = extractPageCloudFileName(document);
        if (localName) return localName;
        if (!IS_TOP_FRAME) {
          try {
            const topName = extractPageCloudFileName(window.top.document);
            if (topName) return topName;
          } catch {
            // cross-origin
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
    const empty = {
      matched: false,
      kind: "",
      isMagnet: false,
      isRedirectGateway: false,
      priority: 0,
      capsuleEligible: false,
    };
    if (!href) return empty;
    const low = href.toLowerCase();
    if (low.startsWith("javascript:") || low.startsWith("#") || low.startsWith("mailto:")) {
      return empty;
    }
    if (low.startsWith("magnet:?")) {
      return {
        matched: true,
        kind: "Magnet 磁力",
        isMagnet: true,
        isRedirectGateway: false,
        priority: 90,
        capsuleEligible: true,
      };
    }
    if (low.startsWith("thunder://")) {
      return {
        matched: true,
        kind: "迅雷链接",
        isMagnet: true,
        isRedirectGateway: false,
        priority: 86,
        capsuleEligible: true,
      };
    }
    if (!/^https?:\/\//i.test(href)) return empty;

    // Lanzou / cloud HTML-JS jump gateways: MUST be opened by browser first so browser resolves
    // the 2.65 KB JS jump -> 302 real CDN URL, then background.js onDeterminingFilename intercepts it!
    if (/^https?:\/\/[^/]*(?:\.lanrar\.com\/file\/|lanzou[a-z0-9]*\.com\/file\/|\.woozooo\.com\/file\/)/i.test(href)) {
      return {
        matched: true,
        kind: "蓝奏云高速直链",
        isMagnet: false,
        isRedirectGateway: true,
        priority: 100,
        capsuleEligible: true,
      };
    }

    if (CLOUD_DIRECT_DOWNLOAD_RE.test(href)) {
      const isWebGet = /webgetstore\.com/i.test(href);
      const isNvidia = /nvidia\.(?:cn|com)/i.test(href);
      const isGithub = /github\.com\/.*\/releases\/download\/|objects\.githubusercontent\.com/i.test(href);
      return {
        matched: true,
        kind: isWebGet ? "蓝奏云真实直链" : isNvidia ? "NVIDIA 驱动" : isGithub ? "GitHub 直链" : "高速直链",
        isMagnet: false,
        isRedirectGateway: false,
        priority: isWebGet ? 100 : isNvidia ? 98 : 95,
        capsuleEligible: true,
      };
    }

    if (anchorEl?.hasAttribute?.("download")) {
      return {
        matched: true,
        kind: "文件直链",
        isMagnet: false,
        isRedirectGateway: false,
        priority: 92,
        capsuleEligible: true,
      };
    }

    if (FILE_EXT_RE.test(href)) {
      return {
        matched: true,
        kind: "文件直链",
        isMagnet: false,
        isRedirectGateway: false,
        priority: 82,
        capsuleEligible: CAPSULE_ELIGIBLE_EXT_RE.test(href),
      };
    }

    const onCloudHost =
      CLOUD_DOWNLOAD_HOST_RE.test(location.hostname) || /^\/fn\b/i.test(location.pathname);
    if (onCloudHost) {
      const btnText = (anchorEl?.textContent || "").replace(/\s+/g, " ").trim();
      const isNavNoise = /(?:login|register|vip|pay|help|about|account|mydisk|share|report)/i.test(href);
      if (!isNavNoise && (DOWNLOAD_BTN_TEXT_RE.test(btnText) || /\/file\/\?/i.test(href))) {
        return {
          matched: true,
          kind: "蓝奏云高速直链",
          isMagnet: false,
          isRedirectGateway: true,
          priority: 99,
          capsuleEligible: true,
        };
      }
    }

    return empty;
  }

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
        isRedirectGateway: Boolean(info.isRedirectGateway),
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
              { __pikrushExtFileLinks: true, frameHref: location.href, items: found },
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
      const entry = { ...raw, fileName, label };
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

  function scanDownloadablePageLinks() {
    const seen = new Set();
    const out = [];

    for (const item of sortedFileLinks) {
      if (seen.has(item.url)) continue;
      seen.add(item.url);
      out.push({
        url: item.url,
        label: item.label,
        fileName: item.fileName || undefined,
        kind: item.kind,
      });
    }

    for (const a of document.querySelectorAll("a[href]")) {
      const href = a.href || a.getAttribute("href") || "";
      if (!href || seen.has(href)) continue;
      const info = classifyFileLink(href, a);
      if (!info.matched) continue;

      seen.add(href);
      const guessed = guessFileNameForLink(href, a);
      const label =
        guessed ||
        (a.textContent || "").trim().slice(0, 65) ||
        href.split("/").pop()?.split("?")[0] ||
        href.slice(0, 50);
      out.push({ url: href, label, fileName: guessed || undefined, kind: info.kind });
      if (out.length >= 60) break;
    }
    return out;
  }

  // Pure DOM builder (ZERO innerHTML -> 100% Trusted Types CSP compliant on YouTube!)
  function ensureShadowHost() {
    if (hostEl || !document.documentElement) return;
    hostEl = document.createElement("div");
    hostEl.id = "pikrush-video-bar-host";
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
    btnMain.title = "一键发送当前播放视频的最高画质到 PikRush 下载";

    const img = document.createElement("img");
    img.src = iconUrl;
    img.alt = "";
    btnMain.appendChild(img);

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
      const { focused } = splitFocusedAndOtherMedia(activeVideo, tabMediaItems);
      triggerYoutubePrewarm(focused[0]);
    });

    btnMain.addEventListener("click", (e) => {
      e.stopPropagation();
      const { focused } = splitFocusedAndOtherMedia(activeVideo, tabMediaItems);
      if (focused[0]) triggerDownload(focused[0], labelSpan);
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

  function triggerDownload(item, labelEl) {
    const oldText = labelEl ? labelEl.textContent : "";
    if (labelEl) labelEl.textContent = "发送中...";

    const ext =
      item.quality === "audio" ? "m4a" : item.type === "webm" ? "webm" : "mp4";
    chrome.runtime.sendMessage(
      {
        type: "SEND_TO_PIKRUSH",
        url: item.url,
        audioUrl: item.audioUrl || undefined,
        quality: item.quality || undefined,
        fileName: item.title || cleanDocTitle(),
        ext,
        referer: item.referer || location.href,
        origin: item.origin || location.origin,
        isMediaStream: true,
        focusWindow: false,
      },
      (resp) => {
        if (resp?.ok) {
          if (labelEl) {
            labelEl.textContent = "✓ 已发至 PikRush";
            setTimeout(() => {
              if (labelEl) labelEl.textContent = oldText || "下载当前视频";
            }, 2200);
          }
        } else {
          if (!item.isYoutube && item.type !== "youtube" && item.type !== "hls" && !item.audioUrl) {
            chrome.runtime.sendMessage({
              type: "FALLBACK_BROWSER_DOWNLOAD",
              url: item.url,
              fileName: item.title || cleanDocTitle(),
            });
            if (labelEl) labelEl.textContent = "客户端未开·已用浏览器下";
          } else {
            if (labelEl) labelEl.textContent = "请先启动 PikRush 客户端";
          }
          setTimeout(() => {
            if (labelEl) labelEl.textContent = oldText || "下载当前视频";
          }, 2600);
        }
      }
    );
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
      triggerDownload(item, dlBtn);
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

    const { focused, others } = splitFocusedAndOtherMedia(activeVideo, tabMediaItems);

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
    chrome.runtime.sendMessage(
      {
        type: "PREWARM_YOUTUBE",
        url: top.url,
        quality: top.quality || "best",
        referer: location.href,
      },
      () => {
        void chrome.runtime.lastError;
      }
    );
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
    const { focused } = splitFocusedAndOtherMedia(activeVideo, tabMediaItems);
    const best = focused[0];
    scheduleAutoYoutubePrewarm(best);
    const label = shadow.getElementById("pk-label");
    if (label && !label.textContent.includes("✓") && !label.textContent.includes("发送")) {
      label.textContent = best?.badge ? `下载当前 · ${best.badge}` : "下载当前视频";
    }
    if (dropdownOpen) renderDropdown();
    updatePosition();
  }

  function scoreVideoElement(v) {
    const now = Date.now();
    const cx = window.innerWidth / 2;
    const cy = window.innerHeight / 2;
    const rect = v.getBoundingClientRect();
    if (rect.width < 180 || rect.height < 100) return 0;
    const visW = Math.max(0, Math.min(rect.right, window.innerWidth) - Math.max(rect.left, 0));
    const visH = Math.max(0, Math.min(rect.bottom, window.innerHeight) - Math.max(rect.top, 0));
    if (visW < 140 || visH < 85) return 0;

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

    return (
      visibleArea *
      playingBoost *
      interactedBoost *
      previewPenalty *
      durationBoost *
      ytMainBoost *
      modalBoost *
      centerBoost
    );
  }

  function findPrimaryVideo() {
    const videos = Array.from(document.querySelectorAll("video"));
    let best = null;
    let bestScore = 0;

    for (const v of videos) {
      if (dismissedVideos.has(v)) continue;
      const score = scoreVideoElement(v);
      if (score > bestScore) {
        bestScore = score;
        best = v;
      }
    }
    return best;
  }

  function reportActiveStateToBackground(video, focused, others) {
    const hasVideo = Boolean(video);
    const isPlaying = Boolean(video && !video.paused && !video.ended && video.readyState >= 2);
    const unmuted = Boolean(video && !video.muted && video.volume > 0);
    const score = video ? Math.round(scoreVideoElement(video)) : 0;
    const topUrl = focused?.[0]?.url || "";
    const sig = `${hasVideo}|${isPlaying}|${unmuted}|${topUrl}|${focused?.length || 0}`;
    if (sig === lastReportedStateSig) return;
    lastReportedStateSig = sig;
    chrome.runtime
      .sendMessage({
        type: "REPORT_ACTIVE_VIDEO_STATE",
        state: {
          hasVideo,
          isPlaying,
          unmuted,
          score,
          focused: (focused || []).slice(0, 6),
          others: (others || []).slice(0, 12),
        },
      })
      .catch(() => {});
  }

  function triggerFileDownload(item, labelEl) {
    const oldText = labelEl ? labelEl.textContent : "";

    // For HTML/JS redirect gateways (e.g. Lanzou developer4.lanrar.com/file/?...), let the browser
    // execute the jump page -> 302 redirect; background.js onDeterminingFilename immediately intercepts
    // the REAL final binary CDN URL (e.g. exe2.webgetstore.com/...exe?fn=..., 45.4 MB)!
    if (item.isRedirectGateway) {
      if (labelEl) labelEl.textContent = "解析真实直链中...";
      window.open(item.url, "_blank", "noopener,noreferrer");
      setTimeout(() => {
        if (labelEl) labelEl.textContent = oldText || "PikRush 接管下载";
      }, 2200);
      return;
    }

    if (labelEl) labelEl.textContent = "唤起 PikRush...";

    chrome.runtime.sendMessage(
      {
        type: "SEND_TO_PIKRUSH",
        url: item.url,
        fileName: item.fileName || undefined,
        referer: item.referer || location.href,
        origin: location.origin,
        isMediaStream: false,
        focusWindow: true,
        promptConfirm: !item.isMagnet,
      },
      (resp) => {
        if (resp?.ok) {
          if (labelEl) labelEl.textContent = "✓ 已唤起确认窗";
        } else {
          if (labelEl) labelEl.textContent = "请先启动 PikRush";
        }
        setTimeout(() => {
          if (labelEl) labelEl.textContent = oldText || "PikRush 接管下载";
        }, 2200);
      }
    );
  }

  // Pure DOM Black-Gold Floating File Download Capsule (ZERO innerHTML -> Trusted Types safe!)
  function ensureFileShadowHost() {
    if (!IS_TOP_FRAME || fileHostEl || !document.documentElement) return;
    fileHostEl = document.createElement("div");
    fileHostEl.id = "pikrush-ext-file-bar-host";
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

    const img = document.createElement("img");
    img.src = iconUrl;
    img.alt = "";
    btnMain.appendChild(img);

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
    if (
      label &&
      !label.textContent.includes("✓") &&
      !label.textContent.includes("唤起") &&
      !label.textContent.includes("解析")
    ) {
      const shortName = (best.fileName || best.label || "").slice(0, 22);
      label.textContent = shortName ? `PikRush 下载 · ${shortName}` : "PikRush 接管下载";
    }
  }

  let observedVideoEl = null;
  const videoResizeObserver =
    typeof ResizeObserver === "function"
      ? new ResizeObserver(() => schedulePositionUpdate())
      : null;

  let posRafPending = false;
  function schedulePositionUpdate() {
    if (posRafPending || document.hidden) return;
    posRafPending = true;
    requestAnimationFrame(() => {
      posRafPending = false;
      updatePosition();
    });
  }

  function updatePosition() {
    if (document.hidden) return;
    if (location.href !== lastHref) handleRouteChange();
    if (!showFloatingBar || document.fullscreenElement) {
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
      reportActiveStateToBackground(null, [], tabMediaItems);
      if (hostEl && !dropdownOpen) hostEl.style.display = "none";
      updateFileCapsuleVisibility();
      return;
    }

    const { focused, others } = splitFocusedAndOtherMedia(v, tabMediaItems);
    reportActiveStateToBackground(v, focused, others);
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

  document.addEventListener(
    "click",
    (e) => {
      const path = e.composedPath();
      if (dropdownOpen && !path.includes(hostEl)) {
        dropdownOpen = false;
        renderDropdown();
      }
      if (fileDropdownOpen && !path.includes(fileHostEl)) {
        fileDropdownOpen = false;
        renderFileDropdown();
      }
      if (
        !autoInterceptDownloads ||
        e.defaultPrevented ||
        e.button !== 0 ||
        e.ctrlKey ||
        e.metaKey ||
        e.altKey
      ) {
        return;
      }
      const anchor = e.target?.closest?.("a[href]");
      if (!anchor) return;
      const href = anchor.href || anchor.getAttribute("href") || "";
      if (!href) return;

      const info = classifyFileLink(href, anchor);
      // ONLY hijack magnet:? / thunder:// on click!
      // NEVER hijack http(s) clicks here — let Chrome/Edge execute any JS/WAF jump & 302 redirect first
      // (e.g. Lanzou developer4.lanrar.com/file/?... -> exe2.webgetstore.com/...exe?fn=..., 45.4 MB),
      // then background.js chrome.downloads.onDeterminingFilename intercepts the REAL binary download!
      if (!info.matched || !info.isMagnet) return;

      e.preventDefault();
      e.stopPropagation();

      chrome.runtime.sendMessage(
        {
          type: "SEND_TO_PIKRUSH",
          url: href,
          referer: location.href,
          origin: location.origin,
          isMediaStream: false,
          focusWindow: true,
          promptConfirm: false,
        },
        (resp) => {
          if (!resp?.ok) {
            location.href = href;
          }
        }
      );
    },
    true
  );

  // Event-driven DOM observation (replaces continuous setInterval scanning on idle text pages)
  let linkScanTimer = null;
  function scheduleLinkScan() {
    if (document.hidden || linkScanTimer) return;
    linkScanTimer = setTimeout(() => {
      linkScanTimer = null;
      if (!document.hidden) scanFileLinks();
    }, 650);
  }

  function startDomObserver() {
    if (!document.body || typeof MutationObserver !== "function") return;
    const mo = new MutationObserver((mutations) => {
      if (document.hidden) return;
      let sawAnchorOrContainer = false;
      let sawVideo = false;
      for (let i = 0; i < mutations.length; i++) {
        const added = mutations[i].addedNodes;
        for (let j = 0; j < added.length; j++) {
          const n = added[j];
          if (n.nodeType !== 1) continue;
          const tag = n.tagName;
          if (tag === "VIDEO") {
            sawVideo = true;
          } else if (tag === "A") {
            sawAnchorOrContainer = true;
          } else if (n.childElementCount > 0) {
            if (!sawVideo && n.querySelector && n.querySelector("video")) sawVideo = true;
            sawAnchorOrContainer = true;
          }
          if (sawVideo && sawAnchorOrContainer) break;
        }
        if (sawVideo && sawAnchorOrContainer) break;
      }
      if (sawVideo) schedulePositionUpdate();
      if (sawAnchorOrContainer && IS_TOP_FRAME) scheduleLinkScan();
    });
    mo.observe(document.body, { childList: true, subtree: true });
  }

  if (document.body) {
    startDomObserver();
  } else {
    document.addEventListener("DOMContentLoaded", startDomObserver, { once: true });
  }

  document.addEventListener("fullscreenchange", schedulePositionUpdate);
  document.addEventListener("visibilitychange", () => {
    if (!document.hidden) {
      schedulePositionUpdate();
      if (IS_TOP_FRAME) scheduleLinkScan();
    }
  });
  // React immediately to video play/loadedmetadata/resize events (capture phase catches shadow/nested videos)
  document.addEventListener("play", schedulePositionUpdate, true);
  document.addEventListener("loadedmetadata", schedulePositionUpdate, true);

  window.addEventListener("scroll", schedulePositionUpdate, { passive: true });
  window.addEventListener("resize", schedulePositionUpdate, { passive: true });
  setTimeout(() => {
    if (!document.hidden) {
      scanFileLinks();
      updatePosition();
    }
  }, 350);

  // Lightweight visibility-aware heartbeat: zero reflows on background tabs or non-video article pages
  setInterval(() => {
    if (document.hidden) return;
    if (location.href !== lastHref) {
      handleRouteChange();
      scheduleLinkScan();
      schedulePositionUpdate();
      return;
    }
    if (activeVideo || tabMediaItems.length > 0 || document.getElementsByTagName("video").length > 0) {
      updatePosition();
    }
  }, 1500);
})();
