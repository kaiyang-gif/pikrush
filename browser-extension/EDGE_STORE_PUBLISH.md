# 如何把 PikRush 独立扩展免开发者模式永久装进 Edge（微软商店免费 $0）

Microsoft Edge 和 Chrome 底层强制要求：**关闭「开发者模式」时，只允许加载带官方商店签名的扩展**（本地未签名文件夹/CRX 无法直接加载）。

而 **Microsoft Edge Add-ons 微软官方扩展商店个人注册完全免费（\$0，无需信用卡）**，而且支持发布为 **「隐藏（Hidden / 仅凭链接可见）」**——不公开给陌生人，却能拿到微软官方签名！装好后彻底关闭开发者模式，永久独立运行、自动接管 `chrome.downloads` 与视频嗅探。

## 3 分钟免费签名步骤

1. 打开微软开发者中心：https://partner.microsoft.com/zh-cn/dashboard/microsoftedge/overview
2. 用你的微软账号（Outlook / Hotmail / Live）登录并免费注册为 Edge 扩展开发者（\$0 免费，几秒开通）。
3. 点击 **「创建新扩展」** -> 上传 **`pikrush-browser-extension-v0.6.3.zip`**。
4. 在「可用性 / Visibility」里选择 **「隐藏（Hidden）」**（仅拥有链接的你自己可安装）。
5. 填写简短描述（如 `PikRush 本地桌面下载器的配套视频嗅探与下载接管助手`），上传扩展包里的 `icons/icon128.png` 作为商店图标，提交审核。
6. 微软自动审核通过后（通常 1～3 天），打开你的专属商店链接点 **「获取」**，即可作为**完全独立的官方签名扩展**装入 Edge，**无需开启开发者模式**！

> **等待审核期间（或不想注册账号）**：直接配合正版「篡改猴 Tampermonkey」安装 `pikrush-helper.user.js` v0.6.3，同样无需开发者模式，且功能已同步升级为「蓝奏云/网盘弹窗接管 + 网页黑金悬浮窗 + 精准锁定当前播放视频」并支持自动在线更新脚本。
