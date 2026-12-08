//! Plain-language transcript organizer using Doubao web chat via Chromium CDP.
//!
//! Selectors and stability wait strategy adapted from C0verSnow/LearnWords.

use crate::{
    browser::Browser,
    config::{required, Config},
};
use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

const DOUBAO_URL: &str = "https://www.doubao.com/chat/";
const PROMPT_PREFIX: &str = "请把下面这段短视频";
const MAX_TRANSCRIPT_CHARS: usize = 12_000;
const PAGE_TIMEOUT: Duration = Duration::from_secs(40);
const ANSWER_TIMEOUT: Duration = Duration::from_secs(150);
const STABLE_SECONDS: u64 = 4;

const FIND_INPUT_JS: &str = r#"(() => {
    const selectors = [
        '[data-testid="chat_input_input"] [contenteditable="true"]',
        '[data-testid="chat_input_input"][contenteditable="true"]',
        'textarea[data-testid="chat_input_input"]:not([readonly])',
        '[data-testid="chat_input_input"] textarea:not([readonly])',
        '[data-testid="chat_input"] textarea:not([readonly])',
        '[data-guidance-input-boundary] [role="textbox"][contenteditable="true"]',
        '.tiptap.ProseMirror[contenteditable="true"]',
        'textarea[placeholder*="发消息"]:not([readonly])',
        'textarea[placeholder*="Message"]:not([readonly])'
    ];
    for (const sel of selectors) {
        for (const el of document.querySelectorAll(sel)) {
            const rect = el.getBoundingClientRect();
            if (rect.width > 10 && rect.height > 10) return el;
        }
    }
    return null;
})()"#;

pub fn build_plain_language_prompt(title: &str, source_type: &str, transcript: &str) -> String {
    let trimmed: String = transcript
        .trim()
        .chars()
        .take(MAX_TRANSCRIPT_CHARS)
        .collect();
    let origin = if source_type == "ocr" {
        "画面字幕 OCR 识别"
    } else {
        "语音识别"
    };
    format!(
        "{PROMPT_PREFIX}{origin}文字稿整理成「大白话精华版」。\n\
        视频标题：{title}\n\
        要求：\n\
        1. 去掉重复的画面标题、导航栏、水印、错乱碎片，以及点赞收藏评论区等结尾口水话。\n\
        2. 修正明显的语音同音字或 OCR 错别字（例如“崩溃闽值”改“崩溃阈值”、“情络”改“情绪”），不要编造原视频没讲过的内容。\n\
        3. 用通俗直白的大白话重新讲清楚：先用 2~3 句话说清核心结论，再按逻辑分点整理关键观点和具体做法，短句为主，手机上读起来轻松顺畅。\n\
        4. 直接输出整理后的正文，不要寒暄，不要解释修改过程，不要使用 Markdown 表格。\n\n\
        原始文字稿：\n{trimmed}"
    )
}

pub fn polish_result_dir(config: &Config) -> Result<()> {
    let result_dir = PathBuf::from(required("VIDEO_RESULT_DIR")?);
    let profile_dir = PathBuf::from(required("DOUBAO_PROFILE_DIR")?);
    let transcript_path = result_dir.join("transcript.txt");
    let result_path = result_dir.join("result.json");
    if !transcript_path.is_file() || !result_path.is_file() {
        eprintln!("未找到文字稿产物，跳过豆包整理");
        return Ok(());
    }
    let transcript = fs::read_to_string(&transcript_path).context("读取 transcript.txt 失败")?;
    if transcript.trim().is_empty() {
        eprintln!("文字稿为空，跳过豆包整理");
        return Ok(());
    }
    let meta: Value =
        serde_json::from_str(&fs::read_to_string(&result_path)?).unwrap_or_else(|_| json!({}));
    let title = meta["title"].as_str().unwrap_or("抖音视频");
    let source_type = meta["source_type"].as_str().unwrap_or("audio");
    let prompt = build_plain_language_prompt(title, source_type, &transcript);

    eprintln!("正在启动豆包网页整理大白话摘要");
    let summary = ask_doubao(config, &profile_dir, &prompt)?;
    fs::write(result_dir.join("summary.md"), format!("{summary}\n"))?;
    eprintln!("豆包大白话整理完成（{} 字）", summary.chars().count());
    Ok(())
}

fn ask_doubao(config: &Config, profile_dir: &Path, prompt: &str) -> Result<String> {
    let mut browser = Browser::open_with_user_data(config, profile_dir, false)?;
    browser.navigate(DOUBAO_URL)?;
    wait_doubao_ready(&mut browser)?;

    let previous_count = read_answers(&mut browser)?.len();
    insert_prompt(&mut browser, prompt)?;
    thread::sleep(Duration::from_millis(600));
    click_send(&mut browser)?;

    let answer = wait_for_answer(&mut browser, previous_count)?;
    let _ = browser.close();
    Ok(answer)
}

fn wait_doubao_ready(browser: &mut Browser) -> Result<()> {
    let deadline = Instant::now() + PAGE_TIMEOUT;
    let check_js = format!(
        "(() => {{\
            const auth = Boolean(document.querySelector('[data-sidebar-footer-account-menu] [data-testid=\"chat_header_avatar_button\"]'));\
            const input = Boolean({FIND_INPUT_JS});\
            return {{ ready: document.readyState === 'complete', auth, input }};\
        }})()"
    );
    let mut saw_input = false;
    while Instant::now() < deadline {
        if let Ok(resp) = eval_value(browser, &check_js) {
            let auth = resp["auth"].as_bool().unwrap_or(false);
            let input = resp["input"].as_bool().unwrap_or(false);
            if input {
                saw_input = true;
            }
            if auth && input {
                thread::sleep(Duration::from_secs(1));
                eprintln!("豆包页面已就绪，登录态有效");
                return Ok(());
            }
        }
        thread::sleep(Duration::from_secs(1));
    }
    if saw_input {
        bail!("豆包登录态已失效，请刷新 LearnWords 豆包会话后重试");
    }
    bail!("豆包页面加载超时或输入框不可用")
}

fn insert_prompt(browser: &mut Browser, prompt: &str) -> Result<()> {
    let rect_js = format!(
        "(() => {{\
            const el = {FIND_INPUT_JS};\
            if (!el) return null;\
            el.scrollIntoView({{ block: 'center' }});\
            const r = el.getBoundingClientRect();\
            return {{ x: r.left + r.width / 2, y: r.top + r.height / 2, tag: el.tagName }};\
        }})()"
    );
    let rect = eval_value(browser, &rect_js)?;
    let Some(x) = rect["x"].as_f64() else {
        bail!("未找到豆包聊天输入框");
    };
    let y = rect["y"].as_f64().unwrap_or(0.0);
    let tag = rect["tag"].as_str().unwrap_or("UNKNOWN").to_owned();

    cdp_click(browser, x, y)?;
    thread::sleep(Duration::from_millis(200));
    browser
        .cdp
        .call("Input.insertText", json!({ "text": prompt }))?;
    thread::sleep(Duration::from_millis(400));

    let mut len = read_input_len(browser)?;
    if len == 0 {
        let prompt_json = serde_json::to_string(prompt)?;
        let fallback_js = format!(
            "(() => {{\
                const el = {FIND_INPUT_JS};\
                if (!el) return 0;\
                const text = {prompt_json};\
                el.focus();\
                if (el.tagName === 'TEXTAREA') {{\
                    const setter = Object.getOwnPropertyDescriptor(window.HTMLTextAreaElement.prototype, 'value').set;\
                    setter.call(el, text);\
                    el.dispatchEvent(new Event('input', {{ bubbles: true }}));\
                    return el.value.trim().length;\
                }}\
                const dt = new DataTransfer();\
                dt.setData('text/plain', text);\
                el.dispatchEvent(new ClipboardEvent('paste', {{ clipboardData: dt, bubbles: true, cancelable: true }}));\
                return (el.innerText || '').trim().length;\
            }})()"
        );
        len = eval_value(browser, &fallback_js)?.as_u64().unwrap_or(0);
    }
    eprintln!("豆包输入框已填入（tag={tag}, chars={len}）");
    if len == 0 {
        bail!("豆包输入框写入失败");
    }
    Ok(())
}

fn read_input_len(browser: &mut Browser) -> Result<u64> {
    let js = format!(
        "(() => {{\
            const el = {FIND_INPUT_JS};\
            if (!el) return 0;\
            const v = el.tagName === 'TEXTAREA' ? (el.value || '') : (el.innerText || '');\
            return v.trim().length;\
        }})()"
    );
    Ok(eval_value(browser, &js)?.as_u64().unwrap_or(0))
}

fn click_send(browser: &mut Browser) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(10);
    let js = r#"(() => {
        const btn = document.querySelector('[data-testid="chat_input_send_button"]');
        if (!btn) return { state: 'missing' };
        const disabled = btn.disabled || btn.getAttribute('aria-disabled') === 'true';
        if (disabled) return { state: 'disabled' };
        const r = btn.getBoundingClientRect();
        return { state: 'ready', x: r.left + r.width / 2, y: r.top + r.height / 2 };
    })()"#;
    while Instant::now() < deadline {
        if let Ok(val) = eval_value(browser, js) {
            if val["state"].as_str() == Some("ready") {
                let x = val["x"].as_f64().unwrap_or(0.0);
                let y = val["y"].as_f64().unwrap_or(0.0);
                cdp_click(browser, x, y)?;
                eprintln!("豆包已点击发送按钮");
                return Ok(());
            }
        }
        thread::sleep(Duration::from_millis(300));
    }
    browser.cdp.call(
        "Input.dispatchKeyEvent",
        json!({ "type": "keyDown", "key": "Enter", "code": "Enter", "windowsVirtualKeyCode": 13 }),
    )?;
    browser.cdp.call(
        "Input.dispatchKeyEvent",
        json!({ "type": "keyUp", "key": "Enter", "code": "Enter", "windowsVirtualKeyCode": 13 }),
    )?;
    eprintln!("豆包已通过 Enter 发送");
    Ok(())
}

fn cdp_click(browser: &mut Browser, x: f64, y: f64) -> Result<()> {
    browser.cdp.call(
        "Input.dispatchMouseEvent",
        json!({ "type": "mousePressed", "x": x, "y": y, "button": "left", "clickCount": 1 }),
    )?;
    browser.cdp.call(
        "Input.dispatchMouseEvent",
        json!({ "type": "mouseReleased", "x": x, "y": y, "button": "left", "clickCount": 1 }),
    )?;
    Ok(())
}

fn read_answers(browser: &mut Browser) -> Result<Vec<String>> {
    let js = r#"Array.from(document.querySelectorAll('[data-testid="message_text_content"]')).map(el => (el.innerText || '').trim())"#;
    let val = eval_value(browser, js)?;
    let list = val
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_owned))
                .filter(|text| !text.starts_with(PROMPT_PREFIX))
                .collect()
        })
        .unwrap_or_default();
    Ok(list)
}

fn wait_for_answer(browser: &mut Browser, previous_count: usize) -> Result<String> {
    let deadline = Instant::now() + ANSWER_TIMEOUT;
    let status_js = r#"(() => ({
        failed: Boolean(document.querySelector('[data-testid="message_box_failed_icon"]')),
        busy: Boolean(document.querySelector('[data-testid="chat_stop_button"]'))
    }))()"#;
    let mut last_text = String::new();
    let mut stable_since = Instant::now();
    let mut last_count = previous_count;
    let mut last_busy = false;

    while Instant::now() < deadline {
        let status = eval_value(browser, status_js).unwrap_or_else(|_| json!({}));
        if status["failed"].as_bool().unwrap_or(false) {
            bail!("豆包发送失败，请检查网络出口或页面验证");
        }
        last_busy = status["busy"].as_bool().unwrap_or(false);
        let answers = read_answers(browser).unwrap_or_default();
        last_count = answers.len();
        if answers.len() > previous_count {
            let current = answers.last().cloned().unwrap_or_default();
            if current != last_text {
                last_text = current;
                stable_since = Instant::now();
            }
            if !last_text.is_empty()
                && !last_busy
                && stable_since.elapsed() >= Duration::from_secs(STABLE_SECONDS)
            {
                return Ok(last_text);
            }
        }
        thread::sleep(Duration::from_secs(1));
    }
    if !last_text.is_empty() {
        return Ok(last_text);
    }
    eprintln!("豆包等待超时：previous={previous_count}, answers={last_count}, busy={last_busy}");
    bail!("豆包未在时限内返回整理结果")
}

fn eval_value(browser: &mut Browser, expression: &str) -> Result<Value> {
    let resp = browser.cdp.call(
        "Runtime.evaluate",
        json!({ "expression": expression, "returnByValue": true }),
    )?;
    Ok(resp["result"]["value"].clone())
}
