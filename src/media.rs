use crate::{
    browser::{AuthState, Browser},
    config::{private_dir, Config},
    profile::Store,
    run,
};
use anyhow::{bail, Context, Result};
use base64::Engine;
use regex::Regex;
use reqwest::blocking::Client;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File},
    io::{self, Read},
    net::{IpAddr, Ipv4Addr},
    path::{Path, PathBuf},
    process::Command,
    thread,
    time::{Duration, Instant},
};
use url::Url;
use uuid::Uuid;

fn default_source_type() -> String {
    "audio".into()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TranscribeMode {
    Auto,
    Audio,
    Ocr,
}

impl TranscribeMode {
    pub fn parse(value: &str) -> Result<Self> {
        match value {
            "auto" => Ok(Self::Auto),
            "audio" => Ok(Self::Audio),
            "ocr" => Ok(Self::Ocr),
            _ => bail!("不支持的识别模式（可选：auto、audio、ocr）"),
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Segment {
    pub start: f64,
    pub end: f64,
    pub text: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Transcript {
    pub source: String,
    pub title: String,
    pub text: String,
    pub language: String,
    #[serde(default = "default_source_type")]
    pub source_type: String,
    pub segments: Vec<Segment>,
}

pub struct Output {
    pub directory: PathBuf,
    pub transcript: Transcript,
}

pub fn transcribe(
    config: &Config,
    input: &str,
    local: bool,
    language: &str,
    mode: TranscribeMode,
) -> Result<Output> {
    if !matches!(language, "auto" | "zh" | "en" | "ja" | "ko") {
        bail!("不支持的转录语言");
    }
    if mode != TranscribeMode::Ocr && !config.model.is_file() {
        bail!("找不到 Whisper 模型，请先设置 WHISPER_MODEL 或下载模型");
    }
    let source = if local {
        fs::canonicalize(input)
            .context("本地音视频文件不存在")?
            .to_string_lossy()
            .into_owned()
    } else {
        extract_url(input)?
    };
    let directory = config.data.join("jobs").join(Uuid::new_v4().to_string());
    private_dir(&directory)?;
    let (media, title) = if local {
        (PathBuf::from(&source), "本地音视频".into())
    } else {
        crate::network::check()?;
        if !config.profile().exists() {
            Store::load()?.restore(config)?;
        }
        eprintln!("检查抖音登录并获取视频");
        download(config, &source, &directory)?
    };
    let audio = directory.join("audio.wav");
    let transcript = match mode {
        TranscribeMode::Ocr => {
            crate::ocr::extract_subtitles(config, &media, &directory, &source, &title, language)?
        }
        TranscribeMode::Audio => transcribe_audio(
            config, &media, &audio, &directory, &source, &title, language,
        )?,
        TranscribeMode::Auto => {
            match transcribe_audio(
                config, &media, &audio, &directory, &source, &title, language,
            ) {
                Ok(transcript) => transcript,
                Err(audio_err) => {
                    eprintln!("未检测到有效人声（{audio_err}），切换为画面字幕 OCR 识别");
                    crate::ocr::extract_subtitles(
                        config, &media, &directory, &source, &title, language,
                    )
                    .map_err(|ocr_err| {
                        anyhow::anyhow!("未识别到有效人声，且画面字幕识别未成功：{ocr_err}")
                    })?
                }
            }
        }
    };
    fs::write(
        directory.join("result.json"),
        serde_json::to_vec_pretty(&transcript)?,
    )?;
    // Media are only intermediate inputs; the original local file is never removed.
    if audio.exists() {
        fs::remove_file(audio)?;
    }
    let downloaded = directory.join("source.mp4");
    if downloaded.exists() {
        fs::remove_file(downloaded)?;
    }
    Ok(Output {
        directory,
        transcript,
    })
}

fn transcribe_audio(
    config: &Config,
    media: &Path,
    audio: &Path,
    directory: &Path,
    source: &str,
    title: &str,
    language: &str,
) -> Result<Transcript> {
    eprintln!("提取音轨");
    run(
        Command::new("ffmpeg")
            .args(["-nostdin", "-v", "error", "-y", "-i"])
            .arg(media)
            .args(["-vn", "-ar", "16000", "-ac", "1", "-c:a", "pcm_s16le"])
            .arg(audio),
        "提取音轨",
    )?;
    if is_silent_pcm_wav(audio)? {
        bail!("音频轨为静音，未检测到有效人声");
    }
    eprintln!("正在转文字");
    let prefix = directory.join("transcript");
    run(
        Command::new(&config.whisper)
            .arg("-m")
            .arg(&config.model)
            .arg("-f")
            .arg(audio)
            .args(["-l", language, "-oj", "-osrt", "-otxt", "-of"])
            .arg(&prefix),
        "Whisper 语音识别",
    )?;
    let value: Value = serde_json::from_reader(File::open(directory.join("transcript.json"))?)?;
    parse_whisper(&value, source, title)
}

pub fn extract_url(text: &str) -> Result<String> {
    let regex = Regex::new(
        r#"(?i)(?:https?://)?(?:(?:www\.|v\.)?douyin\.com|(?:www\.)?iesdouyin\.com)/[^\s<>\"“”\u{4e00}-\u{9fff}]+"#,
    )?;
    let matched = regex
        .find(text)
        .context("请发送抖音视频分享链接")?
        .as_str()
        .trim_end_matches(['。', '，', '！', '？', '；', '）', ')', '】', ']', '》']);
    let value = if matched.to_ascii_lowercase().starts_with("http") {
        matched.to_owned()
    } else {
        format!("https://{matched}")
    };
    let mut parsed = Url::parse(&value)?;
    if !matches!(parsed.scheme(), "http" | "https")
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.port().is_some()
        || !matches!(
            parsed.host_str(),
            Some(
                "douyin.com"
                    | "www.douyin.com"
                    | "v.douyin.com"
                    | "iesdouyin.com"
                    | "www.iesdouyin.com"
            )
        )
    {
        bail!("请输入正常的抖音分享链接");
    }
    // A URL embedded in another host must not become a different accepted destination.
    let start = regex.find(text).unwrap().start();
    if start > 0
        && text[..start]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '/' | '@' | '-' | '_'))
    {
        bail!("请发送独立的抖音分享链接");
    }
    parsed.set_fragment(None);
    Ok(parsed.to_string())
}

const TARGET_PAGE_ATTEMPTS: usize = 3;
const TARGET_PAGE_WAIT: Duration = Duration::from_secs(60);
const EMBEDDED_PROBE_INTERVAL: Duration = Duration::from_secs(10);

#[derive(Debug, PartialEq)]
pub enum AwemeDetailOutcome {
    Video(Value),
    Filtered(String),
    RiskControl(String),
    ReadError(String),
}

#[derive(Debug, PartialEq, Eq)]
pub struct PageDiagnostics {
    pub safe_url: String,
    pub ready_state: String,
    pub title: String,
    pub captcha: bool,
    pub canonical_url: Option<String>,
}

enum TargetFetchOutcome {
    Found(Vec<String>, String),
    Terminal(anyhow::Error),
    Retry { next_url: Option<String> },
}

pub fn verify_login(browser: &mut Browser) -> Result<()> {
    eprintln!("正在打开抖音首页验证登录");
    browser
        .navigate("https://www.douyin.com/")
        .context("打开抖音首页失败")?;
    for _ in 0..10 {
        thread::sleep(Duration::from_secs(2));
        match browser.login_state() {
            Ok(AuthState::Valid) => {
                // Unload homepage feed so autoplay traffic stops competing for exit-node bandwidth.
                browser.stop_loading();
                let _ = browser.navigate("about:blank");
                return Ok(());
            }
            Ok(AuthState::Expired | AuthState::Unknown) => {}
            Err(error) if error.to_string().contains("浏览器连接已中断") => {
                return Err(error)
            }
            Err(_) => {}
        }
    }
    bail!("抖音登录已过期或无法确认，请重新运行 Docker login；旧 R2 备份保留")
}

fn download(config: &Config, source: &str, directory: &Path) -> Result<(PathBuf, String)> {
    let mut browser = Browser::open(config, false)?;
    verify_login(&mut browser)?;
    browser.cdp.call(
        "Network.enable",
        json!({"maxTotalBufferSize": 50_000_000, "maxResourceBufferSize": 20_000_000}),
    )?;
    eprintln!("抖音登录有效，正在打开目标视频页面");
    let (urls, title) = fetch_video_candidates(&mut browser, source)?;
    let _ = browser.close();
    drop(browser);
    let path = directory.join("source.mp4");
    eprintln!("已获取视频地址，正在下载视频");
    download_video_file(&urls, &path)?;
    Ok((path, title))
}

fn fetch_video_candidates(browser: &mut Browser, source: &str) -> Result<(Vec<String>, String)> {
    let mut target = source.to_owned();
    for attempt in 1..=TARGET_PAGE_ATTEMPTS {
        browser.cdp.clear_events();
        browser.navigate(&target).context("打开目标视频页面失败")?;
        match wait_for_video_candidates(browser)? {
            TargetFetchOutcome::Found(urls, title) => return Ok((urls, title)),
            TargetFetchOutcome::Terminal(error) => return Err(error),
            TargetFetchOutcome::Retry { next_url } => {
                if attempt < TARGET_PAGE_ATTEMPTS {
                    eprintln!(
                        "未捕获到视频信息，准备重试打开目标页面（第 {attempt}/{TARGET_PAGE_ATTEMPTS} 次）"
                    );
                    browser.stop_loading();
                    let _ = browser.navigate("about:blank");
                    if let Some(resolved) = next_url {
                        target = resolved;
                    }
                    thread::sleep(Duration::from_secs(3));
                }
            }
        }
    }
    bail!("抖音未返回可读取的视频信息，请确认视频可播放，或重新登录完成验证码")
}

fn wait_for_video_candidates(browser: &mut Browser) -> Result<TargetFetchOutcome> {
    let deadline = Instant::now() + TARGET_PAGE_WAIT;
    let mut last_probe = Instant::now();
    let mut requests: HashMap<String, i64> = HashMap::new();
    let mut detail_seen = 0usize;
    let mut detail_failed = 0usize;
    let mut detail_risk = false;
    let mut filter_reason: Option<String> = None;

    while Instant::now() < deadline {
        if let Some(event) = browser.cdp.event()? {
            let params = &event["params"];
            if event["method"] == "Network.responseReceived"
                && params["response"]["url"]
                    .as_str()
                    .is_some_and(is_aweme_detail_url)
            {
                if let Some(id) = params["requestId"].as_str() {
                    let status = params["response"]["status"].as_i64().unwrap_or(0);
                    requests.insert(id.to_owned(), status);
                    detail_seen += 1;
                }
            }
            if event["method"] == "Network.loadingFailed" {
                if let Some(id) = params["requestId"].as_str() {
                    if requests.remove(id).is_some() {
                        detail_failed += 1;
                        let reason = params["errorText"].as_str().unwrap_or("unknown");
                        eprintln!("aweme/detail 请求失败：{reason}");
                    }
                }
            }
            if event["method"] == "Network.loadingFinished" {
                if let Some(id) = params["requestId"].as_str() {
                    if let Some(status) = requests.remove(id) {
                        match read_aweme_detail(&mut browser.cdp, id, status) {
                            AwemeDetailOutcome::Video(detail) => {
                                return match select_video_candidates(&detail) {
                                    Ok((urls, title)) => Ok(TargetFetchOutcome::Found(urls, title)),
                                    Err(error) => Ok(TargetFetchOutcome::Terminal(error)),
                                };
                            }
                            AwemeDetailOutcome::Filtered(reason) => {
                                eprintln!("抖音返回视频受限（filter_reason={reason}）");
                                filter_reason = Some(reason);
                                break;
                            }
                            AwemeDetailOutcome::RiskControl(note) => {
                                detail_risk = true;
                                eprintln!("aweme/detail 疑似受风控或拒绝（{note}）");
                            }
                            AwemeDetailOutcome::ReadError(note) => {
                                detail_failed += 1;
                                eprintln!("aweme/detail 响应读取失败（{note}）");
                                if let Some((urls, title)) = extract_embedded_video(browser)? {
                                    return Ok(TargetFetchOutcome::Found(urls, title));
                                }
                            }
                        }
                    }
                }
            }
        }
        if last_probe.elapsed() >= EMBEDDED_PROBE_INTERVAL {
            last_probe = Instant::now();
            if let Some((urls, title)) = extract_embedded_video(browser)? {
                return Ok(TargetFetchOutcome::Found(urls, title));
            }
            let diag = inspect_page_state(browser);
            if diag.captcha {
                log_page_diagnostics(&diag, detail_seen, detail_failed, detail_risk);
                return Ok(TargetFetchOutcome::Terminal(anyhow::anyhow!(
                    "检测到抖音安全验证页面，请重新运行 Docker login 完成验证"
                )));
            }
        }
    }

    if let Some((urls, title)) = extract_embedded_video(browser)? {
        return Ok(TargetFetchOutcome::Found(urls, title));
    }
    if let Some((urls, title)) = extract_dom_video(browser)? {
        eprintln!("已从页面视频元素兜底获取地址");
        return Ok(TargetFetchOutcome::Found(urls, title));
    }
    if let Some(reason) = filter_reason {
        return Ok(TargetFetchOutcome::Terminal(anyhow::anyhow!(
            describe_filter_reason(&reason)
        )));
    }
    let diag = inspect_page_state(browser);
    log_page_diagnostics(&diag, detail_seen, detail_failed, detail_risk);
    if diag.captcha {
        return Ok(TargetFetchOutcome::Terminal(anyhow::anyhow!(
            "检测到抖音安全验证页面，请重新运行 Docker login 完成验证"
        )));
    }
    Ok(TargetFetchOutcome::Retry {
        next_url: diag.canonical_url,
    })
}

pub fn is_aweme_detail_url(url: &str) -> bool {
    ["/aweme/v1/web/aweme/detail", "/aweme/v2/web/aweme/detail"]
        .iter()
        .any(|needle| {
            url.find(needle).is_some_and(|idx| {
                matches!(
                    url.as_bytes().get(idx + needle.len()),
                    None | Some(b'/') | Some(b'?')
                )
            })
        })
}

fn read_aweme_detail(
    cdp: &mut crate::browser::Cdp,
    request_id: &str,
    status: i64,
) -> AwemeDetailOutcome {
    let response = match cdp.call("Network.getResponseBody", json!({"requestId": request_id})) {
        Ok(value) => value,
        Err(error) => return AwemeDetailOutcome::ReadError(error.to_string()),
    };
    let Some(body) = response["body"].as_str() else {
        return AwemeDetailOutcome::ReadError(format!("HTTP {status}，缺少响应体字段"));
    };
    let data = if response["base64Encoded"] == true {
        match base64::engine::general_purpose::STANDARD.decode(body) {
            Ok(bytes) => bytes,
            Err(_) => {
                return AwemeDetailOutcome::ReadError(format!("HTTP {status}，Base64 解码失败"));
            }
        }
    } else {
        body.as_bytes().to_vec()
    };
    parse_aweme_detail_response(status, &data)
}

// Distinguish platform filter_detail (deleted/private/story items) from risk control or
// transient failures, following Evil0ctal/Douyin_TikTok_Download_API and jiji262/douyin-downloader.
pub fn parse_aweme_detail_response(status: i64, body: &[u8]) -> AwemeDetailOutcome {
    if matches!(status, 403 | 429) {
        return AwemeDetailOutcome::RiskControl(format!("HTTP {status}"));
    }
    if body.is_empty() {
        return AwemeDetailOutcome::RiskControl(format!("HTTP {status}，空响应体"));
    }
    let payload: Value = match serde_json::from_slice(body) {
        Ok(value) => value,
        Err(_) => {
            let preview_len = body.len().min(4096);
            let preview = String::from_utf8_lossy(&body[..preview_len]);
            if has_verify_marker(&preview) {
                return AwemeDetailOutcome::RiskControl(format!("HTTP {status}，返回验证页内容"));
            }
            return AwemeDetailOutcome::ReadError(format!("HTTP {status}，非 JSON 响应"));
        }
    };
    if payload["status_code"] == 0 && payload["aweme_detail"].is_object() {
        return AwemeDetailOutcome::Video(payload["aweme_detail"].clone());
    }
    if let Some(reason) = payload["filter_detail"]["filter_reason"]
        .as_str()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        return AwemeDetailOutcome::Filtered(reason.to_owned());
    }
    if let Some(code) = payload["status_code"].as_i64() {
        if code != 0 {
            return AwemeDetailOutcome::RiskControl(format!("HTTP {status}，status_code={code}"));
        }
        return AwemeDetailOutcome::RiskControl(format!(
            "HTTP {status}，status_code=0 且缺少 aweme_detail"
        ));
    }
    AwemeDetailOutcome::ReadError(format!("HTTP {status}，缺少 status_code"))
}

fn describe_filter_reason(reason: &str) -> String {
    match reason {
        "core_dep" | "status_delete" | "delete" => {
            format!("抖音提示视频不存在或已删除（{reason}）")
        }
        "status_self_see" | "self_see" | "private" => {
            format!("抖音提示视频仅作者可见，无法读取（{reason}）")
        }
        "story_25_filter" => format!("抖音网页端限制读取此类日常作品（{reason}）"),
        _ => format!("抖音限制返回该视频信息（{reason}），请确认视频可公开播放"),
    }
}

fn extract_embedded_video(browser: &mut Browser) -> Result<Option<(Vec<String>, String)>> {
    let expression = r#"(()=>{
        const sources = [];
        if (window._ROUTER_DATA) sources.push(window._ROUTER_DATA);
        const render = document.getElementById('RENDER_DATA');
        if (render && render.textContent) {
            try { sources.push(JSON.parse(decodeURIComponent(render.textContent.trim()))); } catch (e) {}
        }
        return sources;
    })()"#;
    let evaluated = match browser.cdp.call(
        "Runtime.evaluate",
        json!({"expression": expression, "returnByValue": true}),
    ) {
        Ok(value) => value,
        Err(error) if error.to_string().contains("浏览器连接已中断") => return Err(error),
        Err(_) => return Ok(None),
    };
    let Some(detail) = find_video(&evaluated["result"]["value"]) else {
        return Ok(None);
    };
    Ok(select_video_candidates(&detail).ok())
}

fn extract_dom_video(browser: &mut Browser) -> Result<Option<(Vec<String>, String)>> {
    let expression = r#"(()=>{
        const path = location.pathname || '/';
        if (path === '/' || path === '/discover' || path === '/jingxuan') return null;
        const urls = [];
        for (const v of document.querySelectorAll('video')) {
            if (v.currentSrc) urls.push(v.currentSrc);
            if (v.src) urls.push(v.src);
            for (const s of v.querySelectorAll('source')) {
                if (s.src) urls.push(s.src);
            }
        }
        return { title: document.title || '', urls };
    })()"#;
    let evaluated = match browser.cdp.call(
        "Runtime.evaluate",
        json!({"expression": expression, "returnByValue": true}),
    ) {
        Ok(value) => value,
        Err(error) if error.to_string().contains("浏览器连接已中断") => return Err(error),
        Err(_) => return Ok(None),
    };
    Ok(parse_dom_video_result(&evaluated["result"]["value"]))
}

pub fn parse_dom_video_result(value: &Value) -> Option<(Vec<String>, String)> {
    let mut urls = Vec::new();
    let mut seen = HashSet::new();
    for item in value["urls"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        push_valid_url(item, &mut urls, &mut seen);
    }
    if urls.is_empty() {
        return None;
    }
    let raw_title = value["title"].as_str().unwrap_or("").trim();
    let cleaned = raw_title.strip_suffix("- 抖音").unwrap_or(raw_title).trim();
    let title = if cleaned.is_empty() {
        "抖音视频".to_owned()
    } else {
        cleaned.to_owned()
    };
    Some((urls, title))
}

fn inspect_page_state(browser: &mut Browser) -> PageDiagnostics {
    let expression = r#"(()=>{
        const text = (document.body && document.body.innerText ? document.body.innerText.slice(0, 2000) : '');
        const hasCaptchaDom = Boolean(
            document.querySelector('#captcha_container, .captcha_verify_container, iframe[src*="verify"], iframe[src*="captcha"]')
        );
        return {
            origin: location.origin || '',
            pathname: location.pathname || '',
            readyState: document.readyState || '',
            title: (document.title || '').slice(0, 80),
            snippet: text,
            hasCaptchaDom
        };
    })()"#;
    match browser.cdp.call(
        "Runtime.evaluate",
        json!({"expression": expression, "returnByValue": true}),
    ) {
        Ok(value) => parse_page_diagnostics(&value["result"]["value"]),
        Err(_) => PageDiagnostics {
            safe_url: "unknown".into(),
            ready_state: "unknown".into(),
            title: String::new(),
            captcha: false,
            canonical_url: None,
        },
    }
}

pub fn parse_page_diagnostics(value: &Value) -> PageDiagnostics {
    let origin = value["origin"].as_str().unwrap_or("").trim();
    let pathname = value["pathname"].as_str().unwrap_or("").trim();
    let safe_url = if origin.is_empty() && pathname.is_empty() {
        "unknown".into()
    } else {
        format!("{origin}{pathname}")
    };
    let ready_state = value["readyState"]
        .as_str()
        .filter(|state| !state.is_empty())
        .unwrap_or("unknown")
        .to_owned();
    let title = value["title"]
        .as_str()
        .unwrap_or("")
        .replace(['\r', '\n'], " ")
        .trim()
        .to_owned();
    let snippet = value["snippet"].as_str().unwrap_or("");
    let captcha = value["hasCaptchaDom"] == true
        || has_verify_marker(&safe_url)
        || has_verify_marker(&title)
        || title.contains("验证码")
        || has_verify_marker(snippet);
    let canonical_url = canonical_retry_url(origin, pathname);
    PageDiagnostics {
        safe_url,
        ready_state,
        title,
        captcha,
        canonical_url,
    }
}

fn log_page_diagnostics(
    diag: &PageDiagnostics,
    detail_seen: usize,
    detail_failed: usize,
    detail_risk: bool,
) {
    eprintln!(
        "目标页面诊断：url={} readyState={} detail_seen={} detail_failed={} detail_risk={} captcha={}",
        diag.safe_url, diag.ready_state, detail_seen, detail_failed, detail_risk, diag.captcha
    );
}

fn canonical_retry_url(origin: &str, pathname: &str) -> Option<String> {
    let normalized = pathname.trim_end_matches('/');
    let rest = normalized
        .strip_prefix("/video/")
        .or_else(|| normalized.strip_prefix("/note/"))?;
    if rest.is_empty() || !rest.chars().all(|ch| ch.is_ascii_digit()) {
        return None;
    }
    extract_url(&format!("{origin}{normalized}")).ok()
}

fn has_verify_marker(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    [
        "verify_center",
        "verify_page",
        "verifycenter",
        "slide_verify",
        "captcha",
        "安全验证",
        "滑块验证",
        "请完成验证",
        "请完成下列验证",
        "拖动滑块",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
}

fn download_video_file(urls: &[String], path: &Path) -> Result<()> {
    let maximum: u64 = std::env::var("VIDEO_MAX_DOWNLOAD_MB")
        .unwrap_or_else(|_| "2048".into())
        .parse::<u64>()?
        .checked_mul(1048576)
        .context("下载大小设置过大")?;
    let client = Client::builder()
        .local_address(IpAddr::V4(Ipv4Addr::UNSPECIFIED))
        .connect_timeout(Duration::from_secs(30))
        .timeout(Duration::from_secs(300))
        .build()?;
    let mut last_error = None;
    for round in 0..2 {
        for url in urls {
            if path.exists() {
                let _ = fs::remove_file(path);
            }
            let response = client
                .get(url)
                .header("Referer", "https://www.douyin.com/")
                .header("User-Agent", "Mozilla/5.0")
                .send()
                .and_then(|resp| resp.error_for_status());
            let mut response = match response {
                Ok(resp) => resp,
                Err(error) => {
                    last_error = Some(anyhow::Error::new(error).context("抖音视频下载失败"));
                    continue;
                }
            };
            if response.content_length().is_some_and(|size| size > maximum) {
                bail!("视频超过下载大小上限");
            }
            let mut file = File::create(path)?;
            match io::copy(&mut response.by_ref().take(maximum + 1), &mut file) {
                Ok(copied) if copied > maximum => {
                    let _ = fs::remove_file(path);
                    bail!("视频超过下载大小上限");
                }
                Ok(_) => return Ok(()),
                Err(error) => {
                    let _ = fs::remove_file(path);
                    last_error = Some(anyhow::Error::new(error).context("抖音视频下载中断"));
                }
            }
        }
        if round == 0 {
            thread::sleep(Duration::from_secs(2));
        }
    }
    Err(last_error.unwrap_or_else(|| anyhow::anyhow!("抖音视频下载失败")))
}

pub fn find_video(value: &Value) -> Option<Value> {
    if value
        .get("video")
        .is_some_and(|video| video.get("play_addr").is_some() || video.get("playAddr").is_some())
        && select_video_candidates(value).is_ok()
    {
        return Some(value.clone());
    }
    match value {
        Value::Object(items) => items.values().find_map(find_video),
        Value::Array(items) => items.iter().find_map(find_video),
        _ => None,
    }
}

fn push_valid_url(value: &str, urls: &mut Vec<String>, seen: &mut HashSet<String>) {
    let valid = Url::parse(value)
        .ok()
        .is_some_and(|url| matches!(url.scheme(), "http" | "https") && url.host_str().is_some());
    if valid && seen.insert(value.to_owned()) {
        urls.push(value.to_owned());
    }
}

fn collect_play_addr_urls(node: &Value, urls: &mut Vec<String>, seen: &mut HashSet<String>) {
    if let Some(items) = node.as_array() {
        for item in items {
            if let Some(src) = item.as_str().or_else(|| item["src"].as_str()) {
                push_valid_url(src, urls, seen);
            }
        }
        return;
    }
    for key in ["url_list", "urlList"] {
        for value in node[key]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            push_valid_url(value, urls, seen);
        }
    }
}

pub fn select_video_candidates(detail: &Value) -> Result<(Vec<String>, String)> {
    let video = &detail["video"];
    let mut progressive: Vec<_> = video["bit_rate"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|item| item["format"] == "mp4")
        .collect();
    progressive.sort_by_key(|item| item["bit_rate"].as_u64().unwrap_or(0));
    let mut urls = Vec::new();
    let mut seen = HashSet::new();
    if let Some(item) = progressive.first() {
        collect_play_addr_urls(&item["play_addr"], &mut urls, &mut seen);
    }
    collect_play_addr_urls(&video["play_addr"], &mut urls, &mut seen);

    let mut camel_rates: Vec<_> = video["bitRateList"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|item| {
            item["format"]
                .as_str()
                .is_none_or(|format| format != "dash")
        })
        .collect();
    camel_rates.sort_by_key(|item| item["bitRate"].as_u64().unwrap_or(0));
    if let Some(item) = camel_rates.first() {
        collect_play_addr_urls(&item["playAddr"], &mut urls, &mut seen);
    }
    collect_play_addr_urls(&video["playAddr"], &mut urls, &mut seen);

    if urls.is_empty() {
        bail!("视频没有可下载的音视频地址");
    }
    let title = detail["desc"]
        .as_str()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or("抖音视频")
        .to_owned();
    Ok((urls, title))
}

pub fn select_video(detail: &Value) -> Result<(String, String)> {
    let (mut urls, title) = select_video_candidates(detail)?;
    Ok((urls.remove(0), title))
}

#[derive(Deserialize)]
struct WhisperOutput {
    transcription: Vec<WhisperSegment>,
    result: WhisperLanguage,
}
#[derive(Deserialize)]
struct WhisperSegment {
    offsets: Offsets,
    text: String,
}
#[derive(Deserialize)]
struct Offsets {
    from: u64,
    to: u64,
}
#[derive(Deserialize)]
struct WhisperLanguage {
    language: String,
}

pub fn parse_whisper(value: &Value, source: &str, title: &str) -> Result<Transcript> {
    let raw: WhisperOutput =
        serde_json::from_value(value.clone()).context("Whisper 输出格式不兼容")?;
    let segments: Vec<_> = raw
        .transcription
        .into_iter()
        .map(|part| Segment {
            start: part.offsets.from as f64 / 1000.0,
            end: part.offsets.to as f64 / 1000.0,
            text: part.text.trim().to_owned(),
        })
        .filter(|segment| !is_non_speech_text(&segment.text))
        .collect();
    if segments.is_empty() {
        bail!("没有识别到语音，请确认视频包含可听清的人声");
    }
    let text = segments
        .iter()
        .map(|part| part.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    Ok(Transcript {
        source: source.into(),
        title: title.into(),
        text,
        language: raw.result.language,
        source_type: "audio".into(),
        segments,
    })
}

pub fn is_non_speech_text(text: &str) -> bool {
    let mut cleaned = String::with_capacity(text.len());
    let mut bracket_end: Option<char> = None;
    for ch in text.chars() {
        if let Some(close) = bracket_end {
            if ch == close {
                bracket_end = None;
            }
            continue;
        }
        match ch {
            '[' => bracket_end = Some(']'),
            '(' => bracket_end = Some(')'),
            '（' => bracket_end = Some('）'),
            '【' => bracket_end = Some('】'),
            '<' => bracket_end = Some('>'),
            '♪' | '♫' | '🎵' | '🎶' => {}
            _ => cleaned.push(ch),
        }
    }
    !cleaned.chars().any(char::is_alphanumeric)
}

const SILENT_PCM_PEAK: u16 = 128;

// Detect silent 16-bit PCM WAV tracks before Whisper so whisper.cpp cannot
// hallucinate spoken text on completely muted videos.
pub fn is_silent_pcm_wav(path: &Path) -> Result<bool> {
    let mut reader = io::BufReader::new(File::open(path)?);
    let mut riff = [0u8; 12];
    if reader.read_exact(&mut riff).is_err() {
        return Ok(false);
    }
    if &riff[0..4] != b"RIFF" || &riff[8..12] != b"WAVE" {
        return Ok(false);
    }
    let mut header = [0u8; 8];
    loop {
        if reader.read_exact(&mut header).is_err() {
            return Ok(true);
        }
        let size = u32::from_le_bytes([header[4], header[5], header[6], header[7]]) as u64;
        if &header[0..4] == b"data" {
            let mut remaining = size / 2;
            let mut sample_bytes = [0u8; 2];
            while remaining > 0 {
                if reader.read_exact(&mut sample_bytes).is_err() {
                    break;
                }
                if i16::from_le_bytes(sample_bytes).unsigned_abs() >= SILENT_PCM_PEAK {
                    return Ok(false);
                }
                remaining -= 1;
            }
            return Ok(true);
        }
        let skip = size + (size & 1);
        io::copy(&mut reader.by_ref().take(skip), &mut io::sink())?;
    }
}
