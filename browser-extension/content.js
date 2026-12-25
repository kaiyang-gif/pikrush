// PikRush Content Script (ISOLATED world)
// Renders the luxury Black-Gold floating video download bar (inspired by IDM/Douyin overlay)
// right over active <video> elements + scans downloadable files/magnet links on the page.

(function () {
  if (window.__PIKRUSH_CONTENT_READY__) return;
  window.__PIKRUSH_CONTENT_READY__ = true;

  let tabMediaItems = [];
  let showFloatingBar = true;
  let dismissedVideos = new WeakSet();
  let activeVideo = null;
  let dropdownOpen = false;
  let hostEl = null;
  let shadow = null;

  const iconUrl = chrome.runtime.getURL("icons/icon32.png");

  // Load initial settings + sniffed media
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

  // Receive highest-res discoveries from page_hook.js (MAIN world)
  window.addEventListener("message", (event) => {
    if (event.source !== window || !event.data?.__pikrush) return;
    if (event.data.type === "PIKRUSH_PAGE_MEDIA" && Array.isArray(event.data.items)) {
      chrome.runtime.sendMessage(
        { type: "REPORT_PAGE_MEDIA", items: event.data.items },
        () => {
          chrome.runtime.sendMessage({ type: "GET_TAB_MEDIA" }, (resp) => {
            if (resp?.ok && Array.isArray(resp.items)) {
              tabMediaItems = resp.items;
              refreshFloatingUI();
            }
          });
        }
      );
    }
  });

  // Listen for background updates & popup link scan requests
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
      .replace(/\s*[-|_·]\s*(抖音|哔哩哔哩|bilibili|YouTube).*$/i, "")
      .replace(/[\\/:*?"<>|\r\n\t]+/g, " ")
      .trim()
      .slice(0, 75);
  }

  function scanDownloadablePageLinks() {
    const extRe = /\.(exe|msi|zip|rar|7z|tar|gz|xz|iso|dmg|deb|apk|mp4|mkv|mov|avi|flv|webm|mp3|flac|pdf|torrent)(\?|$|#)/i;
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
      const label = (a.textContent || "").trim().slice(0, 65) || href.split("/").pop()?.split("?")[0] || href.slice(0, 50);
      out.push({ url: href, label, kind });
      if (out.length >= 60) break;
    }
    return out;
  }

  function getBestCandidateForVideo(video) {
    if (tabMediaItems.length > 0) return tabMediaItems[0];
    if (video && video.currentSrc && /^https?:\/\//i.test(video.currentSrc)) {
      return {
        url: video.currentSrc,
        title: cleanDocTitle(),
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
          background: rgba(12, 12, 15, 0.92);
          backdrop-filter: blur(10px);
          border: 1px solid rgba(212, 175, 55, 0.55);
          border-radius: 8px;
          box-shadow: 0 6px 22px rgba(0, 0, 0, 0.58), 0 0 0 1px rgba(212, 175, 55, 0.14);
          overflow: hidden;
          color: #f5f0e6;
          user-select: none;
          transition: opacity 0.18s ease, transform 0.18s ease;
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
        .btn-main:hover {
          filter: brightness(1.08);
        }
        .btn-main img {
          width: 17px;
          height: 17px;
          border-radius: 4px;
        }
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
        .btn-icon:hover {
          background: rgba(212, 175, 55, 0.18);
          color: #fff;
        }
        .btn-close:hover {
          background: rgba(220, 53, 53, 0.85);
          color: #fff;
        }
        .dropdown {
          display: none;
          position: absolute;
          top: 38px;
          right: 0;
          width: 340px;
          max-height: 310px;
          overflow-y: auto;
          background: #101014;
          border: 1px solid rgba(212, 175, 55, 0.45);
          border-radius: 10px;
          box-shadow: 0 16px 40px rgba(0, 0, 0, 0.72);
          padding: 8px;
          color: #f5f0e6;
        }
        .dropdown.open {
          display: block;
        }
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
        .dd-info {
          min-width: 0;
          flex: 1;
        }
        .dd-badges {
          display: flex;
          align-items: center;
          gap: 5px;
          margin-bottom: 3px;
        }
        .q-badge {
          font-size: 10.5px;
          font-weight: 700;
          padding: 1px 6px;
          border-radius: 4px;
          background: rgba(212, 175, 55, 0.18);
          color: #f3da8a;
          border: 1px solid rgba(212, 175, 55, 0.35);
        }
        .q-size {
          font-size: 10.5px;
          color: #a8a090;
        }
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
        .dd-dl-btn:hover {
          filter: brightness(1.08);
        }
        .status-msg {
          font-size: 11px;
          color: #2cc98d;
          padding: 4px 6px 2px;
        }
      </style>
      <div class="capsule">
        <button class="btn-main" id="pk-dl-best" title="一键发送最高画质视频到 PikRush 客户端下载">
          <img src="${iconUrl}" alt="" />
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
      if (!best) return;
      triggerDownload(best, shadow.getElementById("pk-label"));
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
        focusWindow: false,
      },
      (resp) => {
        if (resp?.ok) {
          if (labelEl) {
            labelEl.textContent = "✓ 已发至 PikRush";
            setTimeout(() => {
              if (labelEl) labelEl.textContent = oldText || "下载视频";
            }, 2200);
          }
        } else {
          // If PikRush desktop is closed, offer direct browser download for direct MP4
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
            if (labelEl) labelEl.textContent = oldText || "下载视频";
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

    const list = tabMediaItems.length > 0 ? tabMediaItems : (() => {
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
        if (target) triggerDownload(target, btn);
      });
    });
  }

  function escapeHtml(s) {
    return String(s || "")
      .replace(/&/g, "&amp;")
      .replace(/</g, "&lt;")
      .replace(/>/g, "&gt;")
      .replace(/"/g, "&quot;");
  }

  function refreshFloatingUI() {
    if (!shadow) return;
    const best = getBestCandidateForVideo(activeVideo);
    const label = shadow.getElementById("pk-label");
    if (label && !label.textContent.includes("✓")) {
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

    const candidate = getBestCandidateForVideo(v);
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
      label.textContent = candidate.badge ? `下载视频 · ${candidate.badge}` : "下载视频";
    }
  }

  document.addEventListener("click", () => {
    if (dropdownOpen) {
      dropdownOpen = false;
      renderDropdown();
    }
  });

  window.addEventListener("scroll", updatePosition, { passive: true });
  window.addEventListener("resize", updatePosition, { passive: true });
  setInterval(updatePosition, 1000);
})();
