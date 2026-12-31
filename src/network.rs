use anyhow::{bail, Context, Result};
use reqwest::blocking::{Client, Response};
use serde_json::Value;
use std::{
    env,
    error::Error as StdError,
    net::{IpAddr, Ipv4Addr, ToSocketAddrs},
    process::Command,
    thread,
    time::Duration,
};

const CHECK_ATTEMPTS: usize = 3;
const PROBE_USER_AGENT: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/156.0.0.0 Safari/537.36";

pub fn check() -> Result<()> {
    match env::var("NETWORK_MODE")
        .unwrap_or_else(|_| "direct".into())
        .as_str()
    {
        "direct" => Ok(()),
        "tailscale" => check_tailscale(),
        _ => bail!("NETWORK_MODE 只支持 direct 或 tailscale"),
    }
}

fn check_tailscale() -> Result<()> {
    let expected = crate::config::required("TAILSCALE_EXIT_NODE")?;
    verify_exit_node_ready(&expected)?;
    let client = Client::builder()
        .no_proxy()
        .local_address(IpAddr::V4(Ipv4Addr::UNSPECIFIED))
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(20))
        .build()?;
    verify_mainland_ip(&client, &expected)?;
    retry_get(&client, "https://www.douyin.com/", "当前出口无法访问抖音")?;
    eprintln!("Tailscale 出口、地区和抖音连通检查通过");
    Ok(())
}

pub fn format_error_chain(error: &dyn StdError) -> String {
    let mut parts = vec![error.to_string()];
    let mut current = error.source();
    while let Some(source) = current {
        parts.push(source.to_string());
        current = source.source();
    }
    parts.join(": ")
}

fn is_mainland_region(country: &str, region: &str) -> bool {
    country == "中国" && !["香港", "澳门", "台湾"].iter().any(|r| region.contains(r))
}

pub fn parse_ipip_mainland(body: &str) -> Result<bool> {
    let value: Value = serde_json::from_str(body).context("ipip 出口响应格式异常")?;
    if value["ret"] != "ok" {
        bail!("ipip 出口检查未返回有效结果");
    }
    value["data"]["ip"]
        .as_str()
        .context("出口检查没有返回 IP")?
        .parse::<IpAddr>()?;
    let location = value["data"]["location"]
        .as_array()
        .context("出口检查缺少地区信息")?;
    let country = location.first().and_then(Value::as_str).unwrap_or("");
    let region = location.get(1).and_then(Value::as_str).unwrap_or("");
    Ok(is_mainland_region(country, region))
}

pub fn parse_bilibili_mainland(body: &str) -> Result<bool> {
    let value: Value = serde_json::from_str(body).context("bilibili 出口响应格式异常")?;
    if value["code"] != 0 {
        bail!("bilibili 出口检查未返回有效结果");
    }
    value["data"]["addr"]
        .as_str()
        .context("出口检查没有返回 IP")?
        .parse::<IpAddr>()?;
    let country = value["data"]["country"].as_str().unwrap_or("");
    let province = value["data"]["province"].as_str().unwrap_or("");
    Ok(is_mainland_region(country, province))
}

pub fn parse_qq_mainland(body: &str) -> Result<bool> {
    let value: Value = serde_json::from_str(body).context("qq 出口响应格式异常")?;
    if value["ret"] != 0 {
        bail!("qq 出口检查未返回有效结果");
    }
    value["ip"]
        .as_str()
        .context("出口检查没有返回 IP")?
        .parse::<IpAddr>()?;
    let country = value["country"].as_str().unwrap_or("");
    let province = value["province"].as_str().unwrap_or("");
    Ok(is_mainland_region(country, province))
}

pub fn parse_cloudflare_trace_mainland(body: &str) -> Result<bool> {
    let _address = body
        .lines()
        .find_map(|line| line.strip_prefix("ip="))
        .context("出口检查没有返回 IP")?
        .parse::<IpAddr>()?;
    Ok(body.lines().any(|line| line == "loc=CN"))
}

type MainlandProbe = (&'static str, fn(&str) -> Result<bool>);

fn verify_mainland_ip(client: &Client, expected: &str) -> Result<()> {
    let probes: [MainlandProbe; 4] = [
        ("https://myip.ipip.net/json", parse_ipip_mainland),
        (
            "https://api.live.bilibili.com/xlive/web-room/v1/index/getIpInfo",
            parse_bilibili_mainland,
        ),
        ("https://r.inews.qq.com/api/ip2city", parse_qq_mainland),
        (
            "https://www.cloudflare.com/cdn-cgi/trace",
            parse_cloudflare_trace_mainland,
        ),
    ];
    let mut last_error = None;
    let mut all_network_errors = true;
    for attempt in 1..=CHECK_ATTEMPTS {
        for (url, parser) in probes {
            let response = client
                .get(url)
                .header("User-Agent", PROBE_USER_AGENT)
                .send()
                .and_then(|resp| resp.error_for_status())
                .and_then(|resp| resp.text());
            match response {
                Ok(body) => {
                    all_network_errors = false;
                    match parser(&body) {
                        Ok(true) => return Ok(()),
                        Ok(false) => bail!("实际出口不是中国大陆，停止任务"),
                        Err(error) => {
                            eprintln!("出口探测解析异常（{url}）：{error}");
                            last_error = Some(error);
                        }
                    }
                }
                Err(error) => {
                    eprintln!("出口探测异常（{url}）：{}", format_error_chain(&error));
                    last_error = Some(anyhow::Error::new(error).context("无法检查实际出口"));
                }
            }
        }
        if attempt < CHECK_ATTEMPTS {
            eprintln!("无法检查实际出口，准备重试（第 {attempt}/{CHECK_ATTEMPTS} 次）");
            ping_exit_node(expected);
            thread::sleep(Duration::from_secs(3));
        }
    }
    log_exit_diagnostics(expected);
    if all_network_errors {
        bail!("无法通过 Tailscale 出口访问公网（所有探测源均连接失败，请检查大陆出口节点的公网转发、DNS 与网络状态）");
    }
    Err(last_error.unwrap_or_else(|| anyhow::anyhow!("无法检查实际出口")))
}

fn ping_exit_node(expected: &str) {
    let _ = Command::new("tailscale")
        .args([
            "ping",
            "--c=2",
            "--timeout=10s",
            "--until-direct=false",
            expected,
        ])
        .output();
}

fn log_exit_diagnostics(expected: &str) {
    let dns_state = match ("myip.ipip.net", 443).to_socket_addrs() {
        Ok(mut addrs) => {
            if addrs.next().is_some() {
                "ok".to_owned()
            } else {
                "empty".to_owned()
            }
        }
        Err(error) => format!("failed ({error})"),
    };
    let tailscale_summary = Command::new("tailscale")
        .args(["status", "--json"])
        .output()
        .ok()
        .filter(|out| out.status.success())
        .and_then(|out| serde_json::from_slice::<Value>(&out.stdout).ok())
        .map(|status| {
            let backend = status["BackendState"].as_str().unwrap_or("unknown");
            let exit_online = status["ExitNodeStatus"]["Online"]
                .as_bool()
                .unwrap_or(false);
            let relay = status["Peer"]
                .as_object()
                .and_then(|peers| {
                    peers
                        .values()
                        .find(|peer| peer_matches_expected(peer, expected))
                })
                .and_then(|peer| peer["Relay"].as_str())
                .filter(|r| !r.is_empty())
                .unwrap_or("none");
            format!("backend={backend} exit_online={exit_online} relay={relay}")
        })
        .unwrap_or_else(|| "unavailable".to_owned());
    eprintln!("出口诊断：dns={dns_state} tailscale=({tailscale_summary})");
}

fn verify_exit_node_ready(expected: &str) -> Result<()> {
    let mut last_error = None;
    for attempt in 1..=CHECK_ATTEMPTS {
        let output = Command::new("tailscale")
            .args(["status", "--json"])
            .output()
            .context("无法读取 Tailscale 状态，请先连接出口节点")?;
        if !output.status.success() {
            last_error = Some(anyhow::anyhow!("Tailscale 状态读取失败"));
        } else {
            let status: Value = serde_json::from_slice(&output.stdout)?;
            if status["BackendState"] != "Running" || status["ExitNodeStatus"]["Online"] != true {
                last_error = Some(anyhow::anyhow!(
                    "Tailscale 没有选中在线的 exit node，停止任务"
                ));
            } else {
                let selected = &status["ExitNodeStatus"]["ID"];
                if !status["Peer"].as_object().is_some_and(|peers| {
                    peers.values().any(|peer| {
                        peer["ID"] == *selected && peer_matches_expected(peer, expected)
                    })
                }) {
                    bail!("Tailscale 选中的出口不符合 TAILSCALE_EXIT_NODE，停止任务");
                }
                return Ok(());
            }
        }
        if attempt < CHECK_ATTEMPTS {
            thread::sleep(Duration::from_secs(2));
        }
    }
    Err(last_error.unwrap_or_else(|| anyhow::anyhow!("Tailscale 出口状态检查失败")))
}

fn peer_matches_expected(peer: &Value, expected: &str) -> bool {
    if peer["HostName"]
        .as_str()
        .is_some_and(|name| name.eq_ignore_ascii_case(expected))
    {
        return true;
    }
    peer["TailscaleIPs"]
        .as_array()
        .is_some_and(|ips| ips.iter().any(|ip| ip.as_str() == Some(expected)))
}

fn retry_get(client: &Client, url: &str, failure: &str) -> Result<Response> {
    let mut last_error = None;
    for attempt in 1..=CHECK_ATTEMPTS {
        match client
            .get(url)
            .header("User-Agent", PROBE_USER_AGENT)
            .send()
            .and_then(|response| response.error_for_status())
        {
            Ok(response) => return Ok(response),
            Err(error) => {
                eprintln!("{failure}（{url}）：{}", format_error_chain(&error));
                last_error = Some(anyhow::Error::new(error).context(failure.to_owned()));
                if attempt < CHECK_ATTEMPTS {
                    eprintln!("{failure}，准备重试（第 {attempt}/{CHECK_ATTEMPTS} 次）");
                    thread::sleep(Duration::from_secs(3));
                }
            }
        }
    }
    Err(last_error.unwrap_or_else(|| anyhow::anyhow!("{failure}")))
}
