/**
 * Observe Douyin login inside the Docker Chromium container, verify no captcha/risk gate,
 * archive browser.ini + user-data, encrypt with age X25519, and upload to private Cloudflare R2.
 *
 * 参考 C0verSnow/LearnWords (https://github.com/C0verSnow/LearnWords/blob/main/scripts/docker_session.py)、
 * C0verSnow/TGMusic (https://github.com/C0verSnow/TGMusic/blob/main/scripts/docker_session.py)
 * 与 FiloSottile/age (https://github.com/FiloSottile/age) 实现零 Python、100% 兼容 Rust age 恢复链路。
 */
import { spawn, spawnSync } from 'node:child_process';
import { createHash, createHmac, randomUUID } from 'node:crypto';
import fs from 'node:fs';
import http from 'node:http';
import https from 'node:https';
import path from 'node:path';
import { setTimeout as sleep } from 'node:timers/promises';
import { pathToFileURL } from 'node:url';

export const AGE_VERSION = 'v1.4.0';
export const AGE_RELEASES = {
  amd64: {
    url: `https://github.com/FiloSottile/age/releases/download/${AGE_VERSION}/age-${AGE_VERSION}-linux-amd64.tar.gz`,
    sha256: '63d2f666efd5456eff86c956449ecb322f2b6eb6c5a5af4714ebb318650867cd',
  },
  arm64: {
    url: `https://github.com/FiloSottile/age/releases/download/${AGE_VERSION}/age-${AGE_VERSION}-linux-arm64.tar.gz`,
    sha256: '2d6f8a8c3eb30f365103993601a71fce71e57eeccf6a4c43c42192f899eab436',
  },
};

export const SKIP_DIR_NAMES = new Set([
  'Code Cache',
  'GPUCache',
  'ShaderCache',
  'GrShaderCache',
  'GraphiteDawnCache',
  'DawnGraphiteCache',
  'DawnWebGPUCache',
  'component_crx_cache',
  'optimization_guide_model_store',
  'WasmTtsEngine',
  'OnDeviceHeadSuggestModel',
  'Crash Reports',
  'BrowserMetrics',
  'Safe Browsing',
]);

const VERIFY_MARKERS = [
  'verify_center',
  'verify_page',
  'verifycenter',
  'slide_verify',
  'captcha',
  '安全验证',
  '滑块验证',
  '请完成验证',
  '请完成下列验证',
  '拖动滑块',
];

const EMPTY_SHA256 = 'e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855';

export function hasVerifyMarker(text) {
  const lower = String(text || '').toLowerCase();
  return VERIFY_MARKERS.some((marker) => lower.includes(marker));
}

export function isDouyinVideoPath(pathname) {
  const normalized = String(pathname || '').replace(/\/+$/, '');
  const match = normalized.match(/^\/(?:video|note)\/(\d+)$/);
  return Boolean(match);
}

export function classifyDouyinState({ authPayload, pageDiagnostics } = {}) {
  const diag = pageDiagnostics || {};
  const safeUrl = `${diag.origin || ''}${diag.pathname || ''}`;
  const title = String(diag.title || '');
  const snippet = String(diag.snippet || '');
  const captcha = Boolean(
    diag.hasCaptchaDom ||
      hasVerifyMarker(safeUrl) ||
      hasVerifyMarker(title) ||
      title.includes('验证码') ||
      hasVerifyMarker(snippet),
  );
  if (captcha) {
    return 'CAPTCHA_REQUIRED';
  }
  const uid = authPayload?.user?.uid;
  if (authPayload?.status_code === 0 && typeof uid === 'string' && uid.length > 0 && uid !== '0') {
    return 'VALID';
  }
  if (typeof authPayload?.status_code === 'number' && authPayload.status_code !== 0) {
    return 'EXPIRED';
  }
  return 'UNKNOWN';
}

export function isVerifyVideoReady(snapshot) {
  if (!snapshot) return false;
  if (classifyDouyinState({ authPayload: snapshot.authPayload, pageDiagnostics: snapshot.pageDiagnostics }) !== 'VALID') {
    return false;
  }
  const pathname = snapshot.pageDiagnostics?.pathname || '';
  if (!isDouyinVideoPath(pathname)) {
    return false;
  }
  return Boolean(snapshot.hasEmbeddedVideo || snapshot.hasPlayerVideo);
}

export function loadR2Config(env = process.env) {
  const requiredKeys = [
    'R2_ENDPOINT',
    'R2_BUCKET',
    'R2_ACCESS_KEY_ID',
    'R2_SECRET_ACCESS_KEY',
    'PROFILE_ENCRYPTION_KEY',
  ];
  for (const key of requiredKeys) {
    if (!env[key] || !String(env[key]).trim()) {
      throw new Error(`缺少配置 ${key}`);
    }
  }
  let endpointUrl;
  try {
    endpointUrl = new URL(env.R2_ENDPOINT.trim());
  } catch {
    throw new Error('R2_ENDPOINT 不是有效地址');
  }
  const allowLocalHttp = env.DOUYIN_ALLOW_LOCAL_HTTP === '1';
  const isLocalHost = endpointUrl.hostname === '127.0.0.1' || endpointUrl.hostname === 'localhost';
  if (endpointUrl.protocol !== 'https:' && !(allowLocalHttp && isLocalHost && endpointUrl.protocol === 'http:')) {
    throw new Error('R2_ENDPOINT 必须使用 HTTPS');
  }
  const prefix = String(env.R2_PROFILE_PREFIX || 'profiles/douyin')
    .trim()
    .replace(/^\/+|\/+$/g, '');
  if (!prefix) {
    throw new Error('R2_PROFILE_PREFIX 不能为空');
  }
  const encryptionKey = env.PROFILE_ENCRYPTION_KEY.trim();
  if (!encryptionKey.startsWith('AGE-SECRET-KEY-1')) {
    throw new Error('PROFILE_ENCRYPTION_KEY 必须是 age X25519 私钥（AGE-SECRET-KEY- 开头）');
  }
  return {
    endpoint: endpointUrl,
    bucket: env.R2_BUCKET.trim(),
    accessKeyId: env.R2_ACCESS_KEY_ID.trim(),
    secretAccessKey: env.R2_SECRET_ACCESS_KEY.trim(),
    prefix,
    encryptionKey,
  };
}

function encodeRfc3986(segment) {
  return encodeURIComponent(segment).replace(/[!'()*]/g, (ch) =>
    `%${ch.charCodeAt(0).toString(16).toUpperCase()}`,
  );
}

function sha256Hex(data) {
  return createHash('sha256').update(data).digest('hex');
}

function hmac(key, data) {
  return createHmac('sha256', key).update(data).digest();
}

export async function sha256File(filePath) {
  return new Promise((resolve, reject) => {
    const hash = createHash('sha256');
    const stream = fs.createReadStream(filePath);
    stream.on('data', (chunk) => hash.update(chunk));
    stream.on('error', reject);
    stream.on('end', () => resolve(hash.digest('hex')));
  });
}

export function signR2Request({
  method,
  endpoint,
  bucket,
  key = '',
  accessKeyId,
  secretAccessKey,
  payloadHash = EMPTY_SHA256,
  now = new Date(),
  region = 'auto',
}) {
  const endpointUrl = endpoint instanceof URL ? endpoint : new URL(endpoint);
  const baseSegments = endpointUrl.pathname.split('/').filter(Boolean);
  const keySegments = key ? key.split('/').filter(Boolean) : [];
  const canonicalUri = `/${[...baseSegments, bucket, ...keySegments].map(encodeRfc3986).join('/')}`;
  const amzDate = now.toISOString().replace(/[:-]|\.\d{3}/g, '');
  const dateStamp = amzDate.slice(0, 8);
  const host = endpointUrl.host;
  const canonicalHeaders =
    `host:${host}\n` +
    `x-amz-content-sha256:${payloadHash}\n` +
    `x-amz-date:${amzDate}\n`;
  const signedHeaders = 'host;x-amz-content-sha256;x-amz-date';
  const canonicalRequest = [
    method.toUpperCase(),
    canonicalUri,
    '',
    canonicalHeaders,
    signedHeaders,
    payloadHash,
  ].join('\n');
  const credentialScope = `${dateStamp}/${region}/s3/aws4_request`;
  const stringToSign = [
    'AWS4-HMAC-SHA256',
    amzDate,
    credentialScope,
    sha256Hex(canonicalRequest),
  ].join('\n');
  const kDate = hmac(`AWS4${secretAccessKey}`, dateStamp);
  const kRegion = hmac(kDate, region);
  const kService = hmac(kRegion, 's3');
  const kSigning = hmac(kService, 'aws4_request');
  const signature = createHmac('sha256', kSigning).update(stringToSign).digest('hex');
  return {
    url: new URL(canonicalUri, endpointUrl.origin),
    headers: {
      Host: host,
      'x-amz-content-sha256': payloadHash,
      'x-amz-date': amzDate,
      Authorization: `AWS4-HMAC-SHA256 Credential=${accessKeyId}/${credentialScope}, SignedHeaders=${signedHeaders}, Signature=${signature}`,
    },
  };
}

export async function r2Request({
  method,
  config,
  key = '',
  bodyBuffer = null,
  bodyPath = null,
  contentType = null,
  timeoutMs = 120_000,
  attempts = 3,
}) {
  let payloadHash = EMPTY_SHA256;
  let contentLength = 0;
  if (bodyPath) {
    payloadHash = await sha256File(bodyPath);
    contentLength = fs.statSync(bodyPath).size;
  } else if (bodyBuffer) {
    payloadHash = sha256Hex(bodyBuffer);
    contentLength = bodyBuffer.length;
  }
  let lastError;
  for (let attempt = 1; attempt <= attempts; attempt += 1) {
    try {
      const signed = signR2Request({
        method,
        endpoint: config.endpoint,
        bucket: config.bucket,
        key,
        accessKeyId: config.accessKeyId,
        secretAccessKey: config.secretAccessKey,
        payloadHash,
      });
      const headers = { ...signed.headers };
      if (method !== 'HEAD' && method !== 'GET') {
        headers['Content-Length'] = String(contentLength);
      }
      if (contentType) {
        headers['Content-Type'] = contentType;
      }
      const response = await sendHttpRequest(signed.url, {
        method,
        headers,
        bodyBuffer,
        bodyPath,
        timeoutMs,
      });
      if (response.statusCode >= 200 && response.statusCode < 300) {
        return response;
      }
      const statusError = new Error(`R2 请求失败（HTTP ${response.statusCode}）`);
      if (response.statusCode >= 500 || response.statusCode === 429) {
        lastError = statusError;
      } else {
        throw statusError;
      }
    } catch (error) {
      lastError = error;
      if (String(error?.message || '').includes('HTTP 4')) {
        throw error;
      }
    }
    if (attempt < attempts) {
      await sleep(2000 * attempt);
    }
  }
  throw lastError || new Error('R2 请求失败');
}

function sendHttpRequest(url, { method, headers, bodyBuffer, bodyPath, timeoutMs }) {
  return new Promise((resolve, reject) => {
    const transport = url.protocol === 'http:' ? http : https;
    const req = transport.request(
      url,
      { method, headers, timeout: timeoutMs },
      (res) => {
        const chunks = [];
        res.on('data', (chunk) => chunks.push(chunk));
        res.on('error', reject);
        res.on('end', () => {
          resolve({
            statusCode: res.statusCode || 0,
            headers: res.headers,
            body: Buffer.concat(chunks),
          });
        });
      },
    );
    req.on('timeout', () => {
      req.destroy(new Error('R2 请求超时'));
    });
    req.on('error', reject);
    if (bodyPath) {
      const stream = fs.createReadStream(bodyPath);
      stream.on('error', (error) => req.destroy(error));
      stream.pipe(req);
    } else if (bodyBuffer && bodyBuffer.length > 0) {
      req.end(bodyBuffer);
    } else {
      req.end();
    }
  });
}

function resolveAgeGoArch(nodeArch = process.arch) {
  if (nodeArch === 'x64') return 'amd64';
  if (nodeArch === 'arm64') return 'arm64';
  throw new Error(`不支持的容器架构：${nodeArch}`);
}

export async function ensureAgeBinaries(binDir, env = process.env) {
  if (env.DOUYIN_AGE_BIN && env.DOUYIN_AGE_KEYGEN_BIN) {
    return { ageBin: env.DOUYIN_AGE_BIN, ageKeygenBin: env.DOUYIN_AGE_KEYGEN_BIN };
  }
  if (process.platform !== 'linux') {
    const whichAge = spawnSync('which', ['age'], { encoding: 'utf8' });
    const whichKeygen = spawnSync('which', ['age-keygen'], { encoding: 'utf8' });
    if (whichAge.status === 0 && whichKeygen.status === 0) {
      return { ageBin: whichAge.stdout.trim(), ageKeygenBin: whichKeygen.stdout.trim() };
    }
    throw new Error('非 Linux 环境请通过 Docker 运行或安装 age / age-keygen');
  }
  const goArch = resolveAgeGoArch();
  const spec = AGE_RELEASES[goArch];
  const ageBin = path.join(binDir, 'age');
  const ageKeygenBin = path.join(binDir, 'age-keygen');
  const stampFile = path.join(binDir, '.age-stamp');
  const expectedStamp = `${AGE_VERSION}-${goArch}-${spec.sha256}`;
  if (
    fs.existsSync(ageBin) &&
    fs.existsSync(ageKeygenBin) &&
    fs.existsSync(stampFile) &&
    fs.readFileSync(stampFile, 'utf8').trim() === expectedStamp
  ) {
    return { ageBin, ageKeygenBin };
  }
  fs.mkdirSync(binDir, { recursive: true, mode: 0o700 });
  const archivePath = path.join(binDir, `age-${AGE_VERSION}-${goArch}.tar.gz`);
  let downloaded = false;
  let lastError;
  for (let attempt = 1; attempt <= 3; attempt += 1) {
    try {
      const response = await fetch(spec.url, { signal: AbortSignal.timeout(60_000) });
      if (!response.ok) {
        throw new Error(`下载 age 失败（HTTP ${response.status}）`);
      }
      const bytes = Buffer.from(await response.arrayBuffer());
      fs.writeFileSync(archivePath, bytes, { mode: 0o600 });
      downloaded = true;
      break;
    } catch (error) {
      lastError = error;
      if (attempt < 3) await sleep(2000);
    }
  }
  if (!downloaded) {
    throw new Error(`无法下载固定版本 age 二进制：${lastError?.message || '网络异常'}`);
  }
  try {
    const actualSha = await sha256File(archivePath);
    if (actualSha !== spec.sha256) {
      throw new Error('age 压缩包 SHA-256 校验不匹配，拒绝执行');
    }
    const extract = spawnSync(
      'tar',
      ['-xzf', archivePath, '-C', binDir, '--strip-components=1', 'age/age', 'age/age-keygen'],
      { encoding: 'utf8' },
    );
    if (extract.status !== 0) {
      throw new Error(`解压 age 二进制失败：${(extract.stderr || '').trim()}`);
    }
    fs.chmodSync(ageBin, 0o755);
    fs.chmodSync(ageKeygenBin, 0o755);
    fs.writeFileSync(stampFile, expectedStamp, { mode: 0o600 });
  } finally {
    fs.rmSync(archivePath, { force: true });
  }
  return { ageBin, ageKeygenBin };
}

export function deriveAgeRecipient(secretKey, ageKeygenBin) {
  const trimmed = String(secretKey || '').trim();
  if (!trimmed.startsWith('AGE-SECRET-KEY-1')) {
    throw new Error('PROFILE_ENCRYPTION_KEY 必须是 age X25519 私钥（AGE-SECRET-KEY- 开头）');
  }
  const result = spawnSync(ageKeygenBin, ['-y'], {
    input: `${trimmed}\n`,
    encoding: 'utf8',
    timeout: 15_000,
  });
  if (result.status !== 0 || result.error) {
    throw new Error('PROFILE_ENCRYPTION_KEY 格式无效，无法派生 age 公钥');
  }
  const recipient = (result.stdout || '').trim();
  if (!recipient.startsWith('age1')) {
    throw new Error('age 公钥派生结果异常');
  }
  return recipient;
}

export function stageProfileDirectory({ profileDir, iniPath, stagingDir, browserVersion = null }) {
  if (!fs.existsSync(profileDir) || !fs.statSync(profileDir).isDirectory()) {
    throw new Error('未找到容器 Chromium 用户目录，无法归档。');
  }
  if (!fs.existsSync(iniPath) || !fs.statSync(iniPath).isFile()) {
    throw new Error('未找到浏览器 ini 配置文件，无法归档。');
  }
  fs.mkdirSync(stagingDir, { recursive: true, mode: 0o700 });
  fs.copyFileSync(iniPath, path.join(stagingDir, 'browser.ini'));
  fs.chmodSync(path.join(stagingDir, 'browser.ini'), 0o600);
  const validPayload = browserVersion
    ? { state: 'VALID', browser_version: browserVersion }
    : { state: 'VALID' };
  fs.writeFileSync(path.join(stagingDir, 'login-valid.json'), JSON.stringify(validPayload), { mode: 0o600 });
  const targetUserData = path.join(stagingDir, 'user-data');
  fs.mkdirSync(targetUserData, { recursive: true, mode: 0o700 });
  let fileCount = 2;

  function walk(srcDir, dstDir) {
    for (const entry of fs.readdirSync(srcDir, { withFileTypes: true })) {
      if (entry.name.startsWith('Singleton')) {
        continue;
      }
      const srcPath = path.join(srcDir, entry.name);
      const dstPath = path.join(dstDir, entry.name);
      if (entry.isDirectory()) {
        if (SKIP_DIR_NAMES.has(entry.name)) {
          continue;
        }
        fs.mkdirSync(dstPath, { recursive: true });
        walk(srcPath, dstPath);
      } else if (entry.isFile()) {
        try {
          fs.linkSync(srcPath, dstPath);
        } catch {
          fs.copyFileSync(srcPath, dstPath);
        }
        fileCount += 1;
      }
    }
  }

  walk(profileDir, targetUserData);
  return fileCount;
}

export async function packAndEncryptProfile({
  profileDir,
  iniPath,
  outputPath,
  recipient,
  ageBin,
  workDir,
  browserVersion = null,
}) {
  const stagingDir = path.join(workDir, `.staging-${randomUUID()}`);
  const tempOutput = `${outputPath}.${randomUUID()}.tmp`;
  try {
    const fileCount = stageProfileDirectory({ profileDir, iniPath, stagingDir, browserVersion });
    await new Promise((resolve, reject) => {
      const tarProc = spawn('tar', ['-C', stagingDir, '-czf', '-', 'browser.ini', 'login-valid.json', 'user-data'], {
        stdio: ['ignore', 'pipe', 'pipe'],
      });
      const ageProc = spawn(ageBin, ['-r', recipient, '-o', tempOutput], {
        stdio: ['pipe', 'ignore', 'pipe'],
      });
      let tarErr = '';
      let ageErr = '';
      tarProc.stderr.on('data', (chunk) => {
        tarErr += chunk.toString();
      });
      ageProc.stderr.on('data', (chunk) => {
        ageErr += chunk.toString();
      });
      tarProc.stdout.pipe(ageProc.stdin);
      let tarExit = null;
      let ageExit = null;
      let settled = false;
      const fail = (error) => {
        if (settled) return;
        settled = true;
        tarProc.kill();
        ageProc.kill();
        reject(error);
      };
      const maybeDone = () => {
        if (settled || tarExit === null || ageExit === null) return;
        if (tarExit !== 0) {
          fail(new Error(`打包用户目录失败（tar 退出码 ${tarExit}）：${tarErr.trim()}`));
          return;
        }
        if (ageExit !== 0) {
          fail(new Error(`age 加密失败（退出码 ${ageExit}）：${ageErr.trim()}`));
          return;
        }
        settled = true;
        resolve();
      };
      tarProc.on('error', (error) => fail(new Error(`tar 执行失败：${error.message}`)));
      ageProc.on('error', (error) => fail(new Error(`age 执行失败：${error.message}`)));
      ageProc.stdin.on('error', (error) => {
        if (error.code !== 'EPIPE') fail(error);
      });
      tarProc.on('close', (code) => {
        tarExit = code;
        maybeDone();
      });
      ageProc.on('close', (code) => {
        ageExit = code;
        maybeDone();
      });
    });
    const size = fs.statSync(tempOutput).size;
    if (size === 0) {
      throw new Error('加密档案为空，停止上传');
    }
    fs.chmodSync(tempOutput, 0o600);
    fs.renameSync(tempOutput, outputPath);
    return { files: fileCount, bytes: size };
  } finally {
    fs.rmSync(stagingDir, { recursive: true, force: true });
    fs.rmSync(tempOutput, { force: true });
  }
}

export async function runPrepare({ stateDir = '/state', env = process.env } = {}) {
  const config = loadR2Config(env);
  const { ageKeygenBin } = await ensureAgeBinaries(path.join(stateDir, 'bin'), env);
  deriveAgeRecipient(config.encryptionKey, ageKeygenBin);
  await r2Request({ method: 'HEAD', config, timeoutMs: 30_000 });
  fs.rmSync(path.join(stateDir, 'login-ready.json'), { force: true });
  fs.rmSync(path.join(stateDir, 'upload-result.json'), { force: true });
  fs.writeFileSync(path.join(stateDir, 'preflight.json'), JSON.stringify({ ok: true }), { mode: 0o600 });
  console.log('R2 存储连接和 age 加密密钥已检查；开始人工登录。');
}

export async function runUpload({
  stateDir = '/state',
  profileDir = '/state/browser-config/.config/chromium',
  iniPath = '/input/browser.ini',
  env = process.env,
} = {}) {
  const readyPath = path.join(stateDir, 'login-ready.json');
  if (!fs.existsSync(readyPath)) {
    throw new Error('尚未确认有效登录，拒绝上传；请先完成浏览器登录。');
  }
  const ready = JSON.parse(fs.readFileSync(readyPath, 'utf8'));
  if (ready?.state !== 'VALID') {
    throw new Error('登录状态无效，拒绝上传；保留原有 R2 备份。');
  }
  const config = loadR2Config(env);
  const { ageBin, ageKeygenBin } = await ensureAgeBinaries(path.join(stateDir, 'bin'), env);
  const recipient = deriveAgeRecipient(config.encryptionKey, ageKeygenBin);
  const encryptedCopy = path.join(stateDir, 'douyin-profile.latest.age');
  const { files, bytes } = await packAndEncryptProfile({
    profileDir,
    iniPath,
    outputPath: encryptedCopy,
    recipient,
    ageBin,
    workDir: stateDir,
    browserVersion: ready.browser_version || null,
  });
  const object = `${config.prefix}/${randomUUID()}.tar.gz.age`;
  await r2Request({
    method: 'PUT',
    config,
    key: object,
    bodyPath: encryptedCopy,
    contentType: 'application/octet-stream',
    timeoutMs: 600_000,
  });
  const latestKey = `${config.prefix}/latest.json`;
  const pointer = Buffer.from(JSON.stringify({ schema: 1, object }), 'utf8');
  await r2Request({
    method: 'PUT',
    config,
    key: latestKey,
    bodyBuffer: pointer,
    contentType: 'application/json',
    timeoutMs: 60_000,
  });
  const result = {
    object: `${config.bucket}/${object}`,
    objectKey: object,
    latestKey: `${config.bucket}/${latestKey}`,
    files,
    bytes,
    browserVersion: ready.browser_version || null,
  };
  fs.writeFileSync(path.join(stateDir, 'upload-result.json'), JSON.stringify(result, null, 2), { mode: 0o600 });
  return result;
}

class CdpClient {
  constructor(ws) {
    this.ws = ws;
    this.nextId = 0;
    this.pending = new Map();
    this.closed = false;
    ws.addEventListener('message', (event) => {
      let message;
      try {
        message = JSON.parse(String(event.data));
      } catch {
        return;
      }
      if (message.id && this.pending.has(message.id)) {
        const { resolve, reject, timer } = this.pending.get(message.id);
        this.pending.delete(message.id);
        clearTimeout(timer);
        if (message.error) {
          reject(new Error(message.error.message || 'CDP 命令失败'));
        } else {
          resolve(message.result);
        }
      }
    });
    ws.addEventListener('close', () => {
      this.closed = true;
      for (const { reject, timer } of this.pending.values()) {
        clearTimeout(timer);
        reject(new Error('浏览器 CDP 连接已关闭'));
      }
      this.pending.clear();
    });
  }

  static async connect(wsUrl, timeoutMs = 15_000) {
    return new Promise((resolve, reject) => {
      const ws = new WebSocket(wsUrl);
      const timer = setTimeout(() => {
        ws.close();
        reject(new Error('连接 Chromium CDP 超时'));
      }, timeoutMs);
      ws.addEventListener('open', () => {
        clearTimeout(timer);
        resolve(new CdpClient(ws));
      });
      ws.addEventListener('error', () => {
        clearTimeout(timer);
        reject(new Error('无法连接 Chromium CDP'));
      });
    });
  }

  call(method, params = {}, timeoutMs = 30_000) {
    if (this.closed) {
      return Promise.reject(new Error('浏览器 CDP 连接已关闭'));
    }
    this.nextId += 1;
    const id = this.nextId;
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        this.pending.delete(id);
        reject(new Error(`浏览器操作超时：${method}`));
      }, timeoutMs);
      this.pending.set(id, { resolve, reject, timer });
      this.ws.send(JSON.stringify({ id, method, params }));
    });
  }

  close() {
    this.closed = true;
    try {
      this.ws.close();
    } catch {}
  }
}

async function connectBrowser(timeoutSec = 90, cdpBase = 'http://127.0.0.1:9222') {
  const deadline = Date.now() + timeoutSec * 1000;
  let browserVersion = null;
  while (Date.now() < deadline) {
    try {
      const versionResp = await fetch(`${cdpBase}/json/version`, { signal: AbortSignal.timeout(2000) });
      if (versionResp.ok) {
        const versionJson = await versionResp.json();
        browserVersion = versionJson.Browser || null;
        const listResp = await fetch(`${cdpBase}/json/list`, { signal: AbortSignal.timeout(2000) });
        if (listResp.ok) {
          const pages = await listResp.json();
          const candidates = pages.filter(
            (page) => page.type === 'page' && typeof page.webSocketDebuggerUrl === 'string',
          );
          const target =
            candidates.find((page) => String(page.url || '').includes('douyin.com')) ||
            candidates.find((page) => !String(page.url || '').startsWith('devtools://')) ||
            candidates[0];
          if (target) {
            const cdp = await CdpClient.connect(target.webSocketDebuggerUrl);
            return { cdp, version: browserVersion };
          }
        }
      }
    } catch {}
    await sleep(1000);
  }
  throw new Error('Chromium 调试连接未就绪；未上传任何档案。');
}

async function evaluateDouyinSnapshot(cdp) {
  const expression = `(async () => {
    const text = (document.body && document.body.innerText ? document.body.innerText.slice(0, 2000) : '');
    const isVisible = (el) => {
      if (!el) return false;
      const style = window.getComputedStyle(el);
      if (!style || style.display === 'none' || style.visibility === 'hidden' || style.opacity === '0') return false;
      const rect = el.getBoundingClientRect();
      return rect.width > 10 && rect.height > 10;
    };
    const hasCaptchaDom = [...document.querySelectorAll(
      '#captcha_container, .captcha_verify_container, iframe[src*="verify"], iframe[src*="captcha"]'
    )].some((el) => {
      const id = String(el.id || '').toLowerCase();
      const src = String(el.getAttribute('src') || '').toLowerCase();
      if (id.includes('nocaptcha') || src.includes('nocaptcha')) return false;
      return isVisible(el);
    });
    const pageDiagnostics = {
      origin: location.origin || '',
      pathname: location.pathname || '',
      readyState: document.readyState || '',
      title: (document.title || '').slice(0, 120),
      snippet: text,
      hasCaptchaDom,
    };
    let authPayload = null;
    if (/(^|\\.)douyin\\.com$/i.test(location.hostname || '')) {
      try {
        const resp = await fetch('/aweme/v1/web/user/profile/self/?device_platform=webapp&aid=6383', {
          credentials: 'include',
          signal: AbortSignal.timeout(15000),
        });
        authPayload = await resp.json();
      } catch {
        authPayload = null;
      }
    }
    const hasVideoNode = (node) => {
      if (!node || typeof node !== 'object') return false;
      if (node.video && (node.video.play_addr || node.video.playAddr)) return true;
      if (Array.isArray(node)) return node.some(hasVideoNode);
      return Object.values(node).some(hasVideoNode);
    };
    let hasEmbeddedVideo = false;
    try {
      if (window._ROUTER_DATA && hasVideoNode(window._ROUTER_DATA)) hasEmbeddedVideo = true;
      const render = document.getElementById('RENDER_DATA');
      if (!hasEmbeddedVideo && render && render.textContent) {
        hasEmbeddedVideo = hasVideoNode(JSON.parse(decodeURIComponent(render.textContent.trim())));
      }
    } catch {}
    const hasPlayerVideo = [...document.querySelectorAll('video')].some(
      (v) => Boolean(v.currentSrc || v.src || v.querySelector('source[src]')),
    );
    return {
      url: location.href || '',
      pageDiagnostics,
      authPayload,
      hasEmbeddedVideo,
      hasPlayerVideo,
    };
  })()`;
  const result = await cdp.call(
    'Runtime.evaluate',
    { expression, awaitPromise: true, returnByValue: true },
    25_000,
  );
  return result?.result?.value || null;
}

export async function runProbe({ cdpBase = 'http://127.0.0.1:9222', guiUrl = 'http://127.0.0.1:3000/' } = {}) {
  const { cdp, version } = await connectBrowser(90, cdpBase);
  try {
    const deadline = Date.now() + 30_000;
    let guiReady = false;
    let lastStatus = 0;
    while (Date.now() < deadline) {
      try {
        const guiResp = await fetch(guiUrl, { signal: AbortSignal.timeout(3000) });
        lastStatus = guiResp.status;
        if (guiResp.status === 200) {
          guiReady = true;
          break;
        }
      } catch {}
      await sleep(1000);
    }
    if (!guiReady) {
      throw new Error(`Docker 浏览器界面不可用（HTTP ${lastStatus || 'timeout'}）`);
    }
    const uaResult = await cdp.call('Runtime.evaluate', {
      expression: 'navigator.userAgent',
      returnByValue: true,
    });
    const ua = String(uaResult?.result?.value || '');
    if (ua.includes('HeadlessChrome')) {
      throw new Error('预期为有界面 Chromium，但检测到 HeadlessChrome');
    }
    console.log(`Prebuilt Docker GUI and DevTools attachment verified: ${version || 'chromium'}`);
  } finally {
    cdp.close();
  }
}

export async function runObserve({ stateDir = '/state', env = process.env } = {}) {
  const timeoutSec = Number.parseInt(env.DOUYIN_LOGIN_TIMEOUT || '1800', 10);
  const verifyUrl = String(env.DOUYIN_VERIFY_URL || '').trim();
  const deadline = Date.now() + timeoutSec * 1000;
  let { cdp, version } = await connectBrowser(90);
  let previous = null;
  let verifyNavigated = false;
  let lastVerifyHint = '';

  try {
    const initial = await evaluateDouyinSnapshot(cdp).catch(() => null);
    if (!String(initial?.url || '').includes('douyin.com')) {
      await cdp.call('Page.navigate', { url: 'https://www.douyin.com/' }, 60_000).catch(() => {});
    }
    while (Date.now() < deadline) {
      if (cdp.closed) {
        ({ cdp, version } = await connectBrowser(30));
      }
      let snapshot;
      try {
        snapshot = await evaluateDouyinSnapshot(cdp);
      } catch {
        await sleep(2000);
        continue;
      }
      const state = classifyDouyinState(snapshot || {});
      if (state !== previous) {
        console.log(`抖音登录状态：${state}`);
        if (state === 'CAPTCHA_REQUIRED') {
          console.log('检测到抖音安全验证/验证码页面，请在浏览器窗口完成验证。');
        }
        previous = state;
      }

      if (state === 'VALID') {
        if (verifyUrl && !verifyNavigated) {
          console.log(`抖音首页登录已确认，正在打开验证链接检查目标视频页：${verifyUrl}`);
          verifyNavigated = true;
          previous = null;
          await cdp.call('Page.navigate', { url: verifyUrl }, 60_000).catch(() => {});
          await sleep(4000);
          continue;
        }
        if (verifyUrl && !isVerifyVideoReady(snapshot)) {
          const hint = `等待目标视频页加载并确认无安全验证（当前路径：${snapshot?.pageDiagnostics?.pathname || '/'}）`;
          if (hint !== lastVerifyHint) {
            console.log(hint);
            lastVerifyHint = hint;
          }
          await sleep(2000);
          continue;
        }
        // 稍等页面写入 Cookie 与 IndexedDB 存储后再二次复检，避免刚跳转就退出。
        await sleep(3000);
        const confirm = await evaluateDouyinSnapshot(cdp).catch(() => null);
        const confirmState = classifyDouyinState(confirm || {});
        if (confirmState === 'VALID' && (!verifyUrl || isVerifyVideoReady(confirm))) {
          const ready = {
            state: 'VALID',
            browser_version: version,
            verified_at: new Date().toISOString(),
            verify_url: verifyUrl || null,
          };
          fs.writeFileSync(path.join(stateDir, 'login-ready.json'), JSON.stringify(ready, null, 2), { mode: 0o600 });
          console.log('抖音登录已验证且无安全验证拦截，正在关闭浏览器容器并自动加密归档。');
          return;
        }
      }
      await sleep(2000);
    }
    throw new Error('等待抖音登录超时；未上传失效或空白档案。');
  } finally {
    cdp.close();
  }
}

async function main() {
  process.umask(0o077);
  const mode = process.argv[2];
  if (!['prepare', 'observe', 'upload', 'probe'].includes(mode)) {
    throw new Error('用法：node scripts/docker-session.mjs <prepare|observe|upload|probe>');
  }
  if (mode === 'prepare') {
    await runPrepare();
  } else if (mode === 'observe') {
    await runObserve();
  } else if (mode === 'upload') {
    await runUpload();
  } else {
    await runProbe();
  }
}

if (process.argv[1] && import.meta.url === pathToFileURL(path.resolve(process.argv[1])).href) {
  main().catch((error) => {
    console.error(error?.message || '操作未完成');
    process.exitCode = 1;
  });
}
