let currentTab = null;
let mediaItems = [];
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

function sendTask(item, btnEl) {
  if (btnEl) {
    btnEl.disabled = true;
    btnEl.textContent = "发送中...";
  }
  chrome.runtime.sendMessage(
    {
      type: "SEND_TO_PIKRUSH",
      url: item.url,
      audioUrl: item.audioUrl || undefined,
      fileName: item.title || item.label || undefined,
      ext: item.type === "webm" ? "webm" : item.type ? "mp4" : undefined,
      referer: item.referer || currentTab?.url || "",
      origin: item.origin || "",
      focusWindow: true,
    },
    (resp) => {
      if (resp?.ok) {
        showToast("已发送到 PikRush 客户端开始全速下载");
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
  document.getElementById("count-media").textContent = String(mediaItems.length);
  const heroBox = document.getElementById("hero-best-box");
  const container = document.getElementById("media-list");

  if (mediaItems.length === 0) {
    heroBox.style.display = "none";
    container.innerHTML = `<div class="empty">当前页面暂未嗅探到视频流。<br/>请先点击播放网页视频，PikRush 会自动识别最高画质（MP4 / HLS / 抖音 / B站）。</div>`;
    return;
  }

  const best = mediaItems[0];
  heroBox.style.display = "flex";
  document.getElementById("hero-badge").textContent = `★ ${best.badge || "最高画质"}`;
  document.getElementById("hero-title").textContent = best.title || currentTab?.title || best.url;

  container.innerHTML = mediaItems
    .map(
      (item, idx) => `
    <div class="card">
      <div class="card-main">
        <div class="card-tags">
          <span class="gold-badge">${idx === 0 ? "★ " : ""}${escapeHtml(item.badge || "视频")}</span>
          ${item.size > 0 ? `<span class="card-size">${formatBytes(item.size)}</span>` : ""}
          ${item.audioUrl ? `<span class="card-size">音画合并</span>` : ""}
        </div>
        <div class="card-title">${escapeHtml(item.title || currentTab?.title || "网页视频")}</div>
        <div class="card-url" title="${escapeHtml(item.url)}">${escapeHtml(item.url)}</div>
      </div>
      <div class="card-actions">
        <button class="mini-ghost btn-copy" data-idx="${idx}">复制</button>
        <button class="mini-gold btn-dl" data-idx="${idx}">下载</button>
      </div>
    </div>`
    )
    .join("");

  container.querySelectorAll(".btn-dl").forEach((btn) => {
    btn.addEventListener("click", () => {
      const idx = parseInt(btn.getAttribute("data-idx") || "0", 10);
      if (mediaItems[idx]) sendTask(mediaItems[idx], btn);
    });
  });

  container.querySelectorAll(".btn-copy").forEach((btn) => {
    btn.addEventListener("click", async () => {
      const idx = parseInt(btn.getAttribute("data-idx") || "0", 10);
      if (mediaItems[idx]) {
        await navigator.clipboard.writeText(mediaItems[idx].url);
        showToast("已复制视频真实地址");
      }
    });
  });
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
      if (fileLinks[idx]) sendTask(fileLinks[idx], btn);
    });
  });
}

async function init() {
  // Tabs
  document.querySelectorAll(".tab").forEach((tabBtn) => {
    tabBtn.addEventListener("click", () => {
      document.querySelectorAll(".tab").forEach((b) => b.classList.remove("active"));
      document.querySelectorAll(".pane").forEach((p) => p.classList.remove("active"));
      tabBtn.classList.add("active");
      document.getElementById(`pane-${tabBtn.dataset.tab}`).classList.add("active");
    });
  });

  // Check PikRush desktop bridge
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

  // Load settings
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
    if (mediaItems[0]) sendTask(mediaItems[0], e.currentTarget);
  });

  // Query active tab media & file links
  const [tab] = await chrome.tabs.query({ active: true, currentWindow: true });
  currentTab = tab || null;

  if (tab?.id) {
    chrome.runtime.sendMessage({ type: "GET_TAB_MEDIA", tabId: tab.id }, (resp) => {
      mediaItems = resp?.ok && Array.isArray(resp.items) ? resp.items : [];
      renderMedia();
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
