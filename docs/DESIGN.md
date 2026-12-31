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
| [Evil0ctal/Douyin_TikTok_Download_API](https://github.com/Evil0ctal/Douyin_TikTok_Download_API) | 约 2.18 万 stars，近期活跃提交，Apache-2.0 | 借鉴其对抖音 `aweme/detail` 响应的细粒度区分（`filter_detail.filter_reason` 对应已删除/私密内容，与 HTTP 403、空响应体、验证码标记等风控场景区分处理），结合本项目以纯 Rust 实现 | 原项目为 Python 服务体系，不直接引入 |
| [jiji262/douyin-downloader](https://github.com/jiji262/douyin-downloader) | 约 1.28 万 stars，近期活跃提交，MIT | 参考其对抖音网页端 `aweme/detail`、`story_25_filter` 受限作品的分析及避免高频快速重试触发风控的退避策略，保留本项目真实 Chromium 取流架构 | 原项目依赖 Python CLI，不直接引入 |
| [linuxserver/docker-chromium](https://github.com/linuxserver/docker-chromium) | 421 stars，近期活跃提交，GPL-3.0 | 借鉴 [C0verSnow/LearnWords](https://github.com/C0verSnow/LearnWords) 与 [C0verSnow/TGMusic](https://github.com/C0verSnow/TGMusic) 的三服务编排（`browser` + `observer` + `uploader`），固定多架构镜像提供本机原生 `127.0.0.1:3000` 扫码登录界面，摆脱 7 天过期的 `amd64` CI 产物依赖 | 仅用于本机交互式登录采集，通过 `stop_grace_period` 与退出码校验确保档案完整落盘 |
| [FiloSottile/age](https://github.com/FiloSottile/age) | 约 2.49 万 stars，近期活跃提交，BSD-3-Clause | 固定 `v1.4.0` 官方多架构预编译二进制并校验 SHA-256，与 Rust `age` crate（`str4d/rage`）保持 100% 字节级兼容，由 `node:22-bookworm-slim` 容器零 Python 完成流式加密上传私有 R2 | 依赖校验通过的官方 Release 二进制，已在 CI 增设 Node 加密 -> Rust 解密跨端互操作回归测试 |
| [wujunwei928/parse-video](https://github.com/wujunwei928/parse-video) | 约 1,124 stars，近期活跃提交，MIT | 借鉴 `parser/douyin.go` 使用移动端 Safari UA 请求 `https://www.iesdouyin.com/share/video/<aweme_id>/` 解析 SSR `window._ROUTER_DATA`（`item_list[0]`、`filter_list` 与 `playwm -> play`），以纯 Rust 作为绕开桌面端重型 SPA 慢加载与滑块验证的轻量通道，受限时无缝落回已登录 Chromium | 仅登录可见或特殊作品仍需已登录 Chromium 桌面页兜底 |
| [autoscrape-labs/pydoll](https://github.com/autoscrape-labs/pydoll) | 约 7,180 stars，近期活跃提交，MIT | 借鉴其对真实 Chromium + CDP 环境一致性的总结：不传 `--enable-automation`、不调用 `Runtime.enable`、对齐 `TZ=Asia/Shanghai` + `--lang=zh-CN` + `1440x1000` 与 `--force-webrtc-ip-handling-policy=disable_non_proxied_udp` / `--disable-quic` | 跨网络环境与账号风控仍可能触发验证码，需配合 `--verify-url` 扫码刷新档案 |

完整 Chrome 用户目录是明确需求，所以选择 Chromium，而不是只持久化 Cookie 和 localStorage 的 Obscura；不引入 DrissionPage，避免 Python 依赖。browser.ini 记录本工具实际使用的相对路径和启动配置；恢复后统一由 Rust 映射到当前数据目录。

Telegram 个人账号的机器人创建与管理使用现有 gotd/cli 会话；业务 webhook 和机器人发送文件使用 Telegram 官方 Bot API。二者不是同一份会话，个人账号会话不会交给 CI 或 Worker。

R2 每次上传唯一版本对象，成功后更新 latest.json。下载、认证解密和完整目录检查通过后才恢复。CI 只读恢复后的账号档案，不在每次转文字后回写账号，避免失败任务污染已验证登录。

真实分享链接验收发现，首次 Tailscale up 还没有节点列表时不能按主机名选择出口。已检索并核对 [Tailscale 官方实现](https://github.com/tailscale/tailscale/blob/0d822c9d3ab06465e95868fe63c6a26fff55e170/ipn/prefs.go)：先用官方 Action 加入网络，再用 tailscale set 选择 armbian；转录入口继续核对实际出口、地区和抖音连通性。使用同一条用户链接复验，远端获取视频、转文字、Telegram 三种文件交付全部通过，见 [真实视频验收 CI](https://github.com/C0verSnow/shared-video-transcriber/actions/runs/43560354503)。

后续排查（含 CI job `164105282413` 实证诊断 `dns=failed (Temporary failure in name resolution)`）发现，若 Tailnet 开启 MagicDNS 但 ACL 未放行 exit node 的 PeerAPI 端口，Runner 切入 exit node 后容器沿用 `100.100.100.100` 发出的 DNS 查询会被静默丢弃，叠加跨境 UDP 抖动容易触发探测超时。除建议在 Tailscale 后台配置国内 Global nameservers 并开启 Override DNS servers 外，CI 侧为切出口后的 `docker run` 显式传入 `--dns 223.5.5.5 --dns 114.114.114.114` 直接经大陆出口解析公网域名，代码与 CI 侧同时补充了切出口后 2 秒路由等待、ipip/B 站/腾讯多国内探测源 + Cloudflare 兜底、重试前 `tailscale ping` 保活、完整错误链展开以及失败后的脱敏 DNS/Tailscale 诊断输出。
