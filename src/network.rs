use anyhow::{bail, Context, Result};
use reqwest::blocking::{Client, Response};
use serde_json::Value;
use std::{env, net::IpAddr, process::Command, thread, time::Duration};

const CHECK_ATTEMPTS: usize = 3;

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
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(25))
        .build()?;
    let trace = retry_get(
        &client,
        "https://www.cloudflare.com/cdn-cgi/trace",
        "无法检查实际出口",
    )?
    .text()
    .context("出口检查响应读取失败")?;
    let _address = trace
        .lines()
        .find_map(|line| line.strip_prefix("ip="))
        .context("出口检查没有返回 IP")?
        .parse::<IpAddr>()?;
    if !trace.lines().any(|line| line == "loc=CN") {
        bail!("实际出口不是中国大陆，停止任务");
    }
    retry_get(&client, "https://www.douyin.com/", "当前出口无法访问抖音")?;
    eprintln!("Tailscale 出口、地区和抖音连通检查通过");
    Ok(())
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
                last_error = Some(anyhow::anyhow!("Tailscale 没有选中在线的 exit node，停止任务"));
            } else {
                let selected = &status["ExitNodeStatus"]["ID"];
                if !status["Peer"].as_object().is_some_and(|peers| {
                    peers
                        .values()
                        .any(|peer| peer["ID"] == *selected && peer["HostName"] == expected)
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

fn retry_get(client: &Client, url: &str, failure: &str) -> Result<Response> {
    let mut last_error = None;
    for attempt in 1..=CHECK_ATTEMPTS {
        match client
            .get(url)
            .send()
            .and_then(|response| response.error_for_status())
        {
            Ok(response) => return Ok(response),
            Err(error) => {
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
