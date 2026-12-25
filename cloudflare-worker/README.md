# PikRush Cloudflare 免费海外直链加速节点

利用 Cloudflare Workers 免费额度（每天 **100,000 次请求**、零服务器成本、全流式透传支持 16 线程 Range 断点续传），大幅加速 GitHub Releases、HuggingFace 模型、NVIDIA 驱动以及各类海外直链下载。

## 1 分钟网页免代码部署（无需安装任何工具）

1. 打开并登录 [Cloudflare 控制台](https://dash.cloudflare.com)（免费注册即可，无需信用卡）。
2. 左侧菜单点击 **Workers 和 Pages** -> **创建** -> **创建 Worker**。
3. 名字填写 `pikrush-boost` -> 点击右下角 **部署**。
4. 部署完成后点击 **编辑代码**，将左侧编辑器里的代码全部清空，完整粘贴本目录下的 `worker.js` -> 点击右上角 **部署**。
5. （推荐防盗刷）回到 Worker 页面 -> **设置** -> **变量和机密** -> 点击 **添加**：
   - 类型：文本或机密
   - 变量名称：`AUTH_TOKEN`
   - 值：随便设一个自己的密码（例如 `pikrush2026`），点保存并部署。
6. 复制你的 Worker 域名（如 `https://pikrush-boost.xxx.workers.dev`），打开 **PikRush -> 引擎设置 -> Cloudflare 海外直链加速**：
   - 填入 Worker 地址
   - 如果设置了 `AUTH_TOKEN`，同步填进「私密口令」
   - 加速模式保持 **仅加速指定海外域名**（已内置 GitHub、HuggingFace、NVIDIA 等常用域名，可随时增删）
   - 点击 **保存并立即应用**，立刻起飞！

> 提示：如果 `*.workers.dev` 在你当地网络访问不稳定，可以在 Cloudflare Worker 的「设置 -> 域和路由」里绑定一个自己的域名即可获得更稳的直连加速线路。
