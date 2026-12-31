import { spawnSync } from 'node:child_process';
import { setTimeout as sleep } from 'node:timers/promises';

async function retry(label, fn, attempts = 3) {
  let lastError;
  for (let attempt = 1; attempt <= attempts; attempt += 1) {
    try {
      return await fn();
    } catch (error) {
      lastError = error;
      if (attempt < attempts) {
        console.error(`${label}失败，准备重试（第 ${attempt}/${attempts} 次）`);
        await sleep(3000);
      }
    }
  }
  throw lastError;
}

const PROBE_UA = 'Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/156.0.0.0 Safari/537.36';

function curlGet(url, extraHeaders = []) {
  const args = ['-4', '-fsS', '--connect-timeout', '20', '--max-time', '25'];
  for (const header of extraHeaders) {
    args.push('-H', header);
  }
  args.push(url);
  const res = spawnSync('curl', args, { encoding: 'utf8' });
  if (res.status || res.error) {
    throw Error((res.stderr || res.error?.message || `exit ${res.status}`).trim());
  }
  return res.stdout;
}

function isMainlandRegion(country, region = '') {
  return country === '中国' && !['香港', '澳门', '台湾'].some(excluded => region.includes(excluded));
}

async function checkMainlandExit() {
  const probes = [
    {
      name: 'ipip',
      url: 'https://myip.ipip.net/json',
      isMainland: text => {
        const payload = JSON.parse(text);
        if (payload?.ret !== 'ok' || !payload?.data?.ip || !Array.isArray(payload?.data?.location)) {
          throw Error('ipip 出口检查响应异常');
        }
        const [country, region] = payload.data.location;
        return isMainlandRegion(country, region);
      },
    },
    {
      name: 'bilibili',
      url: 'https://api.live.bilibili.com/xlive/web-room/v1/index/getIpInfo',
      isMainland: text => {
        const payload = JSON.parse(text);
        if (payload?.code !== 0 || !payload?.data?.addr) {
          throw Error('bilibili 出口检查响应异常');
        }
        return isMainlandRegion(payload.data.country, payload.data.province || '');
      },
    },
    {
      name: 'qq',
      url: 'https://r.inews.qq.com/api/ip2city',
      isMainland: text => {
        const payload = JSON.parse(text);
        if (payload?.ret !== 0 || !payload?.ip) {
          throw Error('qq 出口检查响应异常');
        }
        return isMainlandRegion(payload.country, payload.province || '');
      },
    },
    {
      name: 'cloudflare',
      url: 'https://www.cloudflare.com/cdn-cgi/trace',
      isMainland: text => text.split('\n').includes('loc=CN'),
    },
  ];
  let lastError;
  for (let attempt = 1; attempt <= 3; attempt += 1) {
    for (const probe of probes) {
      let ok;
      try {
        ok = probe.isMainland(curlGet(probe.url, [`User-Agent: ${PROBE_UA}`]));
      } catch (error) {
        console.error(`${probe.name} 探测异常：${error.message}`);
        lastError = error;
        continue;
      }
      if (!ok) throw Error('实际公网出口不是中国大陆');
      return;
    }
    if (attempt < 3) {
      console.error(`大陆出口检查失败，准备重试（第 ${attempt}/3 次）`);
      spawnSync('tailscale', ['ping', '--c=2', '--timeout=10s', '--until-direct=false', process.env.TAILSCALE_EXIT_NODE], { stdio: 'inherit' });
      await sleep(3000);
    }
  }
  throw lastError || Error('无法检查实际公网出口');
}

const status = spawnSync('tailscale', ['status','--json'], { encoding: 'utf8' });
if (status.status) throw Error('Tailscale 状态不可读');
const data = JSON.parse(status.stdout);
const peer = Object.values(data.Peer || {}).find(item => item.HostName === process.env.TAILSCALE_EXIT_NODE);
if (!peer?.Online || !peer.ExitNodeOption) throw Error('指定出口没有在线或未获准提供公网出口');
console.log('已核对指定 exit node 在线且获准使用');
spawnSync('tailscale', ['ping', '--c=3', '--timeout=10s', '--until-direct=false', process.env.TAILSCALE_EXIT_NODE], { stdio: 'inherit' });
const result = spawnSync('sudo', ['tailscale','set','--exit-node='+process.env.TAILSCALE_EXIT_NODE,'--exit-node-allow-lan-access=false'], { encoding:'utf8' });
if (result.status) throw Error('无法选择指定出口');
try {
  await sleep(2000);
  await checkMainlandExit();
  await retry('抖音连通检查', async () => {
    curlGet('https://www.douyin.com/', [`User-Agent: ${PROBE_UA}`]);
  });
  console.log('实际大陆出口和抖音连通检查通过');
} finally {
  const reset = spawnSync('sudo', ['tailscale','set','--exit-node='], { encoding:'utf8' });
  if (reset.status) throw Error('无法结束大陆出口阶段');
}
const expectedBotUsername = process.env.TELEGRAM_BOT_USERNAME || 'C0verSnow_DouyinText_bot';
const bot = await fetch(`https://api.telegram.org/bot${process.env.TELEGRAM_BOT_TOKEN}/getMe`, { signal: AbortSignal.timeout(20000) }).then(r=>r.json());
if (!bot.ok || bot.result.username !== expectedBotUsername) throw Error('机器人身份检查失败');
const url = process.env.WEBHOOK_URL || 'https://douyin-transcriber-webhook.f1515xcn.workers.dev/telegram';
const adminId = Number((process.env.TELEGRAM_ALLOWED_USER_IDS || '').split(',').map(s=>s.trim()).find(Boolean) || '5909140623');
const denied = await fetch(url, { method: 'POST', headers: { 'X-Telegram-Bot-Api-Secret-Token': 'invalid' }, body: '{}' });
if (denied.status !== 403) throw Error('线上 webhook 未拒绝错误的 secret');
const allowed = await fetch(url, { method:'POST', headers:{'Content-Type':'application/json','X-Telegram-Bot-Api-Secret-Token':process.env.TELEGRAM_WEBHOOK_SECRET},body:JSON.stringify({update_id:Date.now(),message:{from:{id:adminId},chat:{id:adminId,type:'private'},text:'/start'}}) });
if (!allowed.ok) throw Error('线上 webhook 授权检查失败');
console.log('线上 Worker 授权入口和 Telegram 机器人身份检查通过');
