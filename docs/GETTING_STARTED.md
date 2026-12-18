# 开始使用

使用流程、Docker 扫码登录与 CI/Telegram 配置统一见 [README](../README.md)。

先运行 `bash scripts/docker-login.sh`（或 `node scripts/login.mjs`），在 http://127.0.0.1:3000 的容器浏览器内扫码登录抖音并完成可能出现的安全验证；档案经 `age` 加密上传私有 R2 成功后，给机器人发送抖音分享链接。文字识别在 GitHub Actions，结果由 Telegram 发回。登录过期或触发安全验证时重新运行 `bash scripts/docker-login.sh`（可附加 `--verify-url <链接>` 同步复检目标视频页）。
