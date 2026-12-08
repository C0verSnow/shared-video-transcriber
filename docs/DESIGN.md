# 实现依据

本次目标是抖音分享链接转文字，Telegram 收链接，GitHub Actions 执行，Docker 用来初始化登录态。仓库内不保留 Python 脚本。原网页、其他平台和 MCP 入口不再作为本版本接口。

GitHub 检索后比较：

| 项目 | 维护和许可证 | 采用的思路与依赖 | 已知限制 |
|---|---|---|---|
| [ggml-org/whisper.cpp](https://github.com/ggml-org/whisper.cpp) | 约 5.5 万 stars，2026-11-13 有提交，MIT；[#4155](https://github.com/ggml-org/whisper.cpp/issues/4155) 有讨论并关闭 | 固定 v1.9.5，在远端 Docker 构建 CLI；依赖 C++ 和 ggml，Rust 通过进程调用 | 需要单独下载模型；JSON offsets 为毫秒，转统一结果时只换算一次 |
| [yt-dlp/yt-dlp](https://github.com/yt-dlp/yt-dlp) | 约 20.8 万 stars，近期提交，Unlicense；[#18042](https://github.com/yt-dlp/yt-dlp/issues/18042) 有讨论并关闭 | 比较过其平台解析和 FFmpeg 组合，没有采用 | 用户明确只做抖音和不保留 Python，避免引入通用下载器 |
| [tailscale/tailscale](https://github.com/tailscale/tailscale) | 约 3.9 万 stars，2026-11-14 UTC 有提交，BSD-3-Clause | 官方 Action 接入临时 Runner 和已有 exit node | 在线不代表有出口权限，必须核对真实 IP 和地区；中国大陆出口可能无法连接 Telegram |
| [C0verSnow/TGMusic](https://github.com/C0verSnow/TGMusic/tree/main/scripts) | 当前组织维护的 MIT 项目 | 借鉴先人工登录、验证、正常停浏览器，再归档完整 ini 和用户目录的顺序；本项目自行用 Rust 实现 | Chrome 版本、Linux 密钥环和设备环境影响恢复；不能只备份 ini 或只看 Cookie |
| [noVNC/noVNC](https://github.com/novnc/noVNC) | 固定 v1.6.0，MPL-2.0 | 使用浏览器内的 VNC 客户端，Rust/axum 转接 x11vnc 字节流 | 只在宿主回环地址开放；不使用 Python websockify |
| [str4d/rage](https://github.com/str4d/rage) | MIT OR Apache-2.0 | 使用 age crate 的 X25519 和流式认证加密，不自行设计密码协议 | 必须读完并验证密文尾部；解密失败不把部分档案切换成正式目录 |
| [zibo-chen/newbee-ocr-cli](https://github.com/zibo-chen/newbee-ocr-cli) / [zibo-chen/ocr-rs](https://github.com/zibo-chen/ocr-rs) | 354 stars，近期活跃提交，Apache-2.0 | 固定 v0.2.3 预编译 Linux 二进制，内嵌 PP-OCRv6 tiny 中英多语模型，Rust 通过进程批量调用 `nbocr batch -f jsonl`，保持无 Python 源码树 | v6-tiny 不支持日语专用模式，中文/英文/混合字幕统一走 `chinese`/`english`；模型首次随镜像内置，无需联网下载 |
| [YaoFANGUK/video-subtitle-extractor](https://github.com/YaoFANGUK/video-subtitle-extractor) | 约 9,791 stars，近期活跃提交，Apache-2.0 | 借鉴其视频按帧率抽帧、过滤低置信度与静止水印、按相似度合并相邻帧生成 SRT 时间轴的设计，结合本项目以纯 Rust 实现 | 原项目依赖 Python 与桌面 GUI，不直接引入 |
| [tesseract-ocr/tesseract](https://github.com/tesseract-ocr/tesseract) | 约 7.7 万 stars，近期活跃提交，Apache-2.0 | 评估过 Debian 源自带的 tesseract + chi_sim，未采用 | 对短视频彩色描边字体和复杂动态背景识别率明显弱于 PaddleOCR 系列 |
| [JefferyHcool/BiliNote](https://github.com/JefferyHcool/BiliNote) / [wendy7756/AI-Video-Transcriber](https://github.com/wendy7756/AI-Video-Transcriber) | 7,899 stars (MIT) / 3,460 stars (Apache-2.0)，近期活跃提交 | 借鉴“先规则清洗原始转录、再用模型整理为结构化大白话、保留原文兜底”的两段式流水线 | 原项目依赖独立后端或付费 API Key，未直接引入 |
| [C0verSnow/LearnWords](https://github.com/C0verSnow/LearnWords) | 当前组织维护项目 | 复用同一 Infisical `/learnwords/github-actions` 中的只读 Supabase 加密豆包浏览器档案（AES-256-GCM）及已验证的豆包网页 DOM 选择器，在本项目内以纯 Rust CDP + Node 解密脚本实现大白话整理，不回写 LearnWords 档案，失败不影响原 3 个文件交付 | 依赖豆包登录态与大陆 Tailscale 出口；登录失效时自动跳过整理并继续交付原始文字稿 |

完整 Chrome 用户目录是明确需求，所以选择 Chromium，而不是只持久化 Cookie 和 localStorage 的 Obscura；不引入 DrissionPage，避免 Python 依赖。browser.ini 记录本工具实际使用的相对路径和启动配置；恢复后统一由 Rust 映射到当前数据目录。

Telegram 个人账号的机器人创建与管理使用现有 gotd/cli 会话；业务 webhook 和机器人发送文件使用 Telegram 官方 Bot API。二者不是同一份会话，个人账号会话不会交给 CI 或 Worker。

R2 每次上传唯一版本对象，成功后更新 latest.json。下载、认证解密和完整目录检查通过后才恢复。CI 只读恢复后的账号档案，不在每次转文字后回写账号，避免失败任务污染已验证登录。

真实分享链接验收发现，首次 Tailscale up 还没有节点列表时不能按主机名选择出口。已检索并核对 [Tailscale 官方实现](https://github.com/tailscale/tailscale/blob/0d822c9d3ab06465e95868fe63c6a26fff55e170/ipn/prefs.go)：先用官方 Action 加入网络，再用 tailscale set 选择 armbian；转录入口继续核对实际出口、地区和抖音连通性。使用同一条用户链接复验，远端获取视频、转文字、Telegram 三种文件交付全部通过，见 [真实视频验收 CI](https://github.com/C0verSnow/shared-video-transcriber/actions/runs/43560354503)。
