# 本文档为4象限的任务清单，全文书写大白话

## 想做：

- [1796691477] 推送功能分支并创建 PR，等待 GitHub Actions 远端完成 Rust 格式检查、单元测试、Clippy、Docker 构建及无声硬字幕视频 OCR 端到端测试。
- [1796691477] 远端 CI 全部通过后合并 PR 并关闭 Issue #4。

## 做完：

- [1796691292] 克隆仓库并切出功能分支 `feat/video-ocr-fallback`，读完现有 Rust 代码、Dockerfile 和 CI 工作流，确认仓库要求无 Python 源码树。
- [1796691292] 在 GitHub 检索同类开源方案并比较实现与许可证，选定 Apache-2.0 的 `zibo-chen/newbee-ocr-cli`（基于 `zibo-chen/ocr-rs` / PaddleOCR v6）作为离线命令行 OCR，并借鉴 `YaoFANGUK/video-subtitle-extractor` 的抽帧、静止水印过滤与相邻帧去重合并思路。
- [1796691292] 与用户对齐 3 个关键决策：无声自动兜底 + CLI `--mode`、全画面识别 + 自动过滤固定水印、沿用现有 3 个输出文件并在 `result.json` 与 Telegram 提示中注明来源。
- [1796691477] 新增 `src/ocr.rs`，实现 FFmpeg 抽帧、调用 `nbocr batch -f jsonl` 批量识别、静态水印过滤、按阅读顺序拼行、相邻帧相似度合并与 SRT 生成。
- [1796691477] 更新 `src/media.rs`、`src/config.rs`、`src/main.rs`、`src/telegram.rs`、`src/lib.rs`，实现无有效人声（含纯 BGM/音乐标记）自动切换 OCR 兜底、CLI `--mode auto|audio|ocr`、`result.json` 的 `source_type` 字段及 Telegram 来源提示。
- [1796691477] 更新 `Dockerfile` 集成带 SHA256 校验的 `nbocr` v0.2.3 二进制，更新 `.github/workflows/tests.yml` 增加无声硬字幕视频 OCR 端到端 CI 验证，并补充 `tests/regression.rs`、`README.md` 与 `docs/DESIGN.md`。

## 没做：

- [1796691292] 不改 Cloudflare Worker，也不新增 Telegram 指令，保持现有 webhook 稳定。
- [1796691292] 不在本地执行编译、测试或 Docker 构建，统一交由 GitHub Actions 远端验证。

## 在做：

- [1796691477] 提交改动、推送分支并创建 PR 触发远端 CI 检查。
