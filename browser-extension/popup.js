let currentTab = null;
let focusedMedia = [];
let otherMedia = [];
let showOthers = false;
let fileLinks = [];

function showToast(text) {
  const el = document.getElementById("toast");
  el.textContent = text;
  el.classList.add("show");
  setTimeout(() => el.classList.remove("show"), 2500);
}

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

function sendTask(item, btnEl, isMediaStream = false) {
  if (btnEl) {
    btnEl.disabled = true;
    btnEl.textContent = "发送中...";
  }
  const ext =
    item.quality === "audio"
      ? "m4a"
      : item.type === "webm"
      ? "webm"
      : item.type
      ? "mp4"
      : undefined;
  const isMagnet = /^magnet:\?|^thunder:\/\//i.test(item.url || "");
  chrome.runtime.sendMessage(
    {
      type: "SEND_TO_PIKRUSH",
      url: item.url,
      audioUrl: item.audioUrl || undefined,
      quality: item.quality || undefined,
      fileName: isMediaStream
        ? item.title || item.label || undefined
        : item.fileName || undefined,
      ext,
      referer: item.referer || currentTab?.url || "",
      origin: item.origin || "",
      isMediaStream,
      focusWindow: true,
      promptConfirm: !isMediaStream && !isMagnet,
    },
    (resp) => {
      if (resp?.ok) {
        showToast(
          !isMediaStream && !isMagnet
            ? "已唤起 PikRush 黑金确认窗"
            : "已发送到 PikRush 客户端开始全速下载"
        );
        if (btnEl) btnEl.textContent = "已发送";
      } else {
        showToast("无法连接 PikRush，请确认桌面客户端已打开");
        if (btnEl) {
          btnEl.disabled = false;
          btnEl.textContent = "下载";
        }
      }
    }
  );
}

function renderMedia() {
  document.getElementById("count-media").textContent = String(focusedMedia.length);
  const heroBox = document.getElementById("hero-best-box");
  const container = document.getElementById("media-list");

  if (focusedMedia.length === 0 && otherMedia.length === 0) {
    heroBox.style.display = "none";
    container.innerHTML = `<div class="empty">当前页面暂未嗅探到视频流。<br/>请先点击播放您要下载的视频，PikRush 将自动锁定该视频的最高画质。</div>`;
    return;
  }

  const lookup = new Map();
  const buildCard = (item, key, isTop) => {
    lookup.set(key, item);
    return `
    <div class="card">
      <div class="card-main">
        <div class="card-tags">
          <span class="gold-badge">${isTop ? "★ 最高 · " : ""}${escapeHtml(item.badge || "视频")}</span>
          ${item.size > 0 ? `<span class="card-size">${formatBytes(item.size)}</span>` : ""}
          ${item.audioUrl || (item.isYoutube && item.quality !== "audio") ? `<span class="card-size">音画合并</span>` : ""}
        </div>
        <div class="card-title">${escapeHtml(item.title || currentTab?.title || "网页视频")}</div>
        <div class="card-url" title="${escapeHtml(item.url)}">${escapeHtml(item.url)}</div>
      </div>
      <div class="card-actions">
        <button class="mini-ghost btn-copy" data-key="${key}">复制</button>
        <button class="mini-gold btn-dl" data-key="${key}">下载</button>
      </div>
    </div>`;
  };

  let html = "";

  if (focusedMedia.length > 0) {
    const best = focusedMedia[0];
    heroBox.style.display = "flex";
    document.getElementById("hero-badge").textContent = `🎯 已精准锁定当前播放 · ${best.badge || "最高画质"}`;
    document.getElementById("hero-title").textContent = best.title || currentTab?.title || best.url;

    html = focusedMedia
      .slice(0, 6)
      .map((item, idx) => buildCard(item, `f_${idx}`, idx === 0))
      .join("");
  } else {
    heroBox.style.display = "none";
    html = `<div class="empty" style="padding:14px 10px 10px;">暂未锁定正在播放的视频。<br/>请先点击播放目标视频 1–2 秒，PikRush 将自动精准锁定并屏蔽推荐/广告视频。</div>`;
  }

  if (otherMedia.length > 0) {
    html += `<button id="btn-toggle-others" class="mini-ghost" style="width:100%;margin-top:8px;padding:7px;">${
      showOthers
        ? "收起页面其他预加载/背景视频 ▲"
        : `查看页面其他预加载/背景视频 (${otherMedia.length}) ▾`
    }</button>`;
    if (showOthers) {
      html += otherMedia
        .slice(0, 10)
        .map((item, idx) => buildCard(item, `o_${idx}`, false))
        .join("");
    }
  }

  container.innerHTML = html;

  container.querySelectorAll(".btn-dl").forEach((btn) => {
    btn.addEventListener("click", () => {
      const target = lookup.get(btn.getAttribute("data-key"));
      if (target) sendTask(target, btn, true);
    });
  });

  container.querySelectorAll(".btn-copy").forEach((btn) => {
    btn.addEventListener("click", async () => {
      const target = lookup.get(btn.getAttribute("data-key"));
      if (target) {
        await navigator.clipboard.writeText(target.url);
        showToast("已复制视频真实地址");
      }
    });
  });

  const toggleBtn = document.getElementById("btn-toggle-others");
  if (toggleBtn) {
    toggleBtn.addEventListener("click", () => {
      showOthers = !showOthers;
      renderMedia();
    });
  }
}

function renderFiles() {
  document.getElementById("count-files").textContent = String(fileLinks.length);
  const container = document.getElementById("files-list");

  if (fileLinks.length === 0) {
    container.innerHTML = `<div class="empty">当前网页未扫描到直链安装包、压缩包或磁力链接。<br/>也可以右键任意下载链接选择「使用 PikRush 高速下载」。</div>`;
    return;
  }

  container.innerHTML = fileLinks
    .map(
      (item, idx) => `
    <div class="card">
      <div class="card-main">
        <div class="card-tags">
          <span class="gold-badge">${escapeHtml(item.kind)}</span>
        </div>
        <div class="card-title">${escapeHtml(item.label)}</div>
        <div class="card-url" title="${escapeHtml(item.url)}">${escapeHtml(item.url)}</div>
      </div>
      <div class="card-actions">
        <button class="mini-gold btn-file-dl" data-idx="${idx}">下载</button>
      </div>
    </div>`
    )
    .join("");

  container.querySelectorAll(".btn-file-dl").forEach((btn) => {
    btn.addEventListener("click", () => {
      const idx = parseInt(btn.getAttribute("data-idx") || "0", 10);
      if (fileLinks[idx]) sendTask(fileLinks[idx], btn, false);
    });
  });
}

async function init() {
  document.querySelectorAll(".tab").forEach((tabBtn) => {
    tabBtn.addEventListener("click", () => {
      document.querySelectorAll(".tab").forEach((b) => b.classList.remove("active"));
      document.querySelectorAll(".pane").forEach((p) => p.classList.remove("active"));
      tabBtn.classList.add("active");
      document.getElementById(`pane-${tabBtn.dataset.tab}`).classList.add("active");
    });
  });

  chrome.runtime.sendMessage({ type: "CHECK_BRIDGE" }, (res) => {
    const pill = document.getElementById("bridge-pill");
    const txt = document.getElementById("bridge-text");
    if (res?.online) {
      pill.classList.remove("offline");
      pill.classList.add("online");
      const speed = res.download_speed > 0 ? ` · ↓ ${formatBytes(res.download_speed)}/s` : "";
      txt.textContent = `客户端在线${speed}`;
    } else {
      txt.textContent = "客户端未启动";
    }
  });

  chrome.runtime.sendMessage({ type: "GET_SETTINGS" }, (s) => {
    if (!s) return;
    document.getElementById("opt-auto-intercept").checked = !!s.autoInterceptDownloads;
    document.getElementById("opt-floating-bar").checked = s.showFloatingBar !== false;
    document.getElementById("opt-focus-win").checked = !!s.focusWindowOnSend;
    document.getElementById("opt-min-size").value = s.minInterceptSizeMB || 3;
    document.getElementById("opt-bridge-url").value = s.bridgeUrl || "http://127.0.0.1:16889";
  });

  document.getElementById("btn-save-opt").addEventListener("click", () => {
    const settings = {
      autoInterceptDownloads: document.getElementById("opt-auto-intercept").checked,
      showFloatingBar: document.getElementById("opt-floating-bar").checked,
      focusWindowOnSend: document.getElementById("opt-focus-win").checked,
      minInterceptSizeMB: Math.max(1, parseInt(document.getElementById("opt-min-size").value, 10) || 3),
      bridgeUrl: document.getElementById("opt-bridge-url").value.trim() || "http://127.0.0.1:16889",
    };
    chrome.runtime.sendMessage({ type: "SAVE_SETTINGS", settings }, () => {
      showToast("插件设置已保存并立即生效");
    });
  });

  document.getElementById("btn-dl-highest").addEventListener("click", (e) => {
    const best = focusedMedia[0];
    if (best) sendTask(best, e.currentTarget, true);
  });

  const [tab] = await chrome.tabs.query({ active: true, currentWindow: true });
  currentTab = tab || null;

  if (tab?.id) {
    // Query background service worker for cross-frame active video isolation (supports both top-frame and iframe players!)
    chrome.runtime.sendMessage({ type: "GET_ACTIVE_VIDEO_STATE", tabId: tab.id }, (resp) => {
      if (!chrome.runtime.lastError && resp?.ok) {
        focusedMedia = Array.isArray(resp.focused) ? resp.focused : [];
        otherMedia = Array.isArray(resp.others) ? resp.others : [];
        renderMedia();
      } else {
        chrome.runtime.sendMessage({ type: "GET_TAB_MEDIA", tabId: tab.id }, (fallback) => {
          focusedMedia = [];
          otherMedia = fallback?.ok && Array.isArray(fallback.items) ? fallback.items : [];
          renderMedia();
        });
      }
    });

    chrome.tabs.sendMessage(tab.id, { type: "SCAN_PAGE_LINKS" }, (resp) => {
      if (chrome.runtime.lastError) {
        fileLinks = [];
      } else {
        fileLinks = resp?.ok && Array.isArray(resp.links) ? resp.links : [];
      }
      renderFiles();
    });
  }
}

init();
