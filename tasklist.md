# 本文档为4象限的任务清单，全文书写大白话

## 问题1及解决模板：无本地编译环境下 rustfmt 格式差异导致 CI 失败

- [1796691996] 遇到的问题：按仓库规定不在本地跑 Rust 工具链，提交后远端 CI 的 `cargo fmt --all -- --check` 报出折行格式差异；通用解决步骤：通过 `gh api --allow-escape-sequences repos/<owner>/<repo>/actions/jobs/<job_id>/logs` 读取 `Diff in` 精确行级差异，按 diff 逐行修正后推送复验。

## 问题2及解决模板：Docker 容器非 root 用户对宿主机挂载目录执行 chmod 0700 报 Operation not permitted

- [1796692445] 遇到的问题：GitHub Actions 宿主机 `runner`（uid 1001）创建的 `/tmp/video-ocr-data` 直接挂载为 `/data`，容器内 `transcriber`（uid 1000）启动时调用 `private_dir` 执行 `chmod 0700 /data` 触发 `Operation not permitted (os error 1)`；通用解决步骤：把宿主机 `chmod 777` 目录挂载到父路径（如 `/work-data`），将 `VIDEO_DATA_DIR` 指向其下由容器用户新建的子目录（如 `/work-data/state`），验证产物时同样用容器用户读取，避免跨 UID 权限冲突。

## 问题3及解决模板：whisper.cpp 在纯静音音轨上产生中文幻觉导致无法触发 OCR 兜底

- [1796692857] 遇到的问题：无声硬字幕视频包含一条静音 AAC 音轨时，`whisper-cli`（`ggml-tiny.bin` + `-l zh`）在纯静音上幻觉输出正常中文句子，使 `auto` 模式误判有有效人声而未切换 OCR；通用解决步骤：在调用 Whisper 之前先流式扫描 FFmpeg 提取出的 16-bit PCM WAV 峰值振幅，若全段低于静音阈值（peak < 128，约 -48 dBFS）直接跳过 Whisper 并返回无有效人声错误，从而稳定触发画面字幕 OCR 兜底。

## 问题4及解决模板：知识类短视频画面常驻标题/导航/章节头导致 OCR 逐行重复噪声

- [1796694253] 遇到的问题：真实抖音知识类视频实测时，画面顶部常驻标题栏、Tab 栏与多帧静止的章节头在每一帧都重复出现，导致 `transcript.txt` 每行前面都带一大段重复背景字；通用解决步骤：在 OCR 聚合层做纯本地两级去重过滤——全片超过 60% 帧出现的常驻文本直接剔除，同时相邻帧同位置相似区域只保留新增变化区域，直接输出干净的 TXT、SRT 和 JSON，不引入外部大模型或跨仓库依赖。

## 问题5及解决模板：多个远端任务并发占用同一 Tailscale 出口导致网络检查超时

- [1796715656] 遇到的问题：`push` 触发的 `configuration` 检查与手动 `workflow_dispatch` 实测同时连接同一 Tailscale 大陆出口，造成短时连接超时和“无法检查实际出口”；通用解决步骤：等 `Rust and Docker checks` 全部跑完后再单独触发 `transcribe.yml` 远端实测，避免并发争抢出口节点，并在出口检查与 `scripts/check-deployment.mjs` 中增加短暂退避重试。

## 问题6及解决模板：经大陆 Tailscale 出口访问 R2 与 CDP `Page.navigate` 20 秒超时

- [1796893262] 遇到的问题：run `48505159410` 中，切换 Tailscale 大陆出口后才去拉取 Cloudflare R2 登录档案耗时 4 分 43 秒（另一轮甚至耗时 6 分 04 秒），紧接着 Chromium 打开抖音页面时 CDP `Page.navigate` 卡超过硬编码的 20 秒且无重试，直接报 `操作未完成：浏览器操作超时：Page.navigate`；此外 `Browser::navigate` 未检查 CDP `errorText`、首页验证后未停掉推荐流加载、视频下载只试首个 CDN 且无重试、出口检查与 Telegram 交付均无重试；通用解决步骤：在 `transcribe.yml` 与 `tests.yml` 中把 R2 档案恢复提前到切换 Tailscale 出口之前（直连 R2 数秒完成，任务结束 `always()` 彻底清理）；把 `Page.navigate` 超时提升到 60 秒、检查 `errorText` 并最多重试 3 次（重试前 `Page.stopLoading`）；登录通过后立即 `stop_loading` 停止首页视频流；为 `aweme/detail` 解析容错、视频多线路镜像下载重试、R2 恢复重试、Tailscale 出口检查重试和 Telegram 交付重试兜底。

## 问题7及解决模板：大陆 Tailscale 出口直连海外 `www.cloudflare.com/cdn-cgi/trace` 或 Node `undici` 10 秒连接超时

- [1796893793] 遇到的问题：run `48014304576`、`48202753718`、`48510491480` 和 `48514406238` 中，通过大陆出口 `armbian` 请求海外 `www.cloudflare.com/cdn-cgi/trace` 或用 Node 内置 `fetch`（固定 10 秒 `connectTimeout` 且尝试 IPv6）频繁报 `UND_ERR_CONNECT_TIMEOUT`；通用解决步骤：切出口前先 `tailscale ping` 预热隧道；出口地区探测改为国内 `https://myip.ipip.net/json` 优先 + `https://www.cloudflare.com/cdn-cgi/trace` 兜底；`scripts/check-deployment.mjs` 改用 `curl -4 --connect-timeout 20 --max-time 25` 规避 Node `undici` 10 秒硬限制与 IPv6 卡死。

## 问题8及解决模板：容器内 `NamedTempFile` 默认 `0600` 权限导致 GitHub Actions 模型缓存保存失败

- [1796895442] 遇到的问题：在 run `48515608493` 中，容器内 `transcriber`（uid 1000）用 `NamedTempFile` 下载并持久化 `/tmp/video-models/ggml-small.bin`，默认权限为 `0600`，任务结束时宿主机 `runner`（uid 1001）执行 `actions/cache@v4` 打包时报 `/usr/bin/tar: Cannot open: Permission denied`，导致模型每次重新下载；通用解决步骤：公开模型文件持久化后显式设置 `0o644` 权限，让宿主机缓存步骤可读。

## 问题9及解决模板：经大陆 Tailscale 中转打开抖音视频页单次 60 秒无重试、首页流未卸载、`Network.getResponseBody` 丢响应体与模型缓存失败跳过

- [1796905792] 遇到的问题：run `48521561058`（job `149065341167`）中，R2 恢复、Tailscale 出口检查与抖音首页验登录均在数秒内通过，但打开目标视频链接 `https://v.douyin.com/MQ_Bp9xZCmw/` 后等待 60 秒未捕获到视频信息直接失败，且日志看不出死因；后续 run `48545107125` 的新增诊断日志实证 `aweme/detail` 确实会触发 `Network.getResponseBody：No resource with given identifier found`；同时验登录只调了 `Page.stopLoading` 未切 `about:blank`（首页流抢带宽）、缺 `RENDER_DATA` 和 DOM `<video>` 兜底、`actions/cache@v4` 任务失败时跳过保存 488MB 模型、`telegram-deliver` 发完失败通知仍返回退出码 1 与最后一步重复报红；通用解决步骤：验登录通过后切 `about:blank` 卸载首页流；将 CDP 缓存升至 50MB/20MB，支持 `aweme/detail`（v1/v2）、`window._ROUTER_DATA`、`RENDER_DATA`（含驼峰 `playAddr`/`bitRateList`）及页面 `<video>` 兜底，遇到 `Network.getResponseBody` 读取失败立即触发嵌入式 SSR 兜底；借鉴 `Evil0ctal/Douyin_TikTok_Download_API` 与 `jiji262/douyin-downloader` 区分 `filter_detail.filter_reason`、风控与验证码并输出脱敏诊断日志，非致命场景自动重试最多 3 轮（已跳转规范 `/video/<id>` 时直接复用）；workflow 改为 `actions/cache/restore@v4` + 模型准备后立刻 `actions/cache/save@v4`；`telegram-deliver` 成功送达失败通知后返回 0，交由 `Preserve transcription failure status` 统一保留失败状态。

## 问题10及解决模板：Rust `reqwest` 未绑定 IPv4 导致经大陆 Tailscale 出口访问双栈域名卡 IPv6 超时

- [1796905792] 遇到的问题：在 PR #9 的 `configuration` 检查（job `149140800806`）中，同机用 `curl -4` 的 `check-deployment.mjs` 6 秒通过，但随后 `src/network.rs` 的 `reqwest` 探测 `myip.ipip.net/json` 与 `www.cloudflare.com/cdn-cgi/trace` 连续 3 轮均卡满 15 秒连接超时失败（总耗时 102 秒），原因是 `reqwest`/`hyper` 默认无 Happy Eyeballs，对双栈域名先试 IPv6 而在大陆 Tailscale 出口上 IPv6 黑洞丢包；通用解决步骤：在 `src/network.rs` 与 `src/media.rs` 构造 `reqwest::blocking::Client` 时显式加 `.local_address(IpAddr::V4(Ipv4Addr::UNSPECIFIED))` 锁定 IPv4，并在探测失败时打印脱敏的探测 URL 与错误原因。

## 问题11及解决模板：7 天过期 CI 登录镜像与目标视频页风控/高延迟 `readyState=interactive`

- [1797563136] 遇到的问题：Run `49240117872`（链接 `https://v.douyin.com/5rrrLdlaP2Q/`）首页验登录有效，但打开目标视频页 `/video/7708739702790459569` 时受高延迟 DERP 隧道、CI 容器 `UTC`/`en-US` 环境与大陆出口矛盾、QUIC/后台流量阻塞、从 `about:blank` 无 `Referer` 3 秒高频连刷 3 次叠加影响，前两轮卡在 `readyState=interactive detail_seen=0`，第 3 轮命中滑块安全验证；同时旧 `scripts/login.mjs` 依赖 7 天过期的 `amd64` CI artifact `docker-login-image`，超期后本机无法扫码刷新；通用解决步骤：新增借鉴 `LearnWords` / `TGMusic` 的 `docker-compose.login.yml` + `scripts/docker-login.sh` + `scripts/docker-session.mjs`（固定多架构 `linuxserver/chromium` + `node:22-bookworm-slim` + 固定 SHA-256 `age v1.4.0`，零 Python、100% 兼容 Rust R2 `age` 档案，支持 `--verify-url` 同步验目标视频页）；在 `Dockerfile`/`src/browser.rs`/`src/media.rs` 补齐 `Asia/Shanghai` + `zh-CN` + `1440x1000` + 反检测/防 WebRTC 泄漏/禁 QUIC 启动参数、`Referer` 透传、90 秒+45 秒自适应等待、10-15 秒长退避、`iesdouyin.com/share/video/<aweme_id>` 轻量 SSR 通道、`aweme_id` 精准匹配与 `Network.requestWillBeSent` 全链路诊断。

## 问题12及解决模板：抖音正常页面常驻隐藏 `nocaptcha-container`（`rmc-nocaptcha`）iframe 导致验证码误判

- [1797566424] 遇到的问题：本机 Docker Chromium 实测已登录抖音首页时，`profile/self` 返回 `status_code=0` 且账号已登录，但页面仍被误判为 `CAPTCHA_REQUIRED`；通过 CDP 现场取证发现抖音正常页面会常驻一个不可见的后台遥测 iframe（`id="nocaptcha-container"`、`src=".../rc-verifycenter/rmc-nocaptcha/..."`、`visible=false`），旧选择器 `iframe[src*="verify"], iframe[src*="captcha"]` 未校验可见性且未排除 `nocaptcha`，同样会在 Run `49240117872` 目标页触发假阳性验证码中止；通用解决步骤：在 `src/media.rs`（`inspect_page_state` 与 `is_verify_network_url`）与 `scripts/docker-session.mjs` 统一排除 `id`/`src`/`url` 含 `nocaptcha` 的元素与请求，并仅将实际可见（`display !== 'none'`、`visibility !== 'hidden'`、宽高 `> 10px`）的验证码 DOM 判定为安全验证。

## 问题13及解决模板：Debian Chromium 缺 `chromium-l10n`/`zh_CN.UTF-8` 忽略 `--lang=zh-CN` 与 `age v1.4.0` 默认生成 PQ 密钥

- [1797566424] 遇到的问题：CI `docker` 阶段新增的 `browser-check` 校验出 Debian `bookworm-slim` 下即使传入 `--lang=zh-CN`，`navigator.language` 仍回退为 `en-US`；同时 `FiloSottile/age` `v1.4.0` 的 `age-keygen` 默认生成后量子混合密钥（`AGE-SECRET-KEY-PQ-1...`），导致单测筛选经典 X25519 密钥前缀失败；通用解决步骤：`Dockerfile` 补装 `chromium-l10n` 与 `locales` 并生成 `zh_CN.UTF-8`、设 `LANG=zh_CN.UTF-8` / `LANGUAGE=zh_CN:zh`，`src/browser.rs` 同步透传中文环境变量；调用 `age-keygen` 生成经典 X25519 密钥时显式传 `-pq=false`。

## 问题14及解决模板：Tailscale 出口 PeerAPI DNS 被 ACL 静默丢弃叠加跨境抖动导致探测全超时且错误链被隐藏

- [1798735157] 遇到的问题：run `52206356113`（job `161439663257`）与 PR #13 验证中的 job `164105282413` 中，`tailscale ping` 正常且 exit node 在线，但切出口后容器内探测全部超时；登录 `armbian`（`100.124.220.89`）核查日志及新增诊断（`dns=failed (Temporary failure in name resolution)`）双双实证：Tailnet 开启 MagicDNS 但 ACL 未放行 PeerAPI DNS 端口（`43877`），容器沿用宿主机 `100.100.100.100` 发 DNS 查询被静默 Drop，叠加跨境 UDP 抖动造成超时，同时旧代码只打印 `reqwest` 顶层文案隐藏底层错误链、切完 `--exit-node` 未等路由生效、重试未 `tailscale ping` 保活、国内探测源单一；通用解决步骤：在 `transcribe.yml` 与 `tests.yml` 切出口后的 `docker run` 显式加 `--dns 223.5.5.5 --dns 114.114.114.114` 直接走大陆出口解析公网域名（同时建议在 Tailscale Admin Console 的 DNS -> Global nameservers 配置国内公共 DNS 并打开 Override DNS servers）；在 `src/network.rs` 展开 `std::error::Error::source()` 完整错误链并增加失败后的脱敏 DNS + `tailscale status` 诊断，补充 B 站与腾讯国内 HTTPS 出口探测源并携带 `User-Agent`，重试前执行 `tailscale ping` 保活，在 `transcribe.yml`/`tests.yml` 与 `scripts/check-deployment.mjs` 切出口后等待 2 秒。

## 想做：

- [1798734682] 等待最终整理提交的 `Rust and Docker checks` 全绿后合并 PR #13 至 `main`，确认 Issue #12 自动关闭。

## 做完：

- [1796691292] 克隆仓库并切出功能分支 `feat/video-ocr-fallback`，读完现有 Rust 代码、Dockerfile 和 CI 工作流，确认仓库要求无 Python 源码树。
- [1796691292] 在 GitHub 检索同类开源方案并比较实现与许可证，选定 Apache-2.0 的 `zibo-chen/newbee-ocr-cli`（基于 `zibo-chen/ocr-rs` / PaddleOCR v6）作为离线命令行 OCR，并借鉴 `YaoFANGUK/video-subtitle-extractor` 的抽帧、静止水印过滤与相邻帧去重合并思路。
- [1796691292] 与用户对齐 3 个关键决策：无声自动兜底 + CLI `--mode`、全画面识别 + 自动过滤固定水印、沿用现有 3 个输出文件并在 `result.json` 与 Telegram 提示中注明来源。
- [1796691477] 新增 `src/ocr.rs`，更新 `src/media.rs`、`src/config.rs`、`src/main.rs`、`src/telegram.rs`、`src/lib.rs`、`Dockerfile`、`.github/workflows/tests.yml`、`tests/regression.rs`、`README.md` 与 `docs/DESIGN.md`。
- [1796691996] 推送分支并创建 PR #5，修正首轮 `rustfmt` 格式差异。
- [1796692445] 修复 Docker 端到端测试跨 UID 挂载 `/data` 导致的 `Operation not permitted` 问题。
- [1796692857] 在 `src/media.rs` 新增 `is_silent_pcm_wav` 静音前置检测及单测，解决 `whisper-cli` 纯静音幻觉；Docker OCR 端到端测试与 `https://v.douyin.com/ILLAEnWXEpE/` 首次 OCR 实测（run `47962373093`，166 帧约 20 秒）均通过。
- [1796695409] 升级 `src/ocr.rs` 为 60% 常驻文本过滤 + 相邻帧同位置区域去重，并补充 `ocr_suppresses_repeated_chapter_header_across_frames` 单元测试。
- [1796715656] 按用户最新要求彻底移除所有与 `LearnWords` 仓库及豆包大模型整理相关的代码、脚本、密钥、CI 步骤、测试和文档，恢复只发送原 3 个文件（`transcript.txt`、`transcript.srt`、`result.json`）与完成提示，并保留纯本地 OCR 去重优化，随后合并 PR #5。
- [1796893096] 排查 Issue #6 指向的失败运行 `48505159410` 及近期失败运行（`48202753718`、`48014304576`），定位根因：经大陆出口拉取 R2 耗时 4-6 分钟、`Page.navigate` 20 秒超时无重试、出口检查无重试、视频下载仅试单线路等。
- [1796893262] 在新分支 `fix/issue-6-reliability` 完成 `src/browser.rs`、`src/media.rs`、`src/network.rs`、`src/profile.rs`、`src/telegram.rs`、`src/main.rs`、`scripts/check-deployment.mjs`、`.github/workflows/transcribe.yml`、`.github/workflows/tests.yml`、`tests/regression.rs` 与 `README.md` 的修复并创建 PR #7。
- [1796893793] 修正全部 `rustfmt` 与 `clippy` 问题，将大陆出口探测升级为 `myip.ipip.net/json` 优先 + `www.cloudflare.com/cdn-cgi/trace` 兜底，PR checks（run `48514414132`）全部通过。
- [1796895442] 用 Issue #6 原失败链接 `https://v.douyin.com/MQ_Bp9xZCmw/` 跑通 `transcribe.yml` 远端实测（run `48515608493`，总耗时 4 分 09 秒）：R2 直连恢复仅耗时约 7 秒（原 4 分 43 秒）、出口检查 9 秒通过、登录验证 4 秒通过、目标页取流 41 秒成功（证实原 20 秒超时必挂），3 个结果文件成功交付 Telegram。
- [1796895442] 同步修掉实测日志中发现的 `ggml-small.bin` `0600` 权限导致 `actions/cache@v4` 无法缓存模型的问题，以及 `scripts/check-deployment.mjs` 中 Node `undici` 10 秒连接超时限制，随后合并 PR #7 并关闭 Issue #6。
- [1796903504] 排查 Issue #8 指向的失败运行 `48521561058`（job `149065341167`），在 GitHub 检索并比较 `Evil0ctal/Douyin_TikTok_Download_API`（Apache-2.0）与 `jiji262/douyin-downloader`（MIT）对抖音 `aweme/detail` 风控与 `filter_detail` 分类的处理，向用户用大白话确认 5 项潜在问题并切出 `fix/issue-8-video-extraction` 分支。
- [1796903504] 完成 `src/browser.rs`、`src/media.rs`、`src/telegram.rs`、`.github/workflows/transcribe.yml`、`tests/regression.rs`、`docs/DESIGN.md` 与 `README.md` 改动并创建 PR #9。
- [1796905792] 修正 CI 检出的 1 处 `rustfmt` 折行、1 处 `clippy::sliced_string_as_bytes`，并顺带定位修掉 `configuration`（job `149140800806`）中 `reqwest` 未锁 IPv4 导致大陆出口探测卡 IPv6 超时的问题；`Rust and Docker checks`（run `48544015197`）全部通过。
- [1796905792] 用原失败链接 `https://v.douyin.com/MQ_Bp9xZCmw/` 跑通 `transcribe.yml` 远端实测（run `48545107125`，5 分 17 秒）：488MB Whisper 模型在切 Tailscale 前成功写入缓存（`Cache saved with key: whisper-cpp-v1.9.5-small`），并实证 `aweme/detail` 出现 `No resource with given identifier found` 后被新增的嵌入式 SSR 兜底在 1.5 秒内救回，4.2 秒下完视频并完成转文字与 Telegram 三文件交付，随后合并 PR #9 并关闭 Issue #8。
- [1797563136] 排查 Issue #10 指向的失败运行 `49240117872`（链接 `https://v.douyin.com/5rrrLdlaP2Q/`）并结合只读深挖审计与 GitHub 活跃开源项目核对（`C0verSnow/LearnWords`、`C0verSnow/TGMusic`、`linuxserver/docker-chromium`、`FiloSottile/age`、`wujunwei928/parse-video`、`autoscrape-labs/pydoll`），完成本机 Docker Chromium 三容器零 Python 扫码登录方案及全仓 P0/P1/P2 修复与对应测试、文档更新，并创建 PR #11。
- [1797566424] 修正 CI 检出的 `rustfmt` 折行、`webhook.test.js` 畸形 URL 用例、`Dockerfile` 中文 locale（`chromium-l10n` + `zh_CN.UTF-8`）及 `age-keygen -pq=false` 问题；本机 `http://127.0.0.1:3000` 启动多架构 `linuxserver/chromium` 引导主人完成抖音扫码与安全验证，现场定位并修复隐藏 `nocaptcha-container`（`rmc-nocaptcha`）误判验证码的真实缺陷，自动通过 `--verify-url https://v.douyin.com/5rrrLdlaP2Q/` 复检、优雅停容器（`ExitCode=0`）并加密上传新档案 `profiles/douyin/07c04d27-0c13-4a8c-9cd3-772f3d6a6569.tar.gz.age`（348 个文件，12.9 MB）至私有 R2、更新 `latest.json` 并清理本机明文。
- [1797566424] 远端 `Rust and Docker checks`（push Run `50217805127` 与 PR Run `50217811076`）全绿：`rust`（含 Node `age` -> Rust `decrypt_archive` 互操作测试与 Python-free 检查）、`webhook`（含 `tests/docker-login.test.mjs`）、`docker`（含 `Asia/Shanghai` + `zh-CN` + `webdriver=false` 检查、预构建 `linuxserver/chromium` GUI+CDP 探针、Whisper 与 OCR）及 `configuration`（实测新 R2 档案在全新 Ubuntu Runner 解密恢复并通过 Tailscale `armbian` 大陆出口完成抖音真实登录校验，`Chrome/156.0.8078.149` 无版本回退告警）全部通过。
- [1797566424] 用 Issue #10 原失败链接 `https://v.douyin.com/5rrrLdlaP2Q/` 触发 `transcribe.yml` 远端全链路实测（Run `50218693011`）：5.2 秒通过新增 `iesdouyin.com/share/video/<aweme_id>/` 移动端轻量 SSR 通道解析出视频地址（0 验证码、0 桌面慢加载）、下载音视频、完成 Whisper 转文字并成功交付 TXT/SRT/JSON 至 Telegram。
- [1798687880] 排查失败运行 `52206356113`（job `161439663257`），切出分支 `fix/tailscale-exit-probe`，修复 `src/network.rs`、`scripts/check-deployment.mjs`、`.github/workflows/transcribe.yml`、`.github/workflows/tests.yml` 与 `tests/regression.rs` 中的出口探测错误链隐藏、探测源单一、切出口未等待、重试缺 `tailscale ping` 保活及诊断信息不足问题。
- [1798733099] SSH 登录 `192.168.1.245`（`armbian`）核查 12-28 日志与系统网络状态：确认节点本身在线、外网通、`ip_forward=1`、`ts-forward`/`ts-postrouting` 规则正常；但抓到 `tailscaled` 持续打印 `Drop: TCP{runner -> 100.124.220.89:43877} 60 no rules matched`（PeerAPI DNS 端口被 Tailscale ACL 静默丢弃），叠加 12-28 当时 Azure `eastus2` 到广州电信直连 UDP 链路抖动导致探测超时。
- [1798733343] 同步更新 `README.md`、`docs/DESIGN.md` 与 `tasklist.md`，记录 Tailscale DNS 配置建议、多国内探测源、保活与失败诊断改动，并完成 `scripts/check-deployment.mjs` 静态语法检查。
- [1798734682] 推送 `fix/tailscale-exit-probe` 并创建 PR #13（关联 `Closes #12`），根据 CI 日志修正 `src/network.rs` 与 `tests/regression.rs` 两处 `rustfmt` 折行；远端 `Rust and Docker checks`（push Run `52997928568` 及 PR checks）全部通过，含 `rust`、`webhook`、`docker` 与实测 `armbian` 出口及登录恢复的 `configuration`。
- [1798734682] 触发 `transcribe.yml` 用原失败链接 `https://v.douyin.com/CPd4SrCkg7M/` 完成远端全链路实测（Run `52998934840`，7 分 27 秒），出口检查、取流转文字与 Telegram 三文件交付全部成功。
- [1798735157] 在 PR #13 复验 job `164105282413` 中，新增出口诊断实锤捕获 `dns=failed (Temporary failure in name resolution)`（容器沿用宿主机 `100.100.100.100` 撞上 `armbian:43877` PeerAPI ACL Drop）；随即在 `transcribe.yml` 与 `tests.yml` 切出口后的 `docker run` 显式增加 `--dns 223.5.5.5 --dns 114.114.114.114`，并将 `src/network.rs` 超时调回 15s/25s，同步更新文档与任务记录。

## 没做：

- [1796691292] 不改 Cloudflare Worker，也不新增 Telegram 指令，保持现有 webhook 稳定。
- [1796691292] 不在本地执行编译、测试或 Docker 构建，统一交由 GitHub Actions 远端验证。
- [1796715656] 不再依赖 `LearnWords` 仓库或任何外部大模型做文字润色整理，完全保持本仓库独立。

## 在做：

- [1798735157] 推送 `--dns 223.5.5.5 --dns 114.114.114.114` 彻底修复提交，等待 PR #13 远端 checks 全绿后合并至 `main` 并关闭 Issue #12。
