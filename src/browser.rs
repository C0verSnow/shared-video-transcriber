use crate::config::{private_dir, Config};
use anyhow::{bail, Context, Result};
use reqwest::blocking::Client;
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    fs,
    net::{TcpListener, TcpStream},
    path::Path,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};
use tempfile::NamedTempFile;
use tungstenite::{stream::MaybeTlsStream, Message, WebSocket};

const DEFAULT_CDP_TIMEOUT: Duration = Duration::from_secs(30);
const NAVIGATE_TIMEOUT: Duration = Duration::from_secs(60);
const NAVIGATE_ATTEMPTS: usize = 3;
const MAX_QUEUED_EVENTS: usize = 2048;

pub struct Browser {
    chrome: Child,
    helpers: Vec<Child>,
    pub cdp: Cdp,
    portal: Option<crate::portal::Portal>,
    pub browser_version: Option<String>,
    closed: bool,
}

impl Browser {
    pub fn open(config: &Config, gui: bool) -> Result<Self> {
        private_dir(&config.profile())?;
        let ini_path = config.profile().join("browser.ini");
        if !ini_path.is_file() {
            fs::write(&ini_path, include_str!("../config/browser.ini"))?;
        }
        let user_data = config.profile().join("user-data");
        cleanup_singleton_locks(&user_data)?;

        let mut helpers = Helpers(Vec::new());
        let display = match std::env::var("DISPLAY") {
            Ok(existing) if !existing.trim().is_empty() => existing,
            _ => {
                let (selected, xvfb) = start_xvfb()?;
                helpers.0.push(xvfb);
                selected
            }
        };
        if gui {
            helpers.0.push(spawn(Command::new("x11vnc").args([
                "-display",
                &display,
                "-localhost",
                "-nopw",
                "-forever",
                "-shared",
                "-rfbport",
                "5900",
            ]))?);
        }

        let debug_port = allocate_debug_port(gui)?;
        let chrome_stderr = NamedTempFile::new_in(&config.data)?;
        let stderr_writer = chrome_stderr.reopen()?;
        let mut command = Command::new(&config.chromium);
        command
            .env("DISPLAY", &display)
            .env("LANG", "zh_CN.UTF-8")
            .env("LANGUAGE", "zh_CN:zh")
            .args(chromium_args(&user_data, debug_port))
            .stdout(Stdio::null())
            .stderr(Stdio::from(stderr_writer));
        let mut chrome = command
            .spawn()
            .context("浏览器组件启动失败，请使用项目 Docker 镜像")?;

        let connection = connect_page(debug_port, &mut chrome, chrome_stderr.path());
        if connection.is_err() {
            let _ = chrome.kill();
            let _ = chrome.wait();
        }
        let (cdp, browser_version) = connection?;
        if let Some(runtime_ver) = browser_version.as_deref() {
            eprintln!("Chromium 运行版本：{runtime_ver}");
            if let Some(profile_ver) = read_profile_browser_version(&config.profile()) {
                if let Some(warning) = check_browser_version_compat(&profile_ver, runtime_ver) {
                    eprintln!("{warning}");
                }
            }
        }
        Ok(Self {
            chrome,
            helpers: std::mem::take(&mut helpers.0),
            cdp,
            portal: gui.then(crate::portal::Portal::start),
            browser_version,
            closed: false,
        })
    }

    pub fn navigate(&mut self, url: &str) -> Result<()> {
        self.navigate_with_referrer(url, None)
    }

    pub fn navigate_with_referrer(&mut self, url: &str, referrer: Option<&str>) -> Result<()> {
        let mut last_error = None;
        let params = match referrer {
            Some(value) if !value.is_empty() => json!({"url": url, "referrer": value}),
            _ => json!({"url": url}),
        };
        for attempt in 1..=NAVIGATE_ATTEMPTS {
            match self
                .cdp
                .call_with_timeout("Page.navigate", params.clone(), NAVIGATE_TIMEOUT)
            {
                Ok(result) => {
                    if let Some(error_text) = navigate_error(&result) {
                        last_error = Some(anyhow::anyhow!("页面导航失败：{error_text}"));
                    } else {
                        return Ok(());
                    }
                }
                Err(error) => {
                    last_error = Some(error);
                }
            }
            if attempt < NAVIGATE_ATTEMPTS {
                eprintln!("页面打开超时或异常，准备重试（第 {attempt}/{NAVIGATE_ATTEMPTS} 次）");
                self.stop_loading();
                thread::sleep(Duration::from_secs(2));
            }
        }
        Err(last_error.unwrap_or_else(|| anyhow::anyhow!("浏览器操作超时：Page.navigate")))
    }

    pub fn stop_loading(&mut self) {
        let _ = self
            .cdp
            .call_with_timeout("Page.stopLoading", json!({}), Duration::from_secs(5));
    }

    pub fn user_agent(&mut self) -> Option<String> {
        let result = self
            .cdp
            .call(
                "Runtime.evaluate",
                json!({"expression": "navigator.userAgent", "returnByValue": true}),
            )
            .ok()?;
        result["result"]["value"]
            .as_str()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    }

    pub fn login_state(&mut self) -> Result<AuthState> {
        let result = self.cdp.call("Runtime.evaluate", json!({
            "expression": "(async()=>{try{const r=await fetch('/aweme/v1/web/user/profile/self/?device_platform=webapp&aid=6383',{credentials:'include',signal:AbortSignal.timeout(15000)});return await r.json()}catch(e){return null}})()",
            "awaitPromise":true,"returnByValue":true
        }))?;
        Ok(auth_state(&result["result"]["value"]))
    }

    pub fn close(&mut self) -> Result<()> {
        // Browser.close flushes all profile databases before the archive is created.
        let _ = self.cdp.socket.send(Message::Text(
            json!({"id":999999,"method":"Browser.close"})
                .to_string()
                .into(),
        ));
        let deadline = Instant::now() + Duration::from_secs(20);
        while Instant::now() < deadline {
            if let Some(status) = self.chrome.try_wait()? {
                if !status.success() {
                    bail!("Chromium 未正常退出，停止归档");
                }
                self.closed = true;
                return Ok(());
            }
            thread::sleep(Duration::from_millis(200));
        }
        bail!("Chromium 关闭超时，停止归档")
    }
}

impl Drop for Browser {
    fn drop(&mut self) {
        self.portal.take();

        if !self.closed {
            let _ = self.chrome.kill();
            let _ = self.chrome.wait();
        }
        for child in &mut self.helpers {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

struct Helpers(Vec<Child>);
impl Drop for Helpers {
    fn drop(&mut self) {
        for child in &mut self.0 {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

// Keep browser flags aligned with docker-compose.login.yml and avoid --enable-automation
// or Runtime.enable, following autoscrape-labs/pydoll stealth findings.
pub fn chromium_args(user_data_dir: &Path, debug_port: u16) -> Vec<String> {
    vec![
        "--remote-debugging-address=127.0.0.1".into(),
        format!("--remote-debugging-port={debug_port}"),
        "--no-first-run".into(),
        "--no-default-browser-check".into(),
        "--password-store=basic".into(),
        "--disable-dev-shm-usage".into(),
        "--window-size=1440,1000".into(),
        "--lang=zh-CN".into(),
        "--disable-blink-features=AutomationControlled".into(),
        "--force-webrtc-ip-handling-policy=disable_non_proxied_udp".into(),
        "--disable-quic".into(),
        "--disable-background-networking".into(),
        "--disable-component-update".into(),
        "--no-pings".into(),
        "--metrics-recording-only".into(),
        format!("--user-data-dir={}", user_data_dir.display()),
        "about:blank".into(),
    ]
}

pub fn cleanup_singleton_locks(user_data_dir: &Path) -> Result<()> {
    if !user_data_dir.is_dir() {
        return Ok(());
    }
    for entry in fs::read_dir(user_data_dir)? {
        let entry = entry?;
        if entry.file_name().to_string_lossy().starts_with("Singleton") {
            let path = entry.path();
            if fs::symlink_metadata(&path).is_ok() {
                let _ = fs::remove_file(&path);
            }
        }
    }
    Ok(())
}

pub fn should_queue_cdp_event(message: &Value) -> bool {
    let Some(method) = message["method"].as_str() else {
        return false;
    };
    if method == "Network.dataReceived" {
        return false;
    }
    method.starts_with("Network.") || method.starts_with("Page.")
}

pub fn check_browser_version_compat(
    profile_version: &str,
    runtime_version: &str,
) -> Option<String> {
    let profile_major = parse_chromium_major(profile_version)?;
    let runtime_major = parse_chromium_major(runtime_version)?;
    if runtime_major < profile_major {
        Some(format!(
            "警告：CI 运行的 Chromium 主版本（{runtime_major}）低于登录档案采集版本（{profile_major}），Cookie/存储可能不兼容"
        ))
    } else {
        None
    }
}

fn parse_chromium_major(version: &str) -> Option<u32> {
    let after_slash = version.rsplit('/').next().unwrap_or(version);
    for token in after_slash.split(|c: char| !c.is_ascii_digit() && c != '.') {
        if let Some(major) = token.split('.').next().and_then(|s| s.parse::<u32>().ok()) {
            if major >= 50 {
                return Some(major);
            }
        }
    }
    None
}

fn read_profile_browser_version(profile_dir: &Path) -> Option<String> {
    for name in ["login-valid.json", "login-ready.json"] {
        let path = profile_dir.join(name);
        if let Ok(content) = fs::read_to_string(path) {
            if let Ok(value) = serde_json::from_str::<Value>(&content) {
                if let Some(ver) = value["browser_version"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    return Some(ver.to_owned());
                }
            }
        }
    }
    None
}

fn allocate_debug_port(gui: bool) -> Result<u16> {
    if gui {
        if let Ok(listener) = TcpListener::bind(("127.0.0.1", 9222)) {
            return Ok(listener.local_addr()?.port());
        }
    }
    let listener = TcpListener::bind(("127.0.0.1", 0)).context("无法分配本地 Chromium 调试端口")?;
    Ok(listener.local_addr()?.port())
}

fn start_xvfb() -> Result<(String, Child)> {
    let mut display_num = None;
    for candidate in 99u32..=199 {
        let lock = format!("/tmp/.X{candidate}-lock");
        let sock = format!("/tmp/.X11-unix/X{candidate}");
        if !Path::new(&lock).exists() && !Path::new(&sock).exists() {
            display_num = Some(candidate);
            break;
        }
    }
    let num = display_num.context("没有可用的 Xvfb 显示号")?;
    let display = format!(":{num}");
    let mut child = spawn(Command::new("Xvfb").args([
        &display,
        "-screen",
        "0",
        "1440x1000x24",
        "-nolisten",
        "tcp",
    ]))?;
    let socket_path = format!("/tmp/.X11-unix/X{num}");
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if Path::new(&socket_path).exists() {
            return Ok((display, child));
        }
        if let Some(status) = child.try_wait()? {
            bail!("Xvfb 提前退出（退出码 {:?}）", status.code());
        }
        thread::sleep(Duration::from_millis(100));
    }
    Ok((display, child))
}

fn spawn(command: &mut Command) -> Result<Child> {
    command
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .context("浏览器组件启动失败，请使用项目 Docker 镜像")
}

fn read_stderr_tail(path: &Path) -> String {
    let Ok(bytes) = fs::read(path) else {
        return String::new();
    };
    let start = bytes.len().saturating_sub(1024);
    String::from_utf8_lossy(&bytes[start..])
        .lines()
        .rev()
        .take(6)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect::<Vec<_>>()
        .join(" | ")
}

fn connect_page(
    port: u16,
    chrome: &mut Child,
    stderr_path: &Path,
) -> Result<(Cdp, Option<String>)> {
    let client = Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(2))
        .build()?;
    let version_url = format!("http://127.0.0.1:{port}/json/version");
    let list_url = format!("http://127.0.0.1:{port}/json/list");
    for _ in 0..60 {
        if let Some(status) = chrome.try_wait()? {
            let tail = read_stderr_tail(stderr_path);
            if tail.is_empty() {
                bail!("Chromium 启动后提前退出（退出码 {:?}）", status.code());
            }
            bail!(
                "Chromium 启动后提前退出（退出码 {:?}）：{tail}",
                status.code()
            );
        }
        if let Ok(response) = client.get(&list_url).send() {
            if let Ok(pages) = response.json::<Vec<Value>>() {
                let mut targets = pages
                    .iter()
                    .filter(|p| p["type"] == "page" && p["webSocketDebuggerUrl"].is_string());
                let first = targets.next();
                let page = first
                    .filter(|p| p["url"] == "about:blank")
                    .or_else(|| targets.find(|p| p["url"] == "about:blank"))
                    .or(first);
                if let Some(url) = page.and_then(|p| p["webSocketDebuggerUrl"].as_str()) {
                    let version = client
                        .get(&version_url)
                        .send()
                        .ok()
                        .and_then(|resp| resp.json::<Value>().ok())
                        .and_then(|v| v["Browser"].as_str().map(str::to_owned));
                    return Ok((Cdp::connect(url)?, version));
                }
            }
        }
        thread::sleep(Duration::from_millis(500));
    }
    let tail = read_stderr_tail(stderr_path);
    if tail.is_empty() {
        bail!("Chromium 调试接口未启动；请确认容器支持 Chromium 沙箱");
    }
    bail!("Chromium 调试接口未启动；stderr：{tail}")
}

#[derive(Debug, PartialEq, Eq)]
pub enum AuthState {
    Valid,
    Expired,
    Unknown,
}

pub fn navigate_error(result: &Value) -> Option<&str> {
    result["errorText"]
        .as_str()
        .map(str::trim)
        .filter(|text| !text.is_empty())
}

pub fn auth_state(value: &Value) -> AuthState {
    if value["status_code"] == 0
        && value["user"]["uid"]
            .as_str()
            .is_some_and(|uid| !uid.is_empty() && uid != "0")
    {
        AuthState::Valid
    } else if value["status_code"].as_i64().is_some_and(|code| code != 0) {
        AuthState::Expired
    } else {
        AuthState::Unknown
    }
}

pub struct Cdp {
    socket: WebSocket<MaybeTlsStream<TcpStream>>,
    next_id: u64,
    events: VecDeque<Value>,
}

impl Cdp {
    fn connect(url: &str) -> Result<Self> {
        let (mut socket, _) = tungstenite::connect(url).context("无法连接 Chromium CDP")?;
        if let MaybeTlsStream::Plain(stream) = socket.get_mut() {
            stream.set_read_timeout(Some(Duration::from_secs(2)))?;
            stream.set_write_timeout(Some(Duration::from_secs(5)))?;
        }
        Ok(Self {
            socket,
            next_id: 0,
            events: VecDeque::new(),
        })
    }

    pub fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        self.call_with_timeout(method, params, DEFAULT_CDP_TIMEOUT)
    }

    pub fn call_with_timeout(
        &mut self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value> {
        self.next_id += 1;
        let id = self.next_id;
        self.socket.send(Message::Text(
            json!({"id":id,"method":method,"params":params})
                .to_string()
                .into(),
        ))?;
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            let Some(message) = self.read()? else {
                continue;
            };
            if message["id"] == id {
                if let Some(error) = message.get("error") {
                    if let Some(detail) = error["message"].as_str().filter(|s| !s.is_empty()) {
                        bail!("浏览器未能完成 {method}：{detail}");
                    }
                    bail!("浏览器未能完成 {method}");
                }
                return Ok(message["result"].clone());
            }
            if should_queue_cdp_event(&message) {
                if self.events.len() >= MAX_QUEUED_EVENTS {
                    self.events.pop_front();
                }
                self.events.push_back(message);
            }
        }
        bail!("浏览器操作超时：{method}")
    }

    pub fn event(&mut self) -> Result<Option<Value>> {
        if let Some(event) = self.events.pop_front() {
            return Ok(Some(event));
        }
        self.read()
    }

    pub fn clear_events(&mut self) {
        self.events.clear();
    }

    fn read(&mut self) -> Result<Option<Value>> {
        match self.socket.read() {
            Ok(Message::Text(message)) => Ok(Some(serde_json::from_str(&message)?)),
            Ok(Message::Close(_)) => bail!("浏览器连接已中断"),
            Ok(_) => Ok(None),
            Err(tungstenite::Error::Io(error))
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                Ok(None)
            }
            Err(_) => bail!("浏览器连接已中断"),
        }
    }
}
