# 抖音转文字

把抖音视频的分享链接发给 Telegram 机器人，远端 GitHub Actions 获取视频并识别人声；若视频没有有效人声（如纯 BGM 配画面字幕），自动抽帧做离线 OCR 识别画面字幕，最终发回完整 TXT、SRT 字幕和带时间戳 JSON。只做抖音转文字。

```mermaid
flowchart LR
  TG[Telegram 分享链接] --> W[Cloudflare webhook]
  W --> CI[GitHub Actions]
  R2[私有 R2 加密登录档案] --> CI
  TS[Tailscale 大陆出口] --> CI
  CI --> ASR[Rust + whisper.cpp]
  ASR --> TXT[Telegram 文字稿文件]
```

项目没有 Python 脚本，不使用 yt-dlp。Rust 负责登录检查、抖音视频取流、下载、任务执行、画面字幕去重合并、档案加密和结果交付；Chromium 提供完整网页环境，FFmpeg 提取音轨与抽帧，whisper.cpp 识别人声，nbocr（PaddleOCR v6）在无有效人声时离线识别画面字幕。Webhook 使用原生 JavaScript Worker，无前端构建。

## 第一次准备

1. 将 `.env.example` 复制成 `.env`，填写 Infisical 引导信息（或直接填写本应用私有 R2 配置和 `PROFILE_ENCRYPTION_KEY`）。密钥来自 `shared-video-transcriber keygen`，格式为 `AGE-SECRET-KEY-...`。真实值存放在 Infisical 共用 Project 的 `dev`、`/douyin-transcriber` 目录。
2. 本地安装并启动 Docker（macOS 支持 OrbStack / Docker Desktop）、Node.js 22 和 Infisical CLI（若未直接填明文环境变量）。
3. 运行 `bash scripts/docker-login.sh`（或 `node scripts/login.mjs`；如需同时复检指定视频链接无安全验证，可附加 `--verify-url https://v.douyin.com/...`）。脚本使用 `docker-compose.login.yml` 固定多架构镜像（`ghcr.io/linuxserver/chromium` + `node:22-bookworm-slim`），先做 R2 连通与 `age` 密钥预检，再启动本机 Linux Chromium 容器，不会在本地编译，也不依赖会过期的 CI 镜像产物。
4. 打开 http://127.0.0.1:3000 ，直接用抖音 App 扫码登录并完成可能出现的安全验证。
5. `observer` 容器通过容器内回环 CDP 同时确认抖音 `/aweme/v1/web/user/profile/self/` 返回有效账号且页面无安全验证/验证码拦截（若指定 `--verify-url` 还会打开目标视频页确认无滑块并正常加载），等待 3 秒落盘并二次复检后，宿主机优雅停止整个浏览器容器（校验非 `ExitCode 137` 强杀），再将 `browser.ini` 与完整 `user-data` 打包并经 `age` 认证加密上传私有 R2。上传成功后更新 `latest.json`（旧版本保留），本地明文 `browser-config` 随后清理，加密副本以 `0600` 权限保存在 `.runtime/docker-login/douyin-profile.latest.age`。

完整用户目录保留 Cookie、Local Storage、IndexedDB 和 `Cache`，排除 `Singleton*` 进程锁、符号链接/Socket 以及可重建的 `GPUCache`/`Code Cache`/`optimization_guide_model_store` 等大缓存目录。不会读取电脑日常浏览器的档案。登录网页仅绑定宿主 `127.0.0.1:3000`，浏览器调试接口 `9222` 仅在容器内部网络共享、不暴露宿主机。

上传失败会保留已正常关闭的本地目录，可用 `bash scripts/docker-login.sh --upload-only`（兼容旧参数 `node scripts/login.mjs upload`）重试。登录状态未知、过期、取消、触发验证码未完成或浏览器被强杀时，不上传新档案，也不覆盖旧版本。

## Telegram 和 CI 配置

Webhook 文件为 `worker/index.js`，入口 `POST /telegram`。设置 Telegram 的 `secret_token` 与 Worker 的 `TELEGRAM_WEBHOOK_SECRET` 一致。`TELEGRAM_ALLOWED_USER_IDS` 填唯一的管理员数字 ID。首次部署只允许管理员使用，后续白名单保存在 Worker 的 Durable Object 中。

管理员在机器人私聊中使用以下指令。

| 指令 | 作用 |
|---|---|
| `/allow 用户ID` | 允许该用户在私聊中提交转录任务 |
| `/deny 用户ID` | 撤销该用户的提交和结果接收权限 |
| `/allowlist` | 查看包括管理员在内的白名单 |

管理员始终保有权限。被添加的用户可在与机器人的私聊中发送抖音链接。CI 回传前再检查该用户的权限。

| 位置 | 配置 |
|---|---|
| GitHub Organization Secrets | 复用 `INFISICAL_CLIENT_ID`、`INFISICAL_CLIENT_SECRET` |
| GitHub Repository Secret | `INFISICAL_SECRET_PATH=/douyin-transcriber` |
| GitHub Organization Variables | 共用 `INFISICAL_PROJECT_ID`、`INFISICAL_ENVIRONMENT=dev`、`INFISICAL_API_URL` |
| Infisical `/douyin-transcriber` | `.env.example` 中 CI 需要的 R2、age、Telegram、Tailscale 配置 |
| Infisical `/douyin-transcriber/webhook` | `TELEGRAM_BOT_TOKEN`、`TELEGRAM_WEBHOOK_SECRET`、`TELEGRAM_ALLOWED_USER_IDS`、`GITHUB_DISPATCH_TOKEN` |
| Worker 非敏感配置 | 仓库、`GITHUB_REF=main`、`GITHUB_WORKFLOW=transcribe.yml` |

Worker 密钥通过 Infisical 官方 Cloudflare Secret Sync 分发。`GITHUB_DISPATCH_TOKEN` 可以用只选中本仓库并授予 Actions 读写权限的 Fine-grained token，也可以用具有 `repo` scope 的 Classic token。Classic token 所属账号须能写入目标仓库，`repo` scope 也会覆盖该账号有权访问的其他仓库。[GitHub 派发权限说明](https://docs.github.com/en/rest/actions/workflows#create-a-workflow-dispatch-event)

不要复用其他机器人的 webhook，不要把 R2 密钥或档案解密密钥同步到 Worker。

CI 使用 `.github/workflows/transcribe.yml`。每次从 R2 恢复档案，验证登录后读取抖音页面返回的视频地址，下载音视频并用 FFmpeg 提取 16 kHz 单声道音轨，调用 whisper.cpp 转文字；如果未检测到有效人声（例如纯 BGM 视频），自动用 FFmpeg 抽帧并调用离线 `nbocr` 识别画面字幕、过滤固定水印与常驻标题并按区域去重合并相邻帧。完整 TXT、SRT、JSON 分别发回 Telegram；视频、音轨和抽帧图片仅是中间文件，不作为结果发送。会话和文字稿不上传 GitHub Artifacts，也不放进 Actions 缓存。

Tailscale 使用现有 OAuth 身份和出口 `armbian`；需确认出口在线、获得授权。若 Tailnet 开启了 MagicDNS 且 ACL 未放行 exit node 的 PeerAPI 端口，建议在 Tailscale Admin Console 的 **DNS -> Global nameservers** 添加国内公共 DNS（如 `223.5.5.5`、`114.114.114.114`）并开启 **Override DNS servers**；同时 CI 切入大陆出口后的容器显式指定 `--dns 223.5.5.5 --dns 114.114.114.114`，直接经大陆出口解析公网域名，彻底规避容器内 DNS 撞上 `100.100.100.100` PeerAPI 被 ACL 静默丢弃的问题。CI 在切换出口前通过 Runner 默认网络准备好镜像和模型（并在切出口前立即写入 Actions 缓存，避免后续失败导致重复下载），同时从私有 R2 拉取并解密登录档案（避免经大陆出口慢速下载 R2 并占满隧道）；切入大陆出口后短暂等待路由生效，再核对选中设备名称、实际公网地址、中国大陆地区（依次探测 ipip、B 站、腾讯国内源与 Cloudflare 兜底，重试前 `tailscale ping` 保活，失败时打印完整错误链与脱敏 DNS/Tailscale 诊断）和抖音可达性，不符合就停止；取流优先尝试 `iesdouyin.com/share/video/<aweme_id>` 轻量移动端 SSR 通道，若受限或未直接命中则无缝切换至与本地登录容器对齐的 `Asia/Shanghai` + `zh-CN` 有界面 Chromium（含反检测/禁 QUIC/防 WebRTC 泄漏参数、动态端口与 `Referer` 导航、90 秒+45 秒自适应等待、按 `aweme_id` 精准匹配嵌入式数据与多轮退避重试），区分验证码拦截和平台受限原因；抖音处理结束后显式关闭出口，再通过 Runner 默认网络向 Telegram 交付，任务结束时彻底清理临时档案与结果目录。取流失败不会自动直连重试抖音。GitHub Actions 使用排队式 concurrency，避免同时改同一账号。

新 workflow 必须先合入默认分支，GitHub 才能接受 webhook 的 `workflow_dispatch`。PR review 期间只运行远端回归检查，不宣称生产机器人已经能完成真实抖音转录。

## 命令和结果

```text
shared-video-transcriber login
shared-video-transcriber upload
shared-video-transcriber restore
shared-video-transcriber model small
shared-video-transcriber transcribe '抖音分享文字或链接'
shared-video-transcriber transcribe --mode ocr '抖音分享文字或链接'
shared-video-transcriber transcribe --file /input/example.wav
shared-video-transcriber transcribe-job
shared-video-transcriber telegram-deliver
```

`transcribe-job` 从 `VIDEO_INPUT` 读取本次请求，将结果写到 `VIDEO_RESULT_DIR`，不把正文写进 CI 日志；`telegram-deliver` 从结果目录向 `TELEGRAM_CHAT_ID` 交付。只接收允许名单内的私聊 ID。`WHISPER_MODEL` 指向 ggml 模型文件；默认 small，语言默认中文。本地音视频入口用于诊断和远端回归，原文件不会被删除。

每次结果保存在独立的 `VIDEO_DATA_DIR/jobs/<任务 ID>`：`transcript.txt`、`transcript.srt`、Whisper 原始 `transcript.json`（语音路径）和统一结构的 `result.json`（包含 `source_type`: `audio` 或 `ocr`）。语音与画面字幕都识别不到有效文字时明确失败，不发送假文字。

抖音页面、登录接口和风控会变化。Cookie 存在不等于登录有效；跨设备恢复也不保证免验证码。过期后重新运行 Docker 登录。这里优先转录可访问视频的人声，无有效人声时自动兜底识别画面硬字幕（支持 `--mode auto|audio|ocr` 手动切换），不承诺付费内容、直播、图集和合集。

## 验证和实现来源

本地只做代码阅读、语法与差异检查；Rust 编译、测试、Docker 构建、真实 Chromium 与样例音频识别均在 GitHub Actions 运行。详细验收记录见 [tasklist.md](tasklist.md)，来源比较见 [设计说明](docs/DESIGN.md)。

MIT。语音识别基于 [ggml-org/whisper.cpp](https://github.com/ggml-org/whisper.cpp)；画面字幕 OCR 基于 [zibo-chen/newbee-ocr-cli](https://github.com/zibo-chen/newbee-ocr-cli)（[zibo-chen/ocr-rs](https://github.com/zibo-chen/ocr-rs)）；Docker 扫码登录基于 [linuxserver/docker-chromium](https://github.com/linuxserver/docker-chromium)、[FiloSottile/age](https://github.com/FiloSottile/age) 与 [C0verSnow/LearnWords](https://github.com/C0verSnow/LearnWords)；轻量移动端取流与隐身参数参考 [wujunwei928/parse-video](https://github.com/wujunwei928/parse-video) 与 [autoscrape-labs/pydoll](https://github.com/autoscrape-labs/pydoll)。
