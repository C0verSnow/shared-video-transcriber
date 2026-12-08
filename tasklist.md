# 本文档为4象限的任务清单，全文书写大白话

## 问题1及解决模板：无本地编译环境下 rustfmt 格式差异导致 CI 失败

- [1796691996] 遇到的问题：按仓库规定不在本地跑 Rust 工具链，提交后远端 CI 的 `cargo fmt --all -- --check` 报出 2 处折行格式差异；通用解决步骤：直接通过 `gh api --allow-escape-sequences repos/<owner>/<repo>/actions/jobs/<job_id>/logs` 读取 `Diff in` 精确行级差异，按 diff 逐行修正后推送复验。

## 问题2及解决模板：Docker 容器非 root 用户对宿主机挂载目录执行 chmod 0700 报 Operation not permitted

- [1796692445] 遇到的问题：GitHub Actions 宿主机 `runner`（uid 1001）创建的 `/tmp/video-ocr-data` 直接挂载为 `/data`，容器内 `transcriber`（uid 1000）启动时调用 `private_dir` 执行 `chmod 0700 /data` 触发 `Operation not permitted (os error 1)`；通用解决步骤：把宿主机 `chmod 777` 目录挂载到父路径（如 `/work-data`），将 `VIDEO_DATA_DIR` 指向其下由容器用户新建的子目录（如 `/work-data/state`），验证产物时同样用容器用户读取，避免跨 UID 权限冲突。

## 问题3及解决模板：whisper.cpp 在纯静音音轨上产生中文幻觉导致无法触发 OCR 兜底

- [1796692857] 遇到的问题：无声硬字幕视频包含一条静音 AAC 音轨时，`whisper-cli`（`ggml-tiny.bin` + `-l zh`）在纯静音上幻觉输出正常中文句子，使 `auto` 模式误判有有效人声而未切换 OCR；通用解决步骤：在调用 Whisper 之前先流式扫描 FFmpeg 提取出的 16-bit PCM WAV 峰值振幅，若全段低于静音阈值（peak < 128，约 -48 dBFS）直接跳过 Whisper 并返回无有效人声错误，从而稳定触发画面字幕 OCR 兜底。

## 问题4及解决模板：知识类短视频画面常驻标题/导航/章节头导致 OCR 逐行重复噪声

- [1796694253] 遇到的问题：真实抖音知识类视频实测时，画面顶部常驻标题栏、Tab 栏与多帧静止的章节头在每一帧都重复出现，导致 `transcript.txt` 每行前面都带一大段重复背景字；通用解决步骤：在 OCR 聚合层做两级过滤（全片 >=50% 帧出现的常驻文本直接剔除 + 相邻帧同位置相似区域只保留新增变化区域），并在远端 CI 复用现有 `LearnWords` 豆包网页会话将清洗后的文字稿整理为大白话 `summary.md` 再投递到 Telegram，豆包异常时自动兜底发原 3 个文件。

## 想做：

- [1796694253] 等 PR #5 远端 CI 与真实抖音链接 `https://v.douyin.com/ILLAEnWXEpE/` 的豆包大白话整理实测通过后，由用户确认合并 PR #5 并关闭 Issue #4。

## 做完：

- [1796691292] 克隆仓库并切出功能分支 `feat/video-ocr-fallback`，读完现有 Rust 代码、Dockerfile 和 CI 工作流，确认仓库要求无 Python 源码树。
- [1796691292] 在 GitHub 检索同类开源方案并比较实现与许可证，选定 Apache-2.0 的 `zibo-chen/newbee-ocr-cli`（基于 `zibo-chen/ocr-rs` / PaddleOCR v6）作为离线命令行 OCR，并借鉴 `YaoFANGUK/video-subtitle-extractor` 的抽帧、静止水印过滤与相邻帧去重合并思路。
- [1796691292] 与用户对齐 3 个关键决策：无声自动兜底 + CLI `--mode`、全画面识别 + 自动过滤固定水印、沿用现有 3 个输出文件并在 `result.json` 与 Telegram 提示中注明来源。
- [1796691477] 新增 `src/ocr.rs`，实现 FFmpeg 抽帧、调用 `nbocr batch -f jsonl` 批量识别、静态水印过滤、按阅读顺序拼行、相邻帧相似度合并与 SRT 生成。
- [1796691477] 更新 `src/media.rs`、`src/config.rs`、`src/main.rs`、`src/telegram.rs`、`src/lib.rs`，实现无有效人声（含纯 BGM/音乐标记）自动切换 OCR 兜底、CLI `--mode auto|audio|ocr`、`result.json` 的 `source_type` 字段及 Telegram 来源提示。
- [1796691477] 更新 `Dockerfile` 集成带 SHA256 校验的 `nbocr` v0.2.3 二进制，更新 `.github/workflows/tests.yml` 增加无声硬字幕视频 OCR 端到端 CI 验证，并补充 `tests/regression.rs`、`README.md` 与 `docs/DESIGN.md`。
- [1796691996] 推送分支并创建 PR #5，根据首轮 CI 日志修正 `src/media.rs` 与 `src/ocr.rs` 的 2 处 `rustfmt` 折行格式；Rust 与 webhook 检查已全部通过。
- [1796692445] 修复 Docker 端到端测试跨 UID 挂载 `/data` 导致的 `Operation not permitted` 问题，改为挂载 `/work-data` 并设置 `VIDEO_DATA_DIR=/work-data/state`。
- [1796692857] 根据 Docker 端到端测试日志定位到 `whisper-cli` 在纯静音音轨上幻觉输出中文句子，在 `src/media.rs` 新增 `is_silent_pcm_wav` 静音前置检测并补充单元测试；Docker 端到端测试与真实抖音链接 `https://v.douyin.com/ILLAEnWXEpE/` 首次实测均已通过。
- [1796694253] 根据用户反馈的真实 OCR 重复标题问题，检索 GitHub 开源经验（`BiliNote`、`AI-Video-Transcriber`）并参考 `LearnWords` 仓库的豆包网页会话架构：升级 `src/ocr.rs` 跨帧区域去重与 50% 静态元素过滤，新增 `src/doubao.rs`（`doubao-polish` 子命令）与 `scripts/restore-doubao-profile.mjs` 只读复用 `LearnWords` 豆包档案整理大白话，升级 `src/telegram.rs` 与 `.github/workflows/transcribe.yml` 在发送原 3 个文件后附发大白话整理版，并补充单测与 `docs/DESIGN.md`。

## 没做：

- [1796691292] 不改 Cloudflare Worker，也不新增 Telegram 指令，保持现有 webhook 稳定。
- [1796691292] 不在本地执行编译、测试或 Docker 构建，统一交由 GitHub Actions 远端验证。
- [1796694253] 只读借用 `LearnWords` 的豆包加密浏览器档案，不回写或修改 Supabase 中原有档案。

## 在做：

- [1796694253] 提交并推送 OCR 清洗 + 豆包大白话整理改动，等待 PR #5 CI 并再次用 `https://v.douyin.com/ILLAEnWXEpE/` 远端实测。
