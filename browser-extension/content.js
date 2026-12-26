// PikRush Content Script v0.6.0 (ISOLATED world)
// Precisely locks onto the ACTIVE / CLICKED / PLAYING <video> so multi-video feeds
// (Douyin, Bilibili, news/video walls) ONLY show resolutions for the exact video you are watching!

(function () {
  if (window.__PIKRUSH_CONTENT_READY__) return;
  window.__PIKRUSH_CONTENT_READY__ = true;

  let tabMediaItems = [];
  let showFloatingBar = true;
  let dismissedVideos = new WeakSet();
  let activeVideo = null;
  let lastInteractedVideo = null;
  let lastInteractedAt = 0;
  let lastHref = location.href;
  let dropdownOpen = false;
  let showOtherVideos = false;
  let hostEl = null;
  let shadow = null;

  const iconUrl = chrome.runtime.getURL("icons/icon32.png");

  chrome.runtime.sendMessage({ type: "GET_SETTINGS" }, (s) => {
    if (s && typeof s.showFloatingBar === "boolean") {
      showFloatingBar = s.showFloatingBar;
      if (!showFloatingBar && hostEl) hostEl.style.display = "none";
    }
  });

  chrome.runtime.sendMessage({ type: "GET_TAB_MEDIA" }, (resp) => {
    if (resp?.ok && Array.isArray(resp.items)) {
      tabMediaItems = resp.items;
      refreshFloatingUI();
    }
  });

  // Track the exact video the user clicks or starts playing (highest accuracy on multi-video pages!)
  const markInteractedVideo = (target) => {
    if (!target) return;
    let v = target.tagName === "VIDEO" ? target : target.closest?.("video");
    if (!v && typeof target.closest === "function") {
      const playerBox = target.closest(
        ".xgplayer, .bpx-player-container, [data-e2e='feed-active-video'], [role='dialog'], article"
      );
      if (playerBox) v = playerBox.querySelector("video");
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

  // Receive tagged media discoveries & SPA route changes from page_hook.js
  window.addEventListener("message", (event) => {
    if (event.source !== window || !event.data?.__pikrush) return;
    if (event.data.type === "PIKRUSH_ROUTE_CHANGE") {
      handleRouteChange();
      return;
    }
    if (event.data.type === "PIKRUSH_PAGE_MEDIA" && Array.isArray(event.data.items)) {
      chrome.runtime.sendMessage({ type: "REPORT_PAGE_MEDIA", items: event.data.items }, () => {
        chrome.runtime.sendMessage({ type: "GET_TAB_MEDIA" }, (resp) => {
          if (resp?.ok && Array.isArray(resp.items)) {
            tabMediaItems = resp.items;
            refreshFloatingUI();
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
    // Tell background to drop stale non-cataloged network streams when moving to a brand new video URL
    chrome.runtime.sendMessage({ type: "PAGE_ROUTE_CHANGED", url: location.href }, () => {
      setTimeout(refreshFloatingUI, 250);
    });
  }

  chrome.runtime.onMessage.addListener((msg, _sender, sendResponse) => {
    if (msg.type === "TAB_MEDIA_UPDATED" && Array.isArray(msg.items)) {
      tabMediaItems = msg.items;
      refreshFloatingUI();
    } else if (msg.type === "SETTINGS_UPDATED" && msg.settings) {
      showFloatingBar = msg.settings.showFloatingBar !== false;
      if (!showFloatingBar && hostEl) hostEl.style.display = "none";
      else updatePosition();
    } else if (msg.type === "SCAN_PAGE_LINKS") {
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

  function cleanDocTitle() {
    return (document.title || "video")
      .replace(/\s*[-|_·]\s*(抖音|哔哩哔哩|bilibili|YouTube|小红书).*$/i, "")
      .replace(/[\\/:*?"<>|\r\n\t]+/g, " ")
      .trim()
      .slice(0, 75);
  }

  function normalizeText(str) {
    return String(str || "")
      .replace(/[#@\s\p{P}]+/gu, "")
      .toLowerCase();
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

    // 1. Extract explicit video ID from current URL (Douyin modal_id / /video/id, Bilibili BV...)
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

    if (video) {
      if (video.currentSrc && /^https?:\/\//i.test(video.currentSrc)) {
        ctx.directUrl = video.currentSrc;
      }
      if (Number.isFinite(video.duration) && video.duration > 0) {
        ctx.durationSec = Math.round(video.duration);
      }
      ctx.width = video.videoWidth || 0;
      ctx.height = video.videoHeight || 0;

      // Walk up from active <video> container to find active slide/modal ID or caption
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
          if (txt.length >= 3) {
            ctx.caption = txt.slice(0, 120);
          }
        }
        if (ctx.videoId && ctx.caption) break;
      }
    }

    if (!ctx.caption) {
      const docT = cleanDocTitle();
      if (docT && !/^(抖音|精选|推荐|首页|bilibili|哔哩哔哩)$/i.test(docT)) {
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
   * Core Active-Video Isolation:
   * Strictly separates streams belonging to the EXACT video you clicked / are watching
   * from preloaded background / recommended feed videos!
   */
  function splitFocusedAndOtherMedia(video, allItems) {
    const list = Array.isArray(allItems) ? allItems : [];
    const ctx = extractActiveVideoContext(video);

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

    const partition = (predicate) => {
      const focused = [];
      const others = [];
      for (const item of list) {
        if (predicate(item)) focused.push(item);
        else others.push(item);
      }
      return { focused, others };
    };

    // Tier 1: Exact videoId match (Douyin modal_id / aweme_id / Bilibili BV+p)
    if (ctx.videoId) {
      const res = partition((it) => it.videoId && it.videoId === ctx.videoId);
      if (res.focused.length > 0) return res;
    }

    // Tier 2: Active <video> has a direct http(s) currentSrc -> lock strictly to THAT URL
    if (ctx.directUrl) {
      const baseActive = stripUrlQuery(ctx.directUrl);
      const res = partition(
        (it) => it.url === ctx.directUrl || stripUrlQuery(it.url) === baseActive
      );
      if (res.focused.length > 0) return res;
      // Active video plays a direct MP4 not yet in tab list -> present ONLY it as primary!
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

    // Tier 3: Match active container caption/title against item descText/title
    const normCap = normalizeText(ctx.caption);
    if (normCap.length >= 4) {
      const probe = normCap.slice(0, 18);
      const res = partition((it) => {
        const nd = normalizeText(it.descText || it.title);
        return nd.length >= 4 && (nd.includes(probe) || probe.includes(nd.slice(0, 14)));
      });
      if (res.focused.length > 0) return res;
    }

    // Tier 4: Match active <video> exact duration & orientation (MSE/Blob player match!)
    if (ctx.durationSec >= 2) {
      const activeIsPortrait = ctx.height > ctx.width && ctx.width > 0;
      const activeIsLandscape = ctx.width > ctx.height && ctx.height > 0;
      const res = partition((it) => {
        if (!it.durationSec || Math.abs(it.durationSec - ctx.durationSec) > 2) return false;
        if (it.width > 0 && it.height > 0) {
          if (activeIsPortrait && it.width > it.height) return false;
          if (activeIsLandscape && it.height > it.width) return false;
        }
        return true;
      });
      if (res.focused.length > 0) {
        // Keep only the single highest-recency videoId group if multiple matched duration
        const topVid = res.focused[0].videoId;
        if (topVid) {
          return partition((it) => it.videoId === topVid);
        }
        return res;
      }
    }

    // Tier 5: Prefer streams tagged as detail or captured on current exact URL (most recent group)
    const curUrlItems = list.filter((it) => it.pageUrl === location.href);
    const pool = curUrlItems.length > 0 ? curUrlItems : list;
    const detailItem = pool.find((it) => it.isDetail);
    const anchor = detailItem || [...pool].sort((a, b) => (b.timestamp || 0) - (a.timestamp || 0))[0];
    if (anchor?.videoId) {
      return partition((it) => it.videoId === anchor.videoId);
    }
    return partition((it) => it.url === anchor?.url || (it.type === "hls" && it.pageUrl === location.href));
  }

  function scanDownloadablePageLinks() {
    const extRe =
      /\.(exe|msi|zip|rar|7z|tar|gz|xz|iso|dmg|deb|apk|mp4|mkv|mov|avi|flv|webm|mp3|flac|pdf|torrent)(\?|$|#)/i;
    const seen = new Set();
    const out = [];

    for (const a of document.querySelectorAll("a[href]")) {
      const href = a.href || a.getAttribute("href") || "";
      if (!href || seen.has(href)) continue;
      const low = href.toLowerCase();
      let kind = "";
      if (low.startsWith("magnet:?")) kind = "Magnet 磁力";
      else if (low.startsWith("thunder://")) kind = "迅雷链接";
      else if (extRe.test(href) && /^https?:\/\//i.test(href)) kind = "文件直链";
      else continue;

      seen.add(href);
      const label =
        (a.textContent || "").trim().slice(0, 65) ||
        href.split("/").pop()?.split("?")[0] ||
        href.slice(0, 50);
      out.push({ url: href, label, kind });
      if (out.length >= 60) break;
    }
    return out;
  }

  function ensureShadowHost() {
    if (hostEl) return;
    hostEl = document.createElement("div");
    hostEl.id = "pikrush-video-bar-host";
    hostEl.style.cssText =
      "position:fixed;z-index:2147483646;display:none;pointer-events:auto;font-family:-apple-system,BlinkMacSystemFont,'PingFang SC','Microsoft YaHei',sans-serif;";
    shadow = hostEl.attachShadow({ mode: "open" });

    shadow.innerHTML = `
      <style>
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
        }
        .btn-main:hover { filter: brightness(1.08); }
        .btn-main img { width: 17px; height: 17px; border-radius: 4px; }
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
          width: 350px;
          max-height: 350px;
          overflow-y: auto;
          background: #101014;
          border: 1px solid rgba(212, 175, 55, 0.45);
          border-radius: 10px;
          box-shadow: 0 16px 40px rgba(0, 0, 0, 0.76);
          padding: 8px;
          color: #f5f0e6;
        }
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
        .dd-badges { display: flex; align-items: center; gap: 5px; margin-bottom: 3px; }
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
      </style>
      <div class="capsule">
        <button class="btn-main" id="pk-dl-best" title="一键发送当前播放视频的最高画质到 PikRush 下载">
          <img src="${iconUrl}" alt="" />
          <span id="pk-label">下载当前视频</span>
        </button>
        <button class="btn-icon" id="pk-toggle-dd" title="切换当前视频清晰度">▾</button>
        <button class="btn-icon btn-close" id="pk-close" title="暂时隐藏">×</button>
      </div>
      <div class="dropdown" id="pk-dropdown"></div>
    `;

    shadow.getElementById("pk-dl-best").addEventListener("click", (e) => {
      e.stopPropagation();
      const { focused } = splitFocusedAndOtherMedia(activeVideo, tabMediaItems);
      if (focused[0]) triggerDownload(focused[0], shadow.getElementById("pk-label"));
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

  function triggerDownload(item, labelEl) {
    const oldText = labelEl ? labelEl.textContent : "";
    if (labelEl) labelEl.textContent = "发送中...";

    const ext = item.type === "webm" ? "webm" : "mp4";
    chrome.runtime.sendMessage(
      {
        type: "SEND_TO_PIKRUSH",
        url: item.url,
        audioUrl: item.audioUrl || undefined,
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
          if (item.type !== "hls" && !item.audioUrl) {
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

  function renderDropdown() {
    if (!shadow) return;
    const dd = shadow.getElementById("pk-dropdown");
    if (!dropdownOpen) {
      dd.classList.remove("open");
      return;
    }
    dd.classList.add("open");

    const { focused, others } = splitFocusedAndOtherMedia(activeVideo, tabMediaItems);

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
        if (target) triggerDownload(target, btn);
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

  function escapeHtml(s) {
    return String(s || "")
      .replace(/&/g, "&amp;")
      .replace(/</g, "&lt;")
      .replace(/>/g, "&gt;")
      .replace(/"/g, "&quot;");
  }

  function refreshFloatingUI() {
    if (location.href !== lastHref) handleRouteChange();
    if (!shadow) {
      updatePosition();
      return;
    }
    const { focused } = splitFocusedAndOtherMedia(activeVideo, tabMediaItems);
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
    if (!showFloatingBar) {
      if (hostEl) hostEl.style.display = "none";
      return;
    }

    const v = findPrimaryVideo();
    activeVideo = v;

    if (!v) {
      if (hostEl && !dropdownOpen) hostEl.style.display = "none";
      return;
    }

    const { focused } = splitFocusedAndOtherMedia(v, tabMediaItems);
    const candidate = focused[0];
    if (!candidate) {
      if (hostEl && !dropdownOpen) hostEl.style.display = "none";
      return;
    }

    ensureShadowHost();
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

  document.addEventListener("click", (e) => {
    if (dropdownOpen && !e.composedPath().includes(hostEl)) {
      dropdownOpen = false;
      renderDropdown();
    }
  });

  window.addEventListener("scroll", updatePosition, { passive: true });
  window.addEventListener("resize", updatePosition, { passive: true });
  setInterval(updatePosition, 800);
})();
