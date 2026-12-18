use crate::{
    browser::{AuthState, Browser},
    config::{private_dir, Config},
    profile::Store,
    run,
};
use anyhow::{bail, Context, Result};
use base64::Engine;
use regex::Regex;
use reqwest::{blocking::Client, redirect};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File},
    io::{self, Read},
    net::{IpAddr, Ipv4Addr},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};
use url::Url;
use uuid::Uuid;

const DEFAULT_DESKTOP_UA: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/156.0.0.0 Safari/537.36";
const MOBILE_SHARE_UA: &str = "Mozilla/5.0 (iPhone; CPU iPhone OS 17_6 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.6 Mobile/15E148 Safari/604.1";

const TARGET_PAGE_ATTEMPTS: usize = 2;
const TARGET_PAGE_WAIT: Duration = Duration::from_secs(90);
const TARGET_PAGE_EXTEND: Duration = Duration::from_secs(45);
const EMBEDDED_PROBE_INTERVAL: Duration = Duration::from_secs(10);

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioFailureKind {
    NoSpeech,
    Fatal,
}

struct AudioFailure {
    kind: AudioFailureKind,
    error: anyhow::Error,
}

pub fn should_fallback_to_ocr(kind: AudioFailureKind) -> bool {
    kind == AudioFailureKind::NoSpeech
}

pub fn is_no_speech_ffmpeg_error(stderr: &str) -> bool {
    let lower = stderr.to_ascii_lowercase();
    lower.contains("does not contain any stream")
        || lower.contains("stream map")
        || lower.contains("no audio")
}

pub struct TempFileGuard {
    paths: Vec<PathBuf>,
}

impl TempFileGuard {
    pub fn new(paths: Vec<PathBuf>) -> Self {
        Self { paths }
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        for path in &self.paths {
            if path.exists() {
                let _ = fs::remove_file(path);
            }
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
    let audio = directory.join("audio.wav");
    let downloaded = directory.join("source.mp4");
    // Media are intermediate inputs; RAII guard ensures cleanup on both Ok and Err paths.
    let _cleanup = TempFileGuard::new(vec![audio.clone(), downloaded]);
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
    let transcript = match mode {
        TranscribeMode::Ocr => {
            crate::ocr::extract_subtitles(config, &media, &directory, &source, &title, language)?
        }
        TranscribeMode::Audio => transcribe_audio(
            config, &media, &audio, &directory, &source, &title, language,
        )
        .map_err(|failure| failure.error)?,
        TranscribeMode::Auto => {
            match transcribe_audio(
                config, &media, &audio, &directory, &source, &title, language,
            ) {
                Ok(transcript) => transcript,
                Err(failure) if should_fallback_to_ocr(failure.kind) => {
                    eprintln!(
                        "未检测到有效人声（{}），切换为画面字幕 OCR 识别",
                        failure.error
                    );
                    crate::ocr::extract_subtitles(
                        config, &media, &directory, &source, &title, language,
                    )
                    .map_err(|ocr_err| {
                        anyhow::anyhow!("未识别到有效人声，且画面字幕识别未成功：{ocr_err}")
                    })?
                }
                Err(failure) => return Err(failure.error),
            }
        }
    };
    fs::write(
        directory.join("result.json"),
        serde_json::to_vec_pretty(&transcript)?,
    )?;
    Ok(Output {
        directory,
        transcript,
    })
}

#[allow(clippy::too_many_arguments)]
fn transcribe_audio(
    config: &Config,
    media: &Path,
    audio: &Path,
    directory: &Path,
    source: &str,
    title: &str,
    language: &str,
) -> std::result::Result<Transcript, AudioFailure> {
    eprintln!("提取音轨");
    let output = Command::new("ffmpeg")
        .args(["-nostdin", "-v", "error", "-y", "-i"])
        .arg(media)
        .args(["-vn", "-ar", "16000", "-ac", "1", "-c:a", "pcm_s16le"])
        .arg(audio)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .context("无法启动提取音轨，请检查 ffmpeg 是否安装")
        .map_err(|error| AudioFailure {
            kind: AudioFailureKind::Fatal,
            error,
        })?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        if is_no_speech_ffmpeg_error(&stderr) {
            return Err(AudioFailure {
                kind: AudioFailureKind::NoSpeech,
                error: anyhow::anyhow!("视频不包含音轨"),
            });
        }
        return Err(AudioFailure {
            kind: AudioFailureKind::Fatal,
            error: anyhow::anyhow!("提取音轨失败（退出码 {:?}）", output.status.code()),
        });
    }
    if is_silent_pcm_wav(audio).map_err(|error| AudioFailure {
        kind: AudioFailureKind::Fatal,
        error,
    })? {
        return Err(AudioFailure {
            kind: AudioFailureKind::NoSpeech,
            error: anyhow::anyhow!("音频轨为静音，未检测到有效人声"),
        });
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
    )
    .map_err(|error| AudioFailure {
        kind: AudioFailureKind::Fatal,
        error,
    })?;
    let file = File::open(directory.join("transcript.json"))
        .context("无法读取 Whisper 输出文件")
        .map_err(|error| AudioFailure {
            kind: AudioFailureKind::Fatal,
            error,
        })?;
    let value: Value = serde_json::from_reader(file)
        .context("Whisper JSON 解析失败")
        .map_err(|error| AudioFailure {
            kind: AudioFailureKind::Fatal,
            error,
        })?;
    parse_whisper(&value, source, title).map_err(|error| {
        let kind = if error.to_string().contains("没有识别到语音") {
            AudioFailureKind::NoSpeech
        } else {
            AudioFailureKind::Fatal
        };
        AudioFailure { kind, error }
    })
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

pub fn extract_aweme_id(url: &str) -> Option<String> {
    let parsed = Url::parse(url).ok()?;
    for (key, value) in parsed.query_pairs() {
        if key == "modal_id" && !value.is_empty() && value.chars().all(|ch| ch.is_ascii_digit()) {
            return Some(value.into_owned());
        }
    }
    let normalized = parsed.path().trim_end_matches('/');
    for prefix in ["/video/", "/note/", "/share/video/", "/share/note/"] {
        if let Some(rest) = normalized.strip_prefix(prefix) {
            let candidate = rest.split('/').next().unwrap_or("");
            if !candidate.is_empty() && candidate.chars().all(|ch| ch.is_ascii_digit()) {
                return Some(candidate.to_owned());
            }
        }
    }
    None
}

fn resolve_aweme_id(source: &str) -> Option<String> {
    if let Some(id) = extract_aweme_id(source) {
        return Some(id);
    }
    let client = Client::builder()
        .local_address(IpAddr::V4(Ipv4Addr::UNSPECIFIED))
        .redirect(redirect::Policy::none())
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(20))
        .build()
        .ok()?;
    let mut current = source.to_owned();
    for _ in 0..3 {
        let resp = client
            .get(&current)
            .header("User-Agent", MOBILE_SHARE_UA)
            .send()
            .ok()?;
        let location = resp.headers().get("location")?.to_str().ok()?;
        let next = Url::parse(&current)
            .ok()
            .and_then(|base| base.join(location).ok())
            .map(|u| u.to_string())
            .unwrap_or_else(|| location.to_owned());
        if let Some(id) = extract_aweme_id(&next) {
            return Some(id);
        }
        current = next;
    }
    None
}

pub fn normalize_play_url(url: &str) -> String {
    url.replace("/playwm/", "/play/")
        .replace("playwm?", "play?")
}

// Lightweight mobile SSR fallback following wujunwei928/parse-video (MIT):
// fetch https://www.iesdouyin.com/share/video/<id>/ with mobile Safari UA and parse _ROUTER_DATA.
pub fn parse_mobile_share_html(html: &str, expected_aweme_id: Option<&str>) -> AwemeDetailOutcome {
    if has_verify_marker(html) && !html.contains("_ROUTER_DATA") {
        return AwemeDetailOutcome::RiskControl("移动端分享页返回验证页内容".into());
    }
    let Some(json_str) = extract_router_data_json(html) else {
        return AwemeDetailOutcome::ReadError("移动端分享页未包含 _ROUTER_DATA".into());
    };
    let router_data: Value = match serde_json::from_str(&json_str) {
        Ok(value) => value,
        Err(_) => return AwemeDetailOutcome::ReadError("_ROUTER_DATA JSON 解析失败".into()),
    };
    if let Some(loader) = router_data["loaderData"].as_object() {
        for value in loader.values() {
            let info = &value["videoInfoRes"];
            if !info.is_object() {
                continue;
            }
            if let Some(items) = info["item_list"].as_array() {
                let picked = expected_aweme_id
                    .and_then(|id| items.iter().find(|item| node_matches_aweme_id(item, id)))
                    .or_else(|| {
                        if expected_aweme_id.is_none() || items.len() == 1 {
                            items.first()
                        } else {
                            None
                        }
                    });
                if let Some(item) = picked {
                    let mut normalized = item.clone();
                    normalize_video_urls_in_place(&mut normalized);
                    if select_video_candidates(&normalized).is_ok() {
                        return AwemeDetailOutcome::Video(normalized);
                    }
                }
            }
            if let Some(filters) = info["filter_list"].as_array() {
                for filter in filters {
                    if let Some(reason) = filter["filter_reason"]
                        .as_str()
                        .or_else(|| filter["notice"].as_str())
                        .or_else(|| filter["detail_msg"].as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        return AwemeDetailOutcome::Filtered(reason.to_owned());
                    }
                }
            }
        }
    }
    if let Some(mut found) = find_video_by_id(&router_data, expected_aweme_id) {
        normalize_video_urls_in_place(&mut found);
        return AwemeDetailOutcome::Video(found);
    }
    AwemeDetailOutcome::ReadError("移动端分享页未提取到视频地址".into())
}

fn extract_router_data_json(html: &str) -> Option<String> {
    let marker_idx = html.find("window._ROUTER_DATA")?;
    let after_marker = &html[marker_idx..];
    let eq_idx = after_marker.find('=')?;
    let after_eq = &after_marker[eq_idx + 1..];
    let end_idx = after_eq.find("</script>")?;
    let trimmed = after_eq[..end_idx].trim().trim_end_matches(';').trim();
    if trimmed.starts_with('{') {
        Some(trimmed.to_owned())
    } else {
        None
    }
}

fn normalize_video_urls_in_place(value: &mut Value) {
    match value {
        Value::String(text) if text.contains("playwm") => {
            *text = normalize_play_url(text);
        }
        Value::Array(items) => {
            for item in items {
                normalize_video_urls_in_place(item);
            }
        }
        Value::Object(map) => {
            for item in map.values_mut() {
                normalize_video_urls_in_place(item);
            }
        }
        _ => {}
    }
}

fn fetch_mobile_share_video(aweme_id: &str) -> Option<AwemeDetailOutcome> {
    let client = Client::builder()
        .local_address(IpAddr::V4(Ipv4Addr::UNSPECIFIED))
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(30))
        .build()
        .ok()?;
    let share_url = format!("https://www.iesdouyin.com/share/video/{aweme_id}/");
    let response = client
        .get(&share_url)
        .header("User-Agent", MOBILE_SHARE_UA)
        .header("Accept-Language", "zh-CN,zh;q=0.9")
        .send()
        .ok()?;
    let status = response.status().as_u16();
    if status == 403 || status == 429 {
        return Some(AwemeDetailOutcome::RiskControl(format!(
            "移动端分享页返回 HTTP {status}"
        )));
    }
    if !response.status().is_success() {
        return None;
    }
    let html = response.text().ok()?;
    Some(parse_mobile_share_html(&html, Some(aweme_id)))
}

#[derive(Debug, PartialEq)]
pub enum AwemeDetailOutcome {
    Video(Value),
    Filtered(String),
    RiskControl(String),
    ReadError(String),
}

#[derive(Debug, PartialEq, Eq)]
pub enum TargetRetryDecision {
    ExtendWait(Duration),
    RetryAfter(Duration),
    Abort,
}

pub fn decide_target_retry(
    attempt: usize,
    max_attempts: usize,
    ready_state: &str,
    captcha: bool,
    detail_risk: bool,
    in_flight: usize,
    extended: bool,
) -> TargetRetryDecision {
    if captcha {
        return TargetRetryDecision::Abort;
    }
    if !extended && ready_state != "complete" && in_flight > 0 {
        return TargetRetryDecision::ExtendWait(TARGET_PAGE_EXTEND);
    }
    if attempt >= max_attempts {
        return TargetRetryDecision::Abort;
    }
    if detail_risk {
        TargetRetryDecision::RetryAfter(Duration::from_secs(15))
    } else {
        TargetRetryDecision::RetryAfter(Duration::from_secs(10))
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct PageDiagnostics {
    pub safe_url: String,
    pub ready_state: String,
    pub title: String,
    pub captcha: bool,
    pub canonical_url: Option<String>,
}

#[derive(Debug, Default)]
pub struct NetworkTracker {
    pub doc_request_id: Option<String>,
    pub doc_status: Option<i64>,
    pub net_total: usize,
    pub net_failed: usize,
    pub in_flight: HashSet<String>,
    pub detail_requests: HashMap<String, Option<i64>>,
    pub detail_sent: usize,
    pub detail_seen: usize,
    pub detail_failed: usize,
    pub captcha_net: bool,
}

impl NetworkTracker {
    pub fn on_event(&mut self, event: &Value) -> Option<(String, i64)> {
        let method = event["method"].as_str()?;
        let params = &event["params"];
        let id = params["requestId"].as_str();
        match method {
            "Network.requestWillBeSent" => {
                if let Some(req_id) = id {
                    self.net_total += 1;
                    self.in_flight.insert(req_id.to_owned());
                    if params["type"] == "Document" && self.doc_request_id.is_none() {
                        self.doc_request_id = Some(req_id.to_owned());
                    }
                    if let Some(url) = params["request"]["url"].as_str() {
                        if is_aweme_detail_url(url) {
                            self.detail_requests
                                .entry(req_id.to_owned())
                                .or_insert(None);
                            self.detail_sent += 1;
                        }
                        if is_verify_network_url(url) {
                            self.captcha_net = true;
                        }
                    }
                }
            }
            "Network.responseReceived" => {
                if let Some(req_id) = id {
                    let status = params["response"]["status"].as_i64().unwrap_or(0);
                    if self.doc_request_id.as_deref() == Some(req_id) {
                        self.doc_status = Some(status);
                    }
                    if let Some(url) = params["response"]["url"].as_str() {
                        if is_aweme_detail_url(url) {
                            self.detail_requests.insert(req_id.to_owned(), Some(status));
                            self.detail_seen += 1;
                        }
                        if is_verify_network_url(url) {
                            self.captcha_net = true;
                        }
                    }
                }
            }
            "Network.loadingFailed" => {
                if let Some(req_id) = id {
                    self.net_failed += 1;
                    self.in_flight.remove(req_id);
                    if self.detail_requests.remove(req_id).is_some() {
                        self.detail_failed += 1;
                        let reason = params["errorText"].as_str().unwrap_or("unknown");
                        eprintln!("aweme/detail 请求失败：{reason}");
                    }
                }
            }
            "Network.loadingFinished" => {
                if let Some(req_id) = id {
                    self.in_flight.remove(req_id);
                    if let Some(status_opt) = self.detail_requests.remove(req_id) {
                        return Some((req_id.to_owned(), status_opt.unwrap_or(0)));
                    }
                }
            }
            _ => {}
        }
        None
    }
}

enum TargetFetchOutcome {
    Found(Vec<String>, String),
    Terminal(anyhow::Error),
    Retry {
        next_url: Option<String>,
        backoff: Duration,
    },
}

pub fn verify_login(browser: &mut Browser) -> Result<()> {
    eprintln!("正在打开抖音首页验证登录");
    browser
        .navigate("https://www.douyin.com/")
        .context("打开抖音首页失败")?;
    for _ in 0..10 {
        thread::sleep(Duration::from_secs(2));
        let diag = inspect_page_state(browser);
        if diag.captcha {
            bail!("检测到抖音安全验证页面，请重新运行 Docker login 完成验证");
        }
        match browser.login_state() {
            Ok(AuthState::Valid) => {
                // Brief natural pause before stopping homepage feed; avoid wiping Referer via about:blank.
                thread::sleep(Duration::from_millis(1500));
                browser.stop_loading();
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
    let mut expected_id = resolve_aweme_id(source);
    let mut tried_mobile_id: Option<String> = None;
    if let Some(ref aweme_id) = expected_id {
        tried_mobile_id = Some(aweme_id.clone());
        match fetch_mobile_share_video(aweme_id) {
            Some(AwemeDetailOutcome::Video(detail)) => {
                if let Ok((urls, title)) = select_video_candidates(&detail) {
                    let path = directory.join("source.mp4");
                    eprintln!("已通过移动端分享页轻量通道获取视频地址，正在下载视频");
                    download_video_file(&urls, &path, Some(MOBILE_SHARE_UA))?;
                    return Ok((path, title));
                }
            }
            Some(AwemeDetailOutcome::Filtered(reason)) if is_deleted_filter_reason(&reason) => {
                bail!("{}", describe_filter_reason(&reason));
            }
            Some(AwemeDetailOutcome::Filtered(reason)) => {
                eprintln!("移动端轻量通道受限（{reason}），切换到已登录 Chromium 桌面页");
            }
            Some(AwemeDetailOutcome::RiskControl(note)) => {
                eprintln!("移动端轻量通道受风控（{note}），切换到已登录 Chromium 桌面页");
            }
            _ => {
                eprintln!("移动端轻量通道未直接取得视频，切换到已登录 Chromium 桌面页");
            }
        }
    }

    let mut browser = Browser::open(config, false)?;
    verify_login(&mut browser)?;
    let ua = browser.user_agent();
    browser.cdp.call(
        "Network.enable",
        json!({"maxTotalBufferSize": 50_000_000, "maxResourceBufferSize": 20_000_000}),
    )?;
    eprintln!("抖音登录有效，正在打开目标视频页面");
    let (urls, title) =
        fetch_video_candidates(&mut browser, source, &mut expected_id, &mut tried_mobile_id)?;
    let _ = browser.close();
    drop(browser);
    let path = directory.join("source.mp4");
    eprintln!("已获取视频地址，正在下载视频");
    download_video_file(&urls, &path, ua.as_deref())?;
    Ok((path, title))
}

fn fetch_video_candidates(
    browser: &mut Browser,
    source: &str,
    expected_id: &mut Option<String>,
    tried_mobile_id: &mut Option<String>,
) -> Result<(Vec<String>, String)> {
    let mut target = source.to_owned();
    for attempt in 1..=TARGET_PAGE_ATTEMPTS {
        browser.cdp.clear_events();
        browser
            .navigate_with_referrer(&target, Some("https://www.douyin.com/"))
            .context("打开目标视频页面失败")?;
        match wait_for_video_candidates(browser, attempt, expected_id.as_deref())? {
            TargetFetchOutcome::Found(urls, title) => return Ok((urls, title)),
            TargetFetchOutcome::Terminal(error) => return Err(error),
            TargetFetchOutcome::Retry { next_url, backoff } => {
                if let Some(ref resolved) = next_url {
                    if expected_id.is_none() {
                        *expected_id = extract_aweme_id(resolved);
                    }
                    target = resolved.clone();
                }
                if let Some(ref id) = *expected_id {
                    if tried_mobile_id.as_deref() != Some(id.as_str()) {
                        *tried_mobile_id = Some(id.clone());
                        if let Some(AwemeDetailOutcome::Video(detail)) =
                            fetch_mobile_share_video(id)
                        {
                            if let Ok((urls, title)) = select_video_candidates(&detail) {
                                eprintln!("桌面页未就绪，已通过移动端分享页兜底获取视频地址");
                                return Ok((urls, title));
                            }
                        }
                    }
                }
                if attempt < TARGET_PAGE_ATTEMPTS {
                    eprintln!(
                        "未捕获到视频信息，退避 {} 秒后重试打开目标页面（第 {attempt}/{TARGET_PAGE_ATTEMPTS} 次）",
                        backoff.as_secs()
                    );
                    browser.stop_loading();
                    let _ = browser.navigate("about:blank");
                    thread::sleep(backoff);
                }
            }
        }
    }
    bail!("抖音未返回可读取的视频信息，请确认视频可播放，或重新登录完成验证码")
}

fn wait_for_video_candidates(
    browser: &mut Browser,
    attempt: usize,
    expected_aweme_id: Option<&str>,
) -> Result<TargetFetchOutcome> {
    let started = Instant::now();
    let mut deadline = started + TARGET_PAGE_WAIT;
    let mut extended = false;
    let mut last_probe = Instant::now();
    let mut tracker = NetworkTracker::default();
    let mut detail_risk = false;

    loop {
        while Instant::now() < deadline {
            if let Some(event) = browser.cdp.event()? {
                if let Some((req_id, status)) = tracker.on_event(&event) {
                    match read_aweme_detail(&mut browser.cdp, &req_id, status) {
                        AwemeDetailOutcome::Video(detail) => {
                            return match select_video_candidates(&detail) {
                                Ok((urls, title)) => Ok(TargetFetchOutcome::Found(urls, title)),
                                Err(error) => Ok(TargetFetchOutcome::Terminal(error)),
                            };
                        }
                        AwemeDetailOutcome::Filtered(reason) => {
                            eprintln!("抖音返回视频受限（filter_reason={reason}）");
                            return Ok(TargetFetchOutcome::Terminal(anyhow::anyhow!(
                                describe_filter_reason(&reason)
                            )));
                        }
                        AwemeDetailOutcome::RiskControl(note) => {
                            detail_risk = true;
                            eprintln!("aweme/detail 疑似受风控或拒绝（{note}）");
                        }
                        AwemeDetailOutcome::ReadError(note) => {
                            tracker.detail_failed += 1;
                            eprintln!("aweme/detail 响应读取失败（{note}）");
                            if let Some((urls, title)) =
                                extract_embedded_video(browser, expected_aweme_id)?
                            {
                                return Ok(TargetFetchOutcome::Found(urls, title));
                            }
                        }
                    }
                }
            }
            if last_probe.elapsed() >= EMBEDDED_PROBE_INTERVAL {
                last_probe = Instant::now();
                if let Some((urls, title)) = extract_embedded_video(browser, expected_aweme_id)? {
                    return Ok(TargetFetchOutcome::Found(urls, title));
                }
                let diag = inspect_page_state(browser);
                if diag.captcha {
                    log_page_diagnostics(
                        &diag,
                        &tracker,
                        detail_risk,
                        started.elapsed().as_millis(),
                    );
                    return Ok(TargetFetchOutcome::Terminal(anyhow::anyhow!(
                        "检测到抖音安全验证页面，请重新运行 Docker login 完成验证"
                    )));
                }
            }
        }

        if let Some((urls, title)) = extract_embedded_video(browser, expected_aweme_id)? {
            return Ok(TargetFetchOutcome::Found(urls, title));
        }
        if let Some((urls, title)) = extract_dom_video(browser)? {
            eprintln!("已从页面视频元素兜底获取地址");
            return Ok(TargetFetchOutcome::Found(urls, title));
        }

        let diag = inspect_page_state(browser);
        log_page_diagnostics(&diag, &tracker, detail_risk, started.elapsed().as_millis());
        if diag.captcha {
            return Ok(TargetFetchOutcome::Terminal(anyhow::anyhow!(
                "检测到抖音安全验证页面，请重新运行 Docker login 完成验证"
            )));
        }

        match decide_target_retry(
            attempt,
            TARGET_PAGE_ATTEMPTS,
            &diag.ready_state,
            diag.captcha,
            detail_risk || tracker.captcha_net,
            tracker.in_flight.len(),
            extended,
        ) {
            TargetRetryDecision::ExtendWait(extra) => {
                extended = true;
                eprintln!(
                    "页面仍在加载（readyState={}，in_flight={}），延长等待 {} 秒",
                    diag.ready_state,
                    tracker.in_flight.len(),
                    extra.as_secs()
                );
                deadline = Instant::now() + extra;
                continue;
            }
            TargetRetryDecision::RetryAfter(backoff) => {
                return Ok(TargetFetchOutcome::Retry {
                    next_url: diag.canonical_url,
                    backoff,
                });
            }
            TargetRetryDecision::Abort => {
                return Ok(TargetFetchOutcome::Retry {
                    next_url: diag.canonical_url,
                    backoff: Duration::from_secs(10),
                });
            }
        }
    }
}

pub fn is_aweme_detail_url(url: &str) -> bool {
    [
        "/aweme/v1/web/aweme/detail",
        "/aweme/v2/web/aweme/detail",
        "/web/api/v2/aweme/iteminfo",
    ]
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

fn is_verify_network_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    if lower.contains("nocaptcha") {
        return false;
    }
    lower.contains("verify.snssdk.com")
        || lower.contains("rmc.bytedance.com")
        || lower.contains("verify.zijieapi.com")
        || lower.contains("verify_center")
        || lower.contains("captcha")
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

fn is_deleted_filter_reason(reason: &str) -> bool {
    matches!(reason, "core_dep" | "status_delete" | "delete")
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

fn extract_embedded_video(
    browser: &mut Browser,
    expected_aweme_id: Option<&str>,
) -> Result<Option<(Vec<String>, String)>> {
    let expression = r#"(()=>{
        const sources = [];
        const pushSafe = (obj) => {
            if (!obj) return;
            try { sources.push(JSON.parse(JSON.stringify(obj))); } catch (e) {}
        };
        if (window._ROUTER_DATA) pushSafe(window._ROUTER_DATA);
        for (const id of ['RENDER_DATA', 'SIGI_STATE']) {
            const el = document.getElementById(id);
            if (el && el.textContent) {
                const raw = el.textContent.trim();
                try { sources.push(JSON.parse(decodeURIComponent(raw))); continue; } catch (e) {}
                try { sources.push(JSON.parse(raw)); } catch (e) {}
            }
        }
        if (sources.length === 0) {
            for (const script of document.querySelectorAll('script')) {
                const txt = script.textContent || '';
                const idx = txt.indexOf('window._ROUTER_DATA');
                if (idx >= 0) {
                    const eq = txt.indexOf('=', idx);
                    if (eq >= 0) {
                        const body = txt.slice(eq + 1).trim().replace(/;\s*$/, '');
                        try { sources.push(JSON.parse(body)); break; } catch (e) {}
                    }
                }
            }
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
    let Some(detail) = find_video_by_id(&evaluated["result"]["value"], expected_aweme_id) else {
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
        const isVisible = (el) => {
            if (!el) return false;
            const style = window.getComputedStyle(el);
            if (!style || style.display === 'none' || style.visibility === 'hidden' || style.opacity === '0') return false;
            const rect = el.getBoundingClientRect();
            return rect.width > 10 && rect.height > 10;
        };
        const hasCaptchaDom = [...document.querySelectorAll('#captcha_container, .captcha_verify_container, iframe[src*="verify"], iframe[src*="captcha"]')].some((el) => {
            const id = String(el.id || '').toLowerCase();
            const src = String(el.getAttribute('src') || '').toLowerCase();
            if (id.includes('nocaptcha') || src.includes('nocaptcha')) return false;
            return isVisible(el);
        });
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
    tracker: &NetworkTracker,
    detail_risk: bool,
    elapsed_ms: u128,
) {
    let doc_status = tracker
        .doc_status
        .map(|s| s.to_string())
        .unwrap_or_else(|| "none".into());
    eprintln!(
        "目标页面诊断：url={} doc_status={} readyState={} elapsed_ms={} net_total={} net_failed={} in_flight={} detail_sent={} detail_seen={} detail_failed={} detail_risk={} captcha_net={} captcha={}",
        diag.safe_url,
        doc_status,
        diag.ready_state,
        elapsed_ms,
        tracker.net_total,
        tracker.net_failed,
        tracker.in_flight.len(),
        tracker.detail_sent,
        tracker.detail_seen,
        tracker.detail_failed,
        detail_risk,
        tracker.captcha_net,
        diag.captcha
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

fn download_video_file(urls: &[String], path: &Path, user_agent: Option<&str>) -> Result<()> {
    let maximum: u64 = std::env::var("VIDEO_MAX_DOWNLOAD_MB")
        .unwrap_or_else(|_| "2048".into())
        .parse::<u64>()?
        .checked_mul(1048576)
        .context("下载大小设置过大")?;
    let ua = user_agent
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(DEFAULT_DESKTOP_UA);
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
                .header("User-Agent", ua)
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

fn node_matches_aweme_id(value: &Value, expected_id: &str) -> bool {
    for key in ["aweme_id", "awemeId"] {
        if let Some(raw) = value.get(key) {
            if raw.as_str() == Some(expected_id)
                || raw.as_u64().is_some_and(|n| n.to_string() == expected_id)
            {
                return true;
            }
        }
    }
    false
}

fn is_playable_video_node(value: &Value) -> bool {
    value
        .get("video")
        .is_some_and(|video| video.get("play_addr").is_some() || video.get("playAddr").is_some())
        && select_video_candidates(value).is_ok()
}

pub fn find_video(value: &Value) -> Option<Value> {
    find_video_by_id(value, None)
}

pub fn find_video_by_id(value: &Value, expected_aweme_id: Option<&str>) -> Option<Value> {
    if let Some(expected_id) = expected_aweme_id {
        return find_video_matching_id(value, expected_id);
    }
    if is_playable_video_node(value) {
        return Some(value.clone());
    }
    match value {
        Value::Object(items) => items.values().find_map(|item| find_video_by_id(item, None)),
        Value::Array(items) => items.iter().find_map(|item| find_video_by_id(item, None)),
        _ => None,
    }
}

fn find_video_matching_id(value: &Value, expected_id: &str) -> Option<Value> {
    if node_matches_aweme_id(value, expected_id) && is_playable_video_node(value) {
        return Some(value.clone());
    }
    match value {
        Value::Object(items) => items
            .values()
            .find_map(|item| find_video_matching_id(item, expected_id)),
        Value::Array(items) => items
            .iter()
            .find_map(|item| find_video_matching_id(item, expected_id)),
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
