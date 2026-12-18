use crate::{
    config::{required, Config},
    media,
};
use anyhow::{bail, Context, Result};
use reqwest::blocking::{multipart, Client};
use serde_json::{json, Value};
use std::{fs, path::PathBuf, thread, time::Duration};

const TELEGRAM_ATTEMPTS: usize = 3;
const MAX_ERROR_REASON_CHARS: usize = 1000;
const RESULT_ARTIFACTS: &[&str] = &[
    "transcript.txt",
    "transcript.srt",
    "result.json",
    "error.txt",
];

pub fn transcribe_job(config: &Config) -> Result<()> {
    let input = required("VIDEO_INPUT")?;
    let directory = PathBuf::from(required("VIDEO_RESULT_DIR")?);
    fs::create_dir_all(&directory)?;
    for stale in RESULT_ARTIFACTS {
        let path = directory.join(stale);
        if path.exists() {
            let _ = fs::remove_file(path);
        }
    }
    let mode = match std::env::var("VIDEO_MODE") {
        Ok(value) if !value.trim().is_empty() => media::TranscribeMode::parse(value.trim())?,
        _ => media::TranscribeMode::Auto,
    };
    match media::transcribe(config, &input, false, "zh", mode) {
        Ok(output) => {
            for name in ["transcript.txt", "transcript.srt", "result.json"] {
                fs::copy(output.directory.join(name), directory.join(name))?;
            }
            Ok(())
        }
        Err(error) => {
            fs::write(directory.join("error.txt"), error.to_string())?;
            Err(error)
        }
    }
}

pub fn deliver() -> Result<()> {
    let chat = required("TELEGRAM_CHAT_ID")?.trim().to_owned();
    let allowed = required("TELEGRAM_ALLOWED_USER_IDS")?;
    if !allowed.split(',').any(|id| id.trim() == chat) {
        bail!("这个 Telegram 聊天未获授权");
    }
    let token = required("TELEGRAM_BOT_TOKEN")?;
    let directory = PathBuf::from(required("VIDEO_RESULT_DIR")?);
    let client = Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(120))
        .build()?;
    if !directory.join("result.json").is_file() {
        let raw_reason = fs::read_to_string(directory.join("error.txt"))
            .unwrap_or_else(|_| "CI 在获取文字稿前失败，请查看 GitHub Actions".into());
        let reason: String = raw_reason
            .trim()
            .chars()
            .take(MAX_ERROR_REASON_CHARS)
            .collect();
        message(&client, &token, &chat, &format!("转文字未完成：{reason}"))?;
        eprintln!("没有完成文字稿，已将失败原因通知 Telegram");
        return Ok(());
    }
    for filename in ["transcript.txt", "transcript.srt", "result.json"] {
        send_document(&client, &token, &chat, &directory.join(filename))?;
    }
    let summary = completion_message(&directory.join("result.json"));
    message(&client, &token, &chat, summary)?;
    Ok(())
}

pub fn parse_retry_after(value: &Value) -> Duration {
    let seconds = value["parameters"]["retry_after"]
        .as_u64()
        .map(|s| s.clamp(1, 30))
        .unwrap_or(2);
    Duration::from_secs(seconds)
}

fn send_document(client: &Client, token: &str, chat: &str, path: &std::path::Path) -> Result<()> {
    let mut last_error = None;
    for attempt in 1..=TELEGRAM_ATTEMPTS {
        let form = multipart::Form::new()
            .text("chat_id", chat.to_owned())
            .file("document", path)
            .context("文字稿文件读取失败")?;
        let response = client
            .post(format!("https://api.telegram.org/bot{token}/sendDocument"))
            .multipart(form)
            .send()
            .map_err(|_| anyhow::anyhow!("Telegram 文件发送失败"))
            .and_then(|resp| {
                resp.json::<Value>()
                    .map_err(|_| anyhow::anyhow!("Telegram 文件发送响应异常"))
            });
        let mut backoff = Duration::from_secs(2);
        match response {
            Ok(value) if value["ok"] == true => return Ok(()),
            Ok(value) => {
                let code = value["error_code"].as_i64().unwrap_or(0);
                if code != 429 && code < 500 {
                    bail!("Telegram 拒绝文件发送");
                }
                if code == 429 {
                    backoff = parse_retry_after(&value);
                }
                last_error = Some(anyhow::anyhow!("Telegram 文件发送暂时受限"));
            }
            Err(error) => {
                last_error = Some(error);
            }
        }
        if attempt < TELEGRAM_ATTEMPTS {
            thread::sleep(backoff);
        }
    }
    Err(last_error.unwrap_or_else(|| anyhow::anyhow!("Telegram 文件发送失败")))
}

fn completion_message(result_path: &std::path::Path) -> &'static str {
    let is_ocr = fs::read_to_string(result_path)
        .ok()
        .and_then(|content| serde_json::from_str::<Value>(&content).ok())
        .and_then(|value| value["source_type"].as_str().map(|s| s == "ocr"))
        .unwrap_or(false);
    if is_ocr {
        "未检测到有效人声，已通过画面字幕识别完成，TXT、SRT 和时间戳 JSON 已发送。"
    } else {
        "转文字完成，TXT、SRT 和时间戳 JSON 已发送。"
    }
}

pub fn message(client: &Client, token: &str, chat: &str, text: &str) -> Result<()> {
    let mut last_error = None;
    for attempt in 1..=TELEGRAM_ATTEMPTS {
        let response = client
            .post(format!("https://api.telegram.org/bot{token}/sendMessage"))
            .json(&json!({"chat_id":chat,"text":text}))
            .send()
            .map_err(|_| anyhow::anyhow!("Telegram 消息发送失败"))
            .and_then(|resp| {
                resp.json::<Value>()
                    .map_err(|_| anyhow::anyhow!("Telegram 消息响应异常"))
            });
        let mut backoff = Duration::from_secs(2);
        match response {
            Ok(value) if value["ok"] == true => return Ok(()),
            Ok(value) => {
                let code = value["error_code"].as_i64().unwrap_or(0);
                if code != 429 && code < 500 {
                    bail!("Telegram 拒绝发送消息，请先向机器人发送 /start");
                }
                if code == 429 {
                    backoff = parse_retry_after(&value);
                }
                last_error = Some(anyhow::anyhow!("Telegram 消息发送暂时受限"));
            }
            Err(error) => {
                last_error = Some(error);
            }
        }
        if attempt < TELEGRAM_ATTEMPTS {
            thread::sleep(backoff);
        }
    }
    Err(last_error.unwrap_or_else(|| anyhow::anyhow!("Telegram 消息发送失败")))
}
