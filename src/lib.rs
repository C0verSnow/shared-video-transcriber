pub mod browser;
pub mod config;
pub mod media;
pub mod network;
pub mod ocr;
pub mod portal;
pub mod profile;

pub mod telegram;

use anyhow::{bail, Context, Result};
use std::process::{Command, Stdio};

pub fn run(command: &mut Command, stage: &str) -> Result<()> {
    let output = command
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .with_context(|| format!("无法启动 {stage}，请检查依赖是否安装"))?;
    if !output.status.success() {
        let start = output.stderr.len().saturating_sub(1024);
        let tail: String = String::from_utf8_lossy(&output.stderr[start..])
            .lines()
            .rev()
            .take(4)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect::<Vec<_>>()
            .join(" | ");
        if !tail.is_empty() {
            eprintln!("{stage} stderr 尾行：{tail}");
        }
        bail!(
            "{stage}失败（退出码 {:?}），请检查网络、登录状态和配置",
            output.status.code()
        );
    }
    Ok(())
}
