# 本文档为4象限的任务清单，全文书写大白话

## 问题1及解决模板：无本地编译环境下 rustfmt 格式差异导致 CI 失败

- [1796691996] 遇到的问题：按仓库规定不在本地跑 Rust 工具链，提交后远端 CI 的 `cargo fmt --all -- --check` 报出折行格式差异；通用解决步骤：通过 `gh api --allow-escape-sequences repos/<owner>/<repo>/actions/jobs/<job_id>/logs` 读取 `Diff in` 精确行级差异，按 diff 逐行修正后推送复验。

## 问题2及解决模板：Docker 容器非 root 用户对宿主机挂载目录执行 chmod 0700 报 Operation not permitted

- [1796692445] 遇到的问题：GitHub Actions 宿主机 `runner`（uid 1001）创建的 `/tmp/video-ocr-data` 直接挂载为 `/data`，容器内 `transcriber`（uid 1000）启动时调用 `private_dir` 执行 `chmod 0700 /data` 触发 `Operation not permitted (os error 1)`；通用解决步骤：把宿主机 `chmod 777` 目录挂载到父路径（如 `/work-data`），将 `VIDEO_DATA_DIR` 指向其下由容器用户新建的子目录（如 `/work-data/state`），验证产物时同样用容器用户读取，避免跨 UID 权限冲突。

## 问题3及解决模板：whisper.cpp 在纯静音音轨上产生中文幻觉导致无法触发 OCR 兜底

- [1796692857] 遇到的问题：无声硬字幕视频包含一条静音 AAC 音轨时，`whisper-cli`（`ggml-tiny.bin` + `-l zh`）在纯静音上幻觉输出正常中文句子，使 `auto` 模式误判有有效人声而未切换 OCR；通用解决步骤：在调用 Whisper 之前先流式扫描 FFmpeg 提取出的 16-bit PCM WAV 峰值振幅，若全段低于静音阈值（peak < 128，约 -48 dBFS）直接跳过 Whisper 并返回无有效人声错误，从而稳定触发画面字幕 OCR 兜底。

## 问题4及解决模板：知识类短视频画面常驻标题/导航/章节头导致 OCR 逐行重复噪声

- [1796694253] 遇到的问题：真实抖音知识类视频实测时，画面顶部常驻标题栏、Tab 栏与多帧静止的章节头在每一帧都重复出现，导致 `transcript.txt` 每行前面都带一大段重复背景字；通用解决步骤：在 OCR 聚合层做两级过滤（全片 >=60% 帧出现的常驻文本直接剔除 + 相邻帧同位置相似区域只保留新增变化区域），并在远端 CI 只读复用 `LearnWords` 豆包网页会话将清洗后的文字稿整理为大白话 `summary.md` 再投递到 Telegram，豆包异常时自动兜底发原 3 个文件。

## 问题5及解决模板：豆包网页编辑器在合成 JS click 下未真正聚焦导致消息未发出

- [1796695409] 遇到的问题：首次实测（run `47965177780`）豆包档案恢复与登录校验均成功，但使用 JS `el.click()` + `Input.insertText` 后 `wait_for_answer` 等待 150 秒超时；通用解决步骤：改用真实 CDP 鼠标点击（`Input.dispatchMouseEvent`）定位输入框与发送按钮、写入后校验输入框字符数并在为空时走剪贴板 `paste` 事件兜底，同时在读取回复时过滤自身提问前缀并打印状态诊断日志。

## 想做：

- [1796695409] 恢复后排查实测 run `47966949897` 的转录失败日志，重新跑通 `https://v.douyin.com/ILLAEnWXEpE/` 的 OCR 去重 + 豆包大白话整理全链路验证。
- [1796695409] 用户核对 Telegram 收到的清洗后原文与大白话整理版满意后，合并 PR #5 并关闭 Issue #4。

## 做完：

- [1796691292] 克隆仓库并切出功能分支 `feat/video-ocr-fallback`，读完现有 Rust 代码、Dockerfile 和 CI 工作流，确认仓库要求无 Python 源码树。
- [1796691292] 在 GitHub 检索同类开源方案并比较实现与许可证，选定 Apache-2.0 的 `zibo-chen/newbee-ocr-cli`（基于 `zibo-chen/ocr-rs` / PaddleOCR v6）作为离线命令行 OCR，并借鉴 `YaoFANGUK/video-subtitle-extractor` 的抽帧、静止水印过滤与相邻帧去重合并思路。
- [1796691292] 与用户对齐 3 个关键决策：无声自动兜底 + CLI `--mode`、全画面识别 + 自动过滤固定水印、沿用现有 3 个输出文件并在 `result.json` 与 Telegram 提示中注明来源。
- [1796691477] 新增 `src/ocr.rs`，更新 `src/media.rs`、`src/config.rs`、`src/main.rs`、`src/telegram.rs`、`src/lib.rs`、`Dockerfile`、`.github/workflows/tests.yml`、`tests/regression.rs`、`README.md` 与 `docs/DESIGN.md`。
- [1796691996] 推送分支并创建 PR #5，修正首轮 `rustfmt` 格式差异。
- [1796692445] 修复 Docker 端到端测试跨 UID 挂载 `/data` 导致的 `Operation not permitted` 问题。
- [1796692857] 在 `src/media.rs` 新增 `is_silent_pcm_wav` 静音前置检测及单测，解决 `whisper-cli` 纯静音幻觉；Docker OCR 端到端测试与 `https://v.douyin.com/ILLAEnWXEpE/` 首次 OCR 实测（run `47962373093`，166 帧约 20 秒）均通过。
- [1796694253] 检索 GitHub 开源经验（`BiliNote`、`AI-Video-Transcriber`）并参考 `LearnWords` 仓库：升级 `src/ocr.rs` 跨帧区域去重与 60% 静态元素过滤，新增 `src/doubao.rs`（`doubao-polish` 子命令）与 `scripts/restore-doubao-profile.mjs` 只读复用 `LearnWords` 豆包档案，升级 `src/telegram.rs` 与 `.github/workflows/transcribe.yml` 投递大白话整理版。
- [1796695409] 修正 `STATIC_FRAME_RATIO` 为 `0.60` 并将 `src/doubao.rs` 升级为真实 CDP 点击 + 输入校验 + 粘贴兜底（commit `f5e5ba9`）；PR #5 核心检查（`rust` 含全部单测、`webhook`、`docker` 含 OCR 端到端测试）全部通过。

## 没做：

- [1796691292] 不改 Cloudflare Worker，也不新增 Telegram 指令，保持现有 webhook 稳定。
- [1796691292] 不在本地执行编译、测试或 Docker 构建，统一交由 GitHub Actions 远端验证。
- [1796694253] 只读借用 `LearnWords` 的豆包加密浏览器档案，不回写或修改 Supabase 中原有档案。
- [1796695409] 按用户指令先暂停，暂不继续排查 run `47966949897`、暂不合并 PR #5。

## 在做：

- [1796695409] 已暂停等待用户下次指令；最新代码在分支 `feat/video-ocr-fallback`（`f5e5ba9`），`tasklist.md` 已同步更新。
