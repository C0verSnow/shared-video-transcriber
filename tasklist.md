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

- [1796715656] 遇到的问题：`push` 触发的 `configuration` 检查与手动 `workflow_dispatch` 实测同时连接同一 Tailscale 大陆出口，造成短时连接超时和“无法检查实际出口”；通用解决步骤：等 `Rust and Docker checks` 全部跑完后再单独触发 `transcribe.yml` 远端实测，避免并发争抢出口节点。

## 想做：

- [1796715656] 等待 `Rust and Docker checks` 全部通过后，单独跑一次真实无声抖音视频（`https://v.douyin.com/ILLAEnWXEpE/`）远端实测，确认只发原有 3 个文件且文字去重干净。
- [1796715656] 全部检查与实测通过后，更新 PR #5 说明、合并 PR #5 并确认 Issue #4 关闭。

## 做完：

- [1796691292] 克隆仓库并切出功能分支 `feat/video-ocr-fallback`，读完现有 Rust 代码、Dockerfile 和 CI 工作流，确认仓库要求无 Python 源码树。
- [1796691292] 在 GitHub 检索同类开源方案并比较实现与许可证，选定 Apache-2.0 的 `zibo-chen/newbee-ocr-cli`（基于 `zibo-chen/ocr-rs` / PaddleOCR v6）作为离线命令行 OCR，并借鉴 `YaoFANGUK/video-subtitle-extractor` 的抽帧、静止水印过滤与相邻帧去重合并思路。
- [1796691292] 与用户对齐 3 个关键决策：无声自动兜底 + CLI `--mode`、全画面识别 + 自动过滤固定水印、沿用现有 3 个输出文件并在 `result.json` 与 Telegram 提示中注明来源。
- [1796691477] 新增 `src/ocr.rs`，更新 `src/media.rs`、`src/config.rs`、`src/main.rs`、`src/telegram.rs`、`src/lib.rs`、`Dockerfile`、`.github/workflows/tests.yml`、`tests/regression.rs`、`README.md` 与 `docs/DESIGN.md`。
- [1796691996] 推送分支并创建 PR #5，修正首轮 `rustfmt` 格式差异。
- [1796692445] 修复 Docker 端到端测试跨 UID 挂载 `/data` 导致的 `Operation not permitted` 问题。
- [1796692857] 在 `src/media.rs` 新增 `is_silent_pcm_wav` 静音前置检测及单测，解决 `whisper-cli` 纯静音幻觉；Docker OCR 端到端测试与 `https://v.douyin.com/ILLAEnWXEpE/` 首次 OCR 实测（run `47962373093`，166 帧约 20 秒）均通过。
- [1796695409] 升级 `src/ocr.rs` 为 60% 常驻文本过滤 + 相邻帧同位置区域去重，并补充 `ocr_suppresses_repeated_chapter_header_across_frames` 单元测试。
- [1796715656] 按用户最新要求彻底移除所有与 `LearnWords` 仓库及豆包大模型整理相关的代码、脚本、密钥、CI 步骤、测试和文档，恢复只发送原 3 个文件（`transcript.txt`、`transcript.srt`、`result.json`）与完成提示，并保留纯本地 OCR 去重优化。

## 没做：

- [1796691292] 不改 Cloudflare Worker，也不新增 Telegram 指令，保持现有 webhook 稳定。
- [1796691292] 不在本地执行编译、测试或 Docker 构建，统一交由 GitHub Actions 远端验证。
- [1796715656] 不再依赖 `LearnWords` 仓库或任何外部大模型做文字润色整理，完全保持本仓库独立。

## 在做：

- [1796715656] 按仓库约定先提交整理后的 `tasklist.md`（第 n-1 步），再提交移除 `LearnWords` 与模型整理的代码改动（第 n 步）并推送触发远端 CI 验证。
