/**
 * PikRush 免费海外直链加速中转 (Cloudflare Workers)
 *
 * 特点：
 * - 100% 零缓冲流式透传（支持数 GB 大文件、满血 16 线程 Range 206 断点续传）
 * - 自动在 Cloudflare 免费套餐 10ms CPU 限制内运行（每天免费 100,000 次请求）
 * - 支持可选私密口令 AUTH_TOKEN（防止别人盗刷你的免费额度）
 * - 自动屏蔽内网/本机地址（防 SSRF）
 *
 * 1 分钟部署方法：
 * 1. 登录 https://dash.cloudflare.com -> 左侧「Workers 和 Pages」->「创建」->「创建 Worker」
 * 2. 名称填 pikrush-boost -> 点「部署」-> 点「编辑代码」
 * 3. 全选替换成这份文件 -> 点右上角「部署」
 * 4. （可选）进入 Worker「设置」->「变量和机密」，添加变量 AUTH_TOKEN = 你的自定义密码
 * 5. 把 Worker 地址（如 https://pikrush-boost.你的子域.workers.dev）填进 PikRush「引擎设置 -> Cloudflare 加速」即可！
 */

const DEFAULT_UA =
  "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/134.0.0.0 Safari/537.36";

const FORWARD_REQ_HEADERS = [
  "range",
  "if-range",
  "if-modified-since",
  "if-none-match",
  "accept",
  "accept-language",
  "referer",
  "origin",
  "cookie",
];

const FORWARD_RESP_HEADERS = [
  "content-type",
  "content-length",
  "content-range",
  "accept-ranges",
  "content-disposition",
  "etag",
  "last-modified",
  "cache-control",
];

function isPrivateOrBlockedHost(hostname) {
  const h = hostname.replace(/^\[|\]$/g, "").toLowerCase();
  if (
    h === "localhost" ||
    h.endsWith(".localhost") ||
    h.endsWith(".local") ||
    h.endsWith(".internal") ||
    h === "::1" ||
    h === "0.0.0.0"
  ) {
    return true;
  }
  const m = h.match(/^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$/);
  if (m) {
    const a = Number(m[1]);
    const b = Number(m[2]);
    if (a === 10 || a === 127 || a === 0) return true;
    if (a === 169 && b === 254) return true;
    if (a === 192 && b === 168) return true;
    if (a === 172 && b >= 16 && b <= 31) return true;
  }
  return false;
}

function corsHeaders(extra = {}) {
  return {
    "Access-Control-Allow-Origin": "*",
    "Access-Control-Allow-Methods": "GET, HEAD, OPTIONS",
    "Access-Control-Allow-Headers": "Range, X-PikRush-Token, Accept, User-Agent, Referer",
    "Access-Control-Expose-Headers":
      "Content-Length, Content-Range, Accept-Ranges, Content-Disposition, ETag",
    ...extra,
  };
}

function renderStatusHtml(hasToken) {
  return `<!doctype html>
<html lang="zh-CN">
<head>
<meta charset="utf-8" />
<meta name="viewport" content="width=device-width,initial-scale=1" />
<title>PikRush Cloudflare Boost</title>
<style>
  body {
    margin: 0; min-height: 100vh; display: grid; place-items: center;
    background: radial-gradient(circle at top, #1b1710 0%, #09090b 62%);
    color: #f4efe6; font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", sans-serif;
  }
  .card {
    max-width: 520px; width: calc(100% - 32px); padding: 28px 30px; border-radius: 18px;
    background: linear-gradient(180deg, rgba(24,22,19,.95), rgba(14,13,12,.98));
    border: 1px solid rgba(212,175,55,.32);
    box-shadow: 0 24px 60px rgba(0,0,0,.65), 0 0 36px rgba(212,175,55,.12);
  }
  h1 {
    margin: 0 0 8px; font-size: 22px; letter-spacing: .5px;
    background: linear-gradient(135deg, #f9e498, #d4af37);
    -webkit-background-clip: text; -webkit-text-fill-color: transparent;
  }
  p { margin: 8px 0; color: #b8b0a0; font-size: 14px; line-height: 1.65; }
  .pill {
    display: inline-block; margin-top: 10px; padding: 5px 12px; border-radius: 999px;
    font-size: 12px; font-weight: 600; color: #f6e094;
    background: rgba(212,175,55,.14); border: 1px solid rgba(212,175,55,.38);
  }
  code {
    display: block; margin-top: 14px; padding: 10px 12px; border-radius: 10px;
    background: #0d0d10; border: 1px solid rgba(255,255,255,.08);
    color: #ecd179; font-size: 12.5px; word-break: break-all;
  }
</style>
</head>
<body>
  <div class="card">
    <h1>PikRush · Cloudflare 加速节点已就绪</h1>
    <p>当前节点支持 16 线程 Range 206 分片流式透传，专用于加速 GitHub、NVIDIA 驱动、HuggingFace 及海外直链下载。</p>
    <span class="pill">${hasToken ? "🔒 已开启私密口令保护 (AUTH_TOKEN)" : "⚡ 开放中转模式（建议配置 AUTH_TOKEN）"}</span>
    <code>调用格式：/?url=https%3A%2F%2Fgithub.com%2F...</code>
  </div>
</body>
</html>`;
}

export default {
  async fetch(request, env) {
    if (request.method === "OPTIONS") {
      return new Response(null, { status: 204, headers: corsHeaders() });
    }

    if (request.method !== "GET" && request.method !== "HEAD") {
      return new Response("Method Not Allowed", { status: 405, headers: corsHeaders() });
    }

    const reqUrl = new URL(request.url);
    const targetRaw = reqUrl.searchParams.get("url");

    if (!targetRaw) {
      return new Response(renderStatusHtml(Boolean(env && env.AUTH_TOKEN)), {
        status: 200,
        headers: { "Content-Type": "text/html; charset=utf-8", ...corsHeaders() },
      });
    }

    // Optional token protection so only your PikRush desktop client uses your free quota
    const expectedToken = env && env.AUTH_TOKEN ? String(env.AUTH_TOKEN).trim() : "";
    if (expectedToken) {
      const provided =
        request.headers.get("X-PikRush-Token") || reqUrl.searchParams.get("token") || "";
      if (provided !== expectedToken) {
        return new Response("Forbidden: invalid X-PikRush-Token", {
          status: 403,
          headers: corsHeaders(),
        });
      }
    }

    let targetUrl;
    try {
      targetUrl = new URL(targetRaw);
    } catch {
      return new Response("Bad Request: invalid target url", {
        status: 400,
        headers: corsHeaders(),
      });
    }

    if (targetUrl.protocol !== "http:" && targetUrl.protocol !== "https:") {
      return new Response("Bad Request: only http/https supported", {
        status: 400,
        headers: corsHeaders(),
      });
    }

    if (isPrivateOrBlockedHost(targetUrl.hostname)) {
      return new Response("Forbidden: private target host blocked", {
        status: 403,
        headers: corsHeaders(),
      });
    }

    const upstreamHeaders = new Headers();
    for (const key of FORWARD_REQ_HEADERS) {
      const val = request.headers.get(key);
      if (val) upstreamHeaders.set(key, val);
    }
    const ua = request.headers.get("user-agent");
    upstreamHeaders.set("user-agent", ua && ua.includes("Mozilla/5.0") ? ua : DEFAULT_UA);

    const upstream = await fetch(targetUrl.toString(), {
      method: request.method,
      headers: upstreamHeaders,
      redirect: "follow",
    });

    const outHeaders = new Headers(corsHeaders());
    for (const key of FORWARD_RESP_HEADERS) {
      const val = upstream.headers.get(key);
      if (val) outHeaders.set(key, val);
    }
    outHeaders.set("X-PikRush-Accelerated", "cloudflare-worker");

    return new Response(request.method === "HEAD" ? null : upstream.body, {
      status: upstream.status,
      statusText: upstream.statusText,
      headers: outHeaders,
    });
  },
};
