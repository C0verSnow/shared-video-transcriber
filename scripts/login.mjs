/**
 * Launch the prebuilt multi-arch Linux Chromium in Docker, observe Douyin QR login & captcha
 * completion, stop the browser container cleanly, then encrypt with age and upload to private R2.
 *
 * 参考 C0verSnow/LearnWords (https://github.com/C0verSnow/LearnWords/blob/main/scripts/docker_login.py)
 * 与 C0verSnow/TGMusic (https://github.com/C0verSnow/TGMusic/blob/main/scripts/docker_login.py)。
 */
import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import { setTimeout as sleep } from 'node:timers/promises';
import { fileURLToPath, pathToFileURL } from 'node:url';

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const REQUIRED_SECRETS = [
  'R2_ENDPOINT',
  'R2_BUCKET',
  'R2_ACCESS_KEY_ID',
  'R2_SECRET_ACCESS_KEY',
  'PROFILE_ENCRYPTION_KEY',
];
const OPTIONAL_SECRETS = ['R2_PROFILE_PREFIX'];

export function parseArgs(argv = process.argv.slice(2), env = process.env) {
  const options = {
    ini: path.join(ROOT, 'config/browser.ini'),
    stateDir: path.join(ROOT, '.runtime/docker-login'),
    envFile: path.join(ROOT, '.env'),
    port: Number.parseInt(env.DOUYIN_LOGIN_PORT || '3000', 10),
    timeout: Number.parseInt(env.DOUYIN_LOGIN_TIMEOUT || '1800', 10),
    verifyUrl: String(env.DOUYIN_VERIFY_URL || '').trim(),
    uploadOnly: false,
    help: false,
  };
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === '--help' || arg === '-h') {
      options.help = true;
    } else if (arg === '--upload-only' || arg === 'upload') {
      options.uploadOnly = true;
    } else if (arg === '--ini' && argv[i + 1]) {
      options.ini = argv[++i];
    } else if (arg === '--state-dir' && argv[i + 1]) {
      options.stateDir = argv[++i];
    } else if (arg === '--env-file' && argv[i + 1]) {
      options.envFile = argv[++i];
    } else if (arg === '--port' && argv[i + 1]) {
      options.port = Number.parseInt(argv[++i], 10);
    } else if (arg === '--timeout' && argv[i + 1]) {
      options.timeout = Number.parseInt(argv[++i], 10);
    } else if (arg === '--verify-url' && argv[i + 1]) {
      options.verifyUrl = argv[++i].trim();
    } else {
      throw new Error(`不支持的参数：${arg}`);
    }
  }
  return options;
}

export function loadEnvironment(envFile, baseEnv = process.env) {
  const env = { ...baseEnv };
  const target = envFile ? path.resolve(envFile) : path.join(ROOT, '.env');
  if (!fs.existsSync(target) || !fs.statSync(target).isFile()) {
    return env;
  }
  const content = fs.readFileSync(target, 'utf8');
  for (const rawLine of content.split(/\r?\n/)) {
    const line = rawLine.trim();
    if (!line || line.startsWith('#')) continue;
    const eqIndex = line.indexOf('=');
    if (eqIndex <= 0) continue;
    const key = line.slice(0, eqIndex).trim();
    const rawValue = line.slice(eqIndex + 1).trim();
    const value = rawValue.replace(/^(['"])(.*)\1$/, '$2');
    if (!env[key]) {
      env[key] = value;
    }
  }
  return env;
}

export function hasAllRequiredSecrets(env) {
  return REQUIRED_SECRETS.every((key) => Boolean(env[key] && String(env[key]).trim()));
}

function commandExists(name) {
  const res = spawnSync('which', [name], { encoding: 'utf8' });
  return res.status === 0;
}

export function checkDependencies(env) {
  if (!commandExists('docker')) {
    throw new Error('请先安装 Docker（OrbStack 或 Docker Desktop）。');
  }
  const info = spawnSync('docker', ['info'], { stdio: 'ignore', timeout: 20_000 });
  if (info.status !== 0 || info.error) {
    throw new Error('Docker 没有启动，请先打开 OrbStack 或 Docker Desktop。');
  }
  if (!hasAllRequiredSecrets(env) && !commandExists('infisical')) {
    throw new Error('缺少 R2/age 环境变量，且本机未安装 infisical CLI。请安装 infisical 或在 .env 填写完整配置。');
  }
}

export function loadSecrets(env) {
  if (hasAllRequiredSecrets(env)) {
    const direct = {};
    for (const key of [...REQUIRED_SECRETS, ...OPTIONAL_SECRETS]) {
      if (env[key]) direct[key] = env[key];
    }
    return direct;
  }
  const clientId = env.INFISICAL_CLIENT_ID;
  const clientSecret = env.INFISICAL_CLIENT_SECRET;
  if (Boolean(clientId) !== Boolean(clientSecret)) {
    throw new Error('Infisical Client ID 和 Secret 需要同时填写，或使用现有的 CLI 登录。');
  }
  const domain = env.INFISICAL_API_URL || env.INFISICAL_URL || 'https://app.infisical.com';
  const authEnv = { ...env };
  if (clientId) {
    authEnv.INFISICAL_UNIVERSAL_AUTH_CLIENT_ID = clientId;
    authEnv.INFISICAL_UNIVERSAL_AUTH_CLIENT_SECRET = clientSecret;
    const login = spawnSync(
      'infisical',
      ['login', '--method=universal-auth', '--silent', '--plain', `--domain=${domain}`],
      { env: authEnv, encoding: 'utf8', timeout: 40_000 },
    );
    if (login.status !== 0 || !login.stdout?.trim()) {
      throw new Error('Infisical 认证失败，尚未启动浏览器。');
    }
    authEnv.INFISICAL_TOKEN = login.stdout.trim();
  }
  const projectId = env.INFISICAL_PROJECT_ID;
  if (!projectId) {
    throw new Error('请在仓库 .env 填写 INFISICAL_PROJECT_ID。');
  }
  const get = spawnSync(
    'infisical',
    [
      'secrets-manager',
      'secrets',
      'get',
      '--output=json',
      '--silent',
      '--expand=false',
      '--include-imports=false',
      `--domain=${domain}`,
      `--projectId=${projectId}`,
      `--env=${env.INFISICAL_ENVIRONMENT || 'dev'}`,
      `--path=${env.INFISICAL_SECRET_PATH || '/douyin-transcriber'}`,
    ],
    { env: authEnv, encoding: 'utf8', timeout: 40_000 },
  );
  if (get.status !== 0) {
    throw new Error('无法读取 Infisical 配置，请先核对 .env 或运行 infisical login。');
  }
  const rows = JSON.parse(get.stdout || '[]');
  const values = Object.fromEntries(rows.map((row) => [row.secretKey, row.secretValue]));
  const merged = {};
  for (const key of [...REQUIRED_SECRETS, ...OPTIONAL_SECRETS]) {
    const val = env[key] || values[key] || '';
    if (val) merged[key] = val;
  }
  const missing = REQUIRED_SECRETS.filter((key) => !merged[key]);
  if (missing.length > 0) {
    throw new Error(`Infisical 尚缺配置：${missing.join(', ')}。尚未启动浏览器。`);
  }
  return merged;
}

export async function waitForGui(port, timeoutSec = 90) {
  const deadline = Date.now() + timeoutSec * 1000;
  const url = `http://127.0.0.1:${port}/`;
  while (Date.now() < deadline) {
    try {
      const response = await fetch(url, { signal: AbortSignal.timeout(2000) });
      if (response.status === 200) {
        return;
      }
    } catch {}
    await sleep(1000);
  }
  throw new Error(`Docker 浏览器界面 ${url} 未在 ${timeoutSec} 秒内就绪。`);
}

export function validateContainerStopped(stateJson) {
  const data = typeof stateJson === 'string' ? JSON.parse(stateJson) : stateJson;
  if (data.Running || data.ExitCode === 137) {
    throw new Error('浏览器未正常关闭，停止归档；保留原有 R2 备份。');
  }
}

export function stopBrowser(composeArgs, env, runner = spawnSync) {
  const stop = runner(composeArgs[0], [...composeArgs.slice(1), 'stop', 'browser'], {
    env,
    cwd: ROOT,
    stdio: 'inherit',
  });
  if (stop.status !== 0 || stop.error) {
    throw new Error('停止浏览器容器失败，停止归档；保留原有 R2 备份。');
  }
  const ps = runner(composeArgs[0], [...composeArgs.slice(1), 'ps', '--all', '--quiet', 'browser'], {
    env,
    cwd: ROOT,
    encoding: 'utf8',
  });
  if (ps.status !== 0 || ps.error) {
    throw new Error('无法检查浏览器容器退出状态，停止归档；保留原有 R2 备份。');
  }
  for (const containerId of String(ps.stdout || '')
    .split(/\r?\n/)
    .map((line) => line.trim())
    .filter(Boolean)) {
    const inspect = runner('docker', ['inspect', '--format', '{{json .State}}', containerId], {
      env,
      encoding: 'utf8',
    });
    if (inspect.status !== 0 || inspect.error) {
      throw new Error('无法读取浏览器容器退出码，停止归档；保留原有 R2 备份。');
    }
    validateContainerStopped(inspect.stdout);
  }
}

function runCompose(composeArgs, extraArgs, env) {
  const res = spawnSync(composeArgs[0], [...composeArgs.slice(1), ...extraArgs], {
    env,
    cwd: ROOT,
    stdio: 'inherit',
  });
  if (res.status !== 0 || res.error) {
    throw new Error(`Docker Compose 执行失败（${extraArgs.join(' ')}）`);
  }
}

function printUsage() {
  console.log(`用法：bash scripts/docker-login.sh [选项]  或  node scripts/login.mjs [选项]

选项：
  --port <端口>         本机浏览器界面映射端口（默认 3000，仅绑定 127.0.0.1）
  --timeout <秒>        等待扫码和验证超时秒数（默认 1800）
  --verify-url <链接>   首页登录通过后自动打开该抖音视频链接复检无安全验证
  --state-dir <目录>    本机临时状态目录（默认 .runtime/docker-login，权限 0700）
  --ini <文件>          浏览器 ini 配置文件路径（默认 config/browser.ini）
  --env-file <文件>     本地 .env 文件路径（默认 .env）
  --upload-only         重试上传上次已正常关闭的浏览器档案（兼容旧参数 upload）
  -h, --help            显示帮助`);
}

async function main() {
  process.umask(0o077);
  const env = loadEnvironment(
    parseArgs(process.argv.slice(2), process.env).envFile,
    process.env,
  );
  const args = parseArgs(process.argv.slice(2), env);
  if (args.help) {
    printUsage();
    return;
  }
  const iniPath = path.resolve(args.ini);
  if (!fs.existsSync(iniPath) || !fs.statSync(iniPath).isFile()) {
    throw new Error('请提供存在的 browser.ini 文件。');
  }
  if (!Number.isInteger(args.port) || args.port < 1 || args.port > 65535) {
    throw new Error('请提供有效端口（1-65535）。');
  }
  if (!Number.isInteger(args.timeout) || args.timeout <= 0) {
    throw new Error('请提供正数超时秒数。');
  }
  checkDependencies(env);
  const secrets = loadSecrets(env);
  const stateDir = path.resolve(args.stateDir);
  fs.mkdirSync(stateDir, { recursive: true, mode: 0o700 });
  fs.chmodSync(stateDir, 0o700);
  const uid = typeof process.getuid === 'function' ? process.getuid() : 1000;
  const gid = typeof process.getgid === 'function' ? process.getgid() : 1000;
  const runtimeEnv = {
    ...env,
    ...secrets,
    DOUYIN_STATE_DIR: stateDir,
    DOUYIN_INI_PATH: iniPath,
    DOUYIN_UID: String(uid),
    DOUYIN_GID: String(gid),
    DOUYIN_LOGIN_PORT: String(args.port),
    DOUYIN_LOGIN_TIMEOUT: String(args.timeout),
    DOUYIN_VERIFY_URL: args.verifyUrl,
  };
  const composeArgs = [
    'docker',
    'compose',
    '--project-name',
    'douyin-login',
    '--file',
    path.join(ROOT, 'docker-compose.login.yml'),
  ];
  try {
    if (!args.uploadOnly) {
      const browserConfigDir = path.join(stateDir, 'browser-config');
      fs.rmSync(browserConfigDir, { recursive: true, force: true });
      fs.mkdirSync(browserConfigDir, { recursive: true, mode: 0o700 });
      fs.chmodSync(browserConfigDir, 0o700);
      runCompose(composeArgs, ['run', '--rm', '--no-deps', 'uploader', 'prepare'], runtimeEnv);
      runCompose(composeArgs, ['up', '--detach', 'browser'], runtimeEnv);
      await waitForGui(args.port, 90);
      console.log(`请打开 http://127.0.0.1:${args.port} ，直接用抖音 App 扫码登录并完成可能出现的安全验证。`);
      if (args.verifyUrl) {
        console.log(`首页登录通过后会自动打开验证链接 ${args.verifyUrl} 复检是否触发安全验证。`);
      }
      console.log('登录有效后会自动关闭浏览器容器、打包 browser.ini 与完整用户目录，再经 age 加密上传私有 R2。');
      runCompose(composeArgs, ['run', '--rm', '--no-deps', 'observer', 'observe'], runtimeEnv);
    }
    stopBrowser(composeArgs, runtimeEnv);
    runCompose(composeArgs, ['run', '--rm', '--no-deps', 'uploader', 'upload'], runtimeEnv);
    const result = JSON.parse(fs.readFileSync(path.join(stateDir, 'upload-result.json'), 'utf8'));
    console.log(`上传成功：${result.object}（共 ${result.files} 个文件，${result.bytes} 字节）`);
    console.log(`版本指针已更新：${result.latestKey}（旧版本保留，未上传明文）`);
    fs.rmSync(path.join(stateDir, 'browser-config'), { recursive: true, force: true });
    console.log(`本次明文浏览器目录已清理；加密副本保存在 ${path.join(stateDir, 'douyin-profile.latest.age')}`);
  } finally {
    spawnSync(composeArgs[0], [...composeArgs.slice(1), 'down', '--remove-orphans'], {
      env: runtimeEnv,
      cwd: ROOT,
      stdio: 'ignore',
    });
  }
}

if (process.argv[1] && import.meta.url === pathToFileURL(path.resolve(process.argv[1])).href) {
  process.on('SIGINT', () => {
    console.error('已取消；未覆盖 R2 备份。');
    process.exit(130);
  });
  main().catch((error) => {
    console.error(error?.message || '操作未完成；敏感详情已隐藏，可修复后用 --upload-only 重试。');
    process.exitCode = 1;
  });
}
