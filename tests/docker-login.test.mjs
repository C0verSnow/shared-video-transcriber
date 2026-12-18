import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import http from 'node:http';
import os from 'node:os';
import path from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';

import {
  classifyDouyinState,
  ensureAgeBinaries,
  isDouyinVideoPath,
  isVerifyVideoReady,
  loadR2Config,
  runPrepare,
  runUpload,
  signR2Request,
  stageProfileDirectory,
} from '../scripts/docker-session.mjs';
import {
  loadEnvironment,
  parseArgs,
  stopBrowser,
  validateContainerStopped,
} from '../scripts/login.mjs';

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');

test('docker-compose.login.yml uses pinned images and localhost-only bindings', () => {
  const text = fs.readFileSync(path.join(ROOT, 'docker-compose.login.yml'), 'utf8');
  const images = [...text.matchAll(/^\s*image:\s*(.+)$/gm)].map((m) => m[1].trim());
  assert.ok(images.length >= 2, 'expected browser and node images');
  for (const image of images) {
    assert.ok(image.includes('@sha256:'), `image must be pinned by sha256: ${image}`);
  }
  assert.ok(text.includes('ghcr.io/linuxserver/chromium@sha256:'));
  assert.ok(text.includes('node:22-bookworm-slim@sha256:'));
  const ports = [...text.matchAll(/^\s*-\s*"([^"]+)"\s*$/gm)]
    .map((m) => m[1])
    .filter((line) => line.includes(':3000') || line.includes(':9222'));
  assert.equal(ports.length, 1);
  assert.ok(ports[0].startsWith('127.0.0.1:'), `port must bind localhost only: ${ports[0]}`);
  assert.ok(!text.includes(':9222"'), 'CDP port 9222 must not be published to host');
  assert.ok(text.includes('network_mode: service:browser'));
  assert.ok(text.includes('stop_grace_period: 40s'));
  assert.ok(text.includes('--password-store=basic'));
  assert.ok(text.includes('--lang=zh-CN'));
  assert.ok(text.includes('--disable-blink-features=AutomationControlled'));
  assert.ok(text.includes('--force-webrtc-ip-handling-policy=disable_non_proxied_udp'));
  assert.ok(text.includes('https://www.douyin.com/'));

  const sessionSource = fs.readFileSync(path.join(ROOT, 'scripts/docker-session.mjs'), 'utf8');
  assert.ok(sessionSource.includes("includes('nocaptcha')"));
  assert.ok(sessionSource.includes('getComputedStyle'));
});

test('login.mjs parseArgs, loadEnvironment precedence, and stopBrowser guardrails', () => {
  const work = fs.mkdtempSync(path.join(os.tmpdir(), 'svt-env-'));
  try {
    const envFile = path.join(work, '.env');
    fs.writeFileSync(
      envFile,
      [
        '# comment',
        'R2_BUCKET=from-file',
        'DOUYIN_LOGIN_PORT="3123"',
        "INFISICAL_SECRET_PATH='/douyin-transcriber'",
      ].join('\n'),
    );
    const loaded = loadEnvironment(envFile, { R2_BUCKET: 'from-process' });
    assert.equal(loaded.R2_BUCKET, 'from-process');
    assert.equal(loaded.DOUYIN_LOGIN_PORT, '3123');
    assert.equal(loaded.INFISICAL_SECRET_PATH, '/douyin-transcriber');

    const parsed = parseArgs(
      ['--port', '3099', '--timeout', '600', '--verify-url', 'https://v.douyin.com/abc/', '--upload-only'],
      loaded,
    );
    assert.equal(parsed.port, 3099);
    assert.equal(parsed.timeout, 600);
    assert.equal(parsed.verifyUrl, 'https://v.douyin.com/abc/');
    assert.equal(parsed.uploadOnly, true);

    assert.equal(parseArgs(['upload'], loaded).uploadOnly, true);

    validateContainerStopped({ Running: false, ExitCode: 0 });
    assert.throws(() => validateContainerStopped({ Running: false, ExitCode: 137 }), /未正常关闭/);
    assert.throws(() => validateContainerStopped({ Running: true, ExitCode: 0 }), /未正常关闭/);

    const calls = [];
    const okRunner = (cmd, args) => {
      calls.push([cmd, ...args]);
      if (args.includes('ps')) return { status: 0, stdout: 'cid123\n' };
      if (args.includes('inspect')) return { status: 0, stdout: '{"Running":false,"ExitCode":0}' };
      return { status: 0, stdout: '' };
    };
    stopBrowser(['docker', 'compose', '-f', 'docker-compose.login.yml'], {}, okRunner);
    assert.equal(calls.length, 3);

    const killedRunner = (_cmd, args) => {
      if (args.includes('ps')) return { status: 0, stdout: 'cid123\n' };
      if (args.includes('inspect')) return { status: 0, stdout: '{"Running":false,"ExitCode":137}' };
      return { status: 0, stdout: '' };
    };
    assert.throws(
      () => stopBrowser(['docker', 'compose', '-f', 'docker-compose.login.yml'], {}, killedRunner),
      /未正常关闭/,
    );
  } finally {
    fs.rmSync(work, { recursive: true, force: true });
  }
});

test('classifyDouyinState and isVerifyVideoReady distinguish valid login, expiry, and captcha', () => {
  assert.equal(
    classifyDouyinState({
      authPayload: { status_code: 0, user: { uid: '123456' } },
      pageDiagnostics: {
        origin: 'https://www.douyin.com',
        pathname: '/',
        title: '抖音-记录美好生活',
        snippet: '推荐 关注',
        hasCaptchaDom: false,
      },
    }),
    'VALID',
  );
  assert.equal(
    classifyDouyinState({
      authPayload: { status_code: 0, user: { uid: '123456' } },
      pageDiagnostics: {
        origin: 'https://www.douyin.com',
        pathname: '/video/7708739702790459569',
        title: '安全验证',
        snippet: '请完成下列验证',
        hasCaptchaDom: true,
      },
    }),
    'CAPTCHA_REQUIRED',
  );
  assert.equal(
    classifyDouyinState({
      authPayload: { status_code: 0, user: { uid: '123456' } },
      pageDiagnostics: {
        origin: 'https://www.douyin.com',
        pathname: '/verify_center',
        title: '抖音',
        snippet: '',
        hasCaptchaDom: false,
      },
    }),
    'CAPTCHA_REQUIRED',
  );
  assert.equal(
    classifyDouyinState({
      authPayload: { status_code: 8 },
      pageDiagnostics: { origin: 'https://www.douyin.com', pathname: '/', title: '抖音', snippet: '' },
    }),
    'EXPIRED',
  );
  assert.equal(
    classifyDouyinState({
      authPayload: { status_code: 0, user: { uid: '0' } },
      pageDiagnostics: { origin: 'https://www.douyin.com', pathname: '/', title: '抖音', snippet: '' },
    }),
    'UNKNOWN',
  );

  assert.equal(isDouyinVideoPath('/video/7708739702790459569'), true);
  assert.equal(isDouyinVideoPath('/note/7708739702790459569/'), true);
  assert.equal(isDouyinVideoPath('/'), false);

  assert.equal(
    isVerifyVideoReady({
      authPayload: { status_code: 0, user: { uid: '123456' } },
      pageDiagnostics: {
        origin: 'https://www.douyin.com',
        pathname: '/video/7708739702790459569',
        title: '示例视频 - 抖音',
        snippet: '正常视频页面',
        hasCaptchaDom: false,
      },
      hasEmbeddedVideo: false,
      hasPlayerVideo: true,
    }),
    true,
  );
  assert.equal(
    isVerifyVideoReady({
      authPayload: { status_code: 0, user: { uid: '123456' } },
      pageDiagnostics: {
        origin: 'https://www.douyin.com',
        pathname: '/video/7708739702790459569',
        title: '验证码',
        snippet: '拖动滑块完成验证',
        hasCaptchaDom: true,
      },
      hasEmbeddedVideo: true,
      hasPlayerVideo: true,
    }),
    false,
  );
});

test('loadR2Config validation and AWS SigV4 signing', () => {
  assert.throws(
    () =>
      loadR2Config({
        R2_ENDPOINT: 'http://example.r2.cloudflarestorage.com',
        R2_BUCKET: 'b',
        R2_ACCESS_KEY_ID: 'k',
        R2_SECRET_ACCESS_KEY: 's',
        PROFILE_ENCRYPTION_KEY: 'AGE-SECRET-KEY-1TEST',
      }),
    /HTTPS/,
  );
  assert.throws(
    () =>
      loadR2Config({
        R2_ENDPOINT: 'https://example.r2.cloudflarestorage.com',
        R2_BUCKET: 'b',
        R2_ACCESS_KEY_ID: 'k',
        R2_SECRET_ACCESS_KEY: 's',
        PROFILE_ENCRYPTION_KEY: 'not-an-age-key',
      }),
    /AGE-SECRET-KEY/,
  );
  const signed = signR2Request({
    method: 'PUT',
    endpoint: 'https://acct.r2.cloudflarestorage.com',
    bucket: 'douyin-private',
    key: 'profiles/douyin/latest.json',
    accessKeyId: 'AKIAEXAMPLE',
    secretAccessKey: 'SECRETEXAMPLE',
    now: new Date('2026-12-18T03:00:00.000Z'),
  });
  assert.equal(
    signed.url.toString(),
    'https://acct.r2.cloudflarestorage.com/douyin-private/profiles/douyin/latest.json',
  );
  assert.equal(signed.headers['x-amz-date'], '20261218T030000Z');
  assert.match(
    signed.headers.Authorization,
    /^AWS4-HMAC-SHA256 Credential=AKIAEXAMPLE\/20261218\/auto\/s3\/aws4_request, SignedHeaders=host;x-amz-content-sha256;x-amz-date, Signature=[0-9a-f]{64}$/,
  );
});

test('stageProfileDirectory preserves Cache and Cookies while excluding Singleton and GPU caches', () => {
  const work = fs.mkdtempSync(path.join(os.tmpdir(), 'svt-stage-'));
  try {
    const profileDir = path.join(work, 'chromium');
    const iniPath = path.join(work, 'browser.ini');
    const stagingDir = path.join(work, 'staging');
    fs.mkdirSync(path.join(profileDir, 'Default', 'Cache'), { recursive: true });
    fs.mkdirSync(path.join(profileDir, 'Default', 'GPUCache'), { recursive: true });
    fs.mkdirSync(path.join(profileDir, 'Default', 'Code Cache'), { recursive: true });
    fs.mkdirSync(path.join(profileDir, 'optimization_guide_model_store'), { recursive: true });
    fs.writeFileSync(iniPath, '[browser]\nexecutable = chromium\n');
    fs.writeFileSync(path.join(profileDir, 'Local State'), '{"os_crypt":{}}');
    fs.writeFileSync(path.join(profileDir, 'Default', 'Cookies'), 'cookie-db');
    fs.writeFileSync(path.join(profileDir, 'Default', 'Cache', 'entry'), 'cached-item');
    fs.writeFileSync(path.join(profileDir, 'Default', 'GPUCache', 'data'), 'gpu-junk');
    fs.writeFileSync(path.join(profileDir, 'Default', 'Code Cache', 'js'), 'code-junk');
    fs.writeFileSync(path.join(profileDir, 'optimization_guide_model_store', 'model'), 'big-model');
    fs.writeFileSync(path.join(profileDir, 'SingletonLock'), 'lock');
    fs.symlinkSync('missing-target', path.join(profileDir, 'BrokenSymlink'));

    const count = stageProfileDirectory({ profileDir, iniPath, stagingDir });
    assert.equal(count, 5);
    assert.equal(fs.readFileSync(path.join(stagingDir, 'browser.ini'), 'utf8'), '[browser]\nexecutable = chromium\n');
    assert.equal(fs.readFileSync(path.join(stagingDir, 'login-valid.json'), 'utf8'), '{"state":"VALID"}');
    assert.equal(fs.readFileSync(path.join(stagingDir, 'user-data', 'Local State'), 'utf8'), '{"os_crypt":{}}');
    assert.equal(fs.readFileSync(path.join(stagingDir, 'user-data', 'Default', 'Cookies'), 'utf8'), 'cookie-db');
    assert.equal(fs.readFileSync(path.join(stagingDir, 'user-data', 'Default', 'Cache', 'entry'), 'utf8'), 'cached-item');
    assert.equal(fs.existsSync(path.join(stagingDir, 'user-data', 'SingletonLock')), false);
    assert.equal(fs.existsSync(path.join(stagingDir, 'user-data', 'BrokenSymlink')), false);
    assert.equal(fs.existsSync(path.join(stagingDir, 'user-data', 'Default', 'GPUCache')), false);
    assert.equal(fs.existsSync(path.join(stagingDir, 'user-data', 'Default', 'Code Cache')), false);
    assert.equal(fs.existsSync(path.join(stagingDir, 'user-data', 'optimization_guide_model_store')), false);
  } finally {
    fs.rmSync(work, { recursive: true, force: true });
  }
});

test('prepare and upload roundtrip encrypts with age and updates mock R2 latest.json', async (t) => {
  const work = fs.mkdtempSync(path.join(os.tmpdir(), 'svt-r2-'));
  let bins;
  try {
    bins = await ensureAgeBinaries(path.join(work, 'bin'), process.env);
  } catch (error) {
    fs.rmSync(work, { recursive: true, force: true });
    if (process.platform !== 'linux') {
      t.skip(`age binary unavailable on local non-Linux host: ${error.message}`);
      return;
    }
    throw error;
  }

  let keygen = spawnSync(bins.ageKeygenBin, ['-pq=false'], { encoding: 'utf8' });
  if (keygen.status !== 0) {
    keygen = spawnSync(bins.ageKeygenBin, [], { encoding: 'utf8' });
  }
  assert.equal(keygen.status, 0);
  const secretKey = keygen.stdout
    .split(/\r?\n/)
    .find((line) => line.startsWith('AGE-SECRET-KEY-1'));
  assert.ok(secretKey);

  const stored = new Map();
  let forceForbidden = false;
  const server = http.createServer((req, res) => {
    if (forceForbidden) {
      res.writeHead(403);
      res.end('Forbidden');
      return;
    }
    assert.match(String(req.headers.authorization || ''), /^AWS4-HMAC-SHA256 /);
    if (req.method === 'HEAD') {
      res.writeHead(200);
      res.end();
      return;
    }
    if (req.method === 'PUT') {
      const chunks = [];
      req.on('data', (chunk) => chunks.push(chunk));
      req.on('end', () => {
        stored.set(req.url, Buffer.concat(chunks));
        res.writeHead(200);
        res.end();
      });
      return;
    }
    res.writeHead(405);
    res.end();
  });

  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  const { port } = server.address();

  try {
    const stateDir = path.join(work, 'state');
    const profileDir = path.join(stateDir, 'browser-config', '.config', 'chromium');
    const iniPath = path.join(work, 'browser.ini');
    fs.mkdirSync(path.join(profileDir, 'Default', 'Cache'), { recursive: true });
    fs.mkdirSync(path.join(profileDir, 'Default', 'GPUCache'), { recursive: true });
    fs.writeFileSync(iniPath, '[browser]\nexecutable = chromium\n');
    fs.writeFileSync(path.join(profileDir, 'Default', 'Cookies'), 'secret-cookie-value-xyz');
    fs.writeFileSync(path.join(profileDir, 'Default', 'Cache', 'entry'), 'cached-ok');
    fs.writeFileSync(path.join(profileDir, 'Default', 'GPUCache', 'skip'), 'skip-me');
    fs.writeFileSync(path.join(profileDir, 'SingletonLock'), 'lock');

    const env = {
      ...process.env,
      DOUYIN_ALLOW_LOCAL_HTTP: '1',
      DOUYIN_AGE_BIN: bins.ageBin,
      DOUYIN_AGE_KEYGEN_BIN: bins.ageKeygenBin,
      R2_ENDPOINT: `http://127.0.0.1:${port}`,
      R2_BUCKET: 'test-bucket',
      R2_ACCESS_KEY_ID: 'test-access',
      R2_SECRET_ACCESS_KEY: 'test-secret',
      R2_PROFILE_PREFIX: 'profiles/douyin',
      PROFILE_ENCRYPTION_KEY: secretKey,
    };

    await runPrepare({ stateDir, env });
    assert.equal(JSON.parse(fs.readFileSync(path.join(stateDir, 'preflight.json'), 'utf8')).ok, true);

    await assert.rejects(() => runUpload({ stateDir, profileDir, iniPath, env }), /尚未确认有效登录/);

    fs.writeFileSync(path.join(stateDir, 'login-ready.json'), JSON.stringify({ state: 'EXPIRED' }));
    await assert.rejects(() => runUpload({ stateDir, profileDir, iniPath, env }), /登录状态无效/);

    fs.writeFileSync(
      path.join(stateDir, 'login-ready.json'),
      JSON.stringify({ state: 'VALID', browser_version: 'Chrome/156.0' }),
    );
    const result = await runUpload({ stateDir, profileDir, iniPath, env });
    assert.equal(result.latestKey, 'test-bucket/profiles/douyin/latest.json');
    assert.equal(result.files, 4);

    const localCopy = path.join(stateDir, 'douyin-profile.latest.age');
    assert.equal(fs.statSync(localCopy).mode & 0o777, 0o600);

    const latestBytes = stored.get('/test-bucket/profiles/douyin/latest.json');
    assert.ok(latestBytes);
    const pointer = JSON.parse(latestBytes.toString('utf8'));
    assert.equal(pointer.schema, 1);
    assert.ok(pointer.object.startsWith('profiles/douyin/'));
    assert.ok(pointer.object.endsWith('.tar.gz.age'));

    const uploadedCiphertext = stored.get(`/test-bucket/${pointer.object}`);
    assert.ok(uploadedCiphertext && uploadedCiphertext.length > 0);
    assert.equal(uploadedCiphertext.includes(Buffer.from('secret-cookie-value-xyz')), false);

    const keyFile = path.join(work, 'identity.txt');
    fs.writeFileSync(keyFile, `${secretKey}\n`, { mode: 0o600 });
    const cipherFile = path.join(work, 'uploaded.tar.gz.age');
    fs.writeFileSync(cipherFile, uploadedCiphertext);
    const plainTar = path.join(work, 'restored.tar.gz');
    const decrypt = spawnSync(bins.ageBin, ['-d', '-i', keyFile, '-o', plainTar, cipherFile], {
      encoding: 'utf8',
    });
    assert.equal(decrypt.status, 0, decrypt.stderr);
    const list = spawnSync('tar', ['-tzf', plainTar], { encoding: 'utf8' });
    assert.equal(list.status, 0, list.stderr);
    const entries = list.stdout.split(/\r?\n/).filter(Boolean);
    assert.ok(entries.includes('browser.ini'));
    assert.ok(entries.includes('login-valid.json'));
    assert.ok(entries.includes('user-data/Default/Cookies'));
    assert.ok(entries.includes('user-data/Default/Cache/entry'));
    assert.ok(!entries.some((entry) => entry.includes('SingletonLock')));
    assert.ok(!entries.some((entry) => entry.includes('GPUCache')));

    forceForbidden = true;
    await assert.rejects(() => runPrepare({ stateDir, env }), /HTTP 403/);
  } finally {
    server.close();
    fs.rmSync(work, { recursive: true, force: true });
  }
});
