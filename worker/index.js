export default {
  async fetch(request, env) {
    const path = new URL(request.url).pathname;
    if (request.method !== 'POST' || (path !== '/telegram' && path !== '/telegram/authorize')) {
      return new Response('Not found', { status: 404 });
    }
    if (!(await verifySecret(request.headers.get('X-Telegram-Bot-Api-Secret-Token'), env.TELEGRAM_WEBHOOK_SECRET))) {
      return new Response('Forbidden', { status: 403 });
    }
    let payload;
    try { payload = await request.json(); } catch { return new Response('Bad request', { status: 400 }); }
    const admins = parseAdminIds(env.TELEGRAM_ALLOWED_USER_IDS);
    if (path === '/telegram/authorize') {
      const id = typeof payload?.chat_id === 'string' ? payload.chat_id.trim() : '';
      if (!isUserId(id)) return new Response('Bad request', { status: 400 });
      return new Response(null, { status: await isAllowed(env, admins, id) ? 204 : 403 });
    }

    const message = payload?.message;
    const sender = message?.from?.id;
    if (!Number.isSafeInteger(payload?.update_id) || !Number.isSafeInteger(sender) || sender < 1
        || message.chat?.type !== 'private' || message.chat.id !== sender) {
      return new Response('ok');
    }
    const id = String(sender);
    if (!await isAllowed(env, admins, id)) return new Response('ok');

    const text = typeof message.text === 'string' ? message.text : '';
    const [command = '', ...args] = text.trim().split(/\s+/);
    const isAdmin = admins.has(id);
    if (['/allow', '/deny', '/allowlist'].includes(command)) {
      if (isAdmin) await manageAllowlist(env, admins, id, command, args);
      else await notify(env, id, '只有管理员可以管理白名单。');
      return new Response('ok');
    }
    if (/^\/(start|help)(?:@|$)/i.test(command)) {
      const help = '把抖音视频的分享链接发给我，GitHub Actions 会转成文字，并把 TXT、SRT 和时间戳 JSON 发回来。';
      const adminHelp = '\n\n管理员指令\n/allow 用户ID  添加用户\n/deny 用户ID  删除用户\n/allowlist  查看名单';
      await notify(env, id, isAdmin ? help + adminHelp : help);
      return new Response('ok');
    }
    const url = douyinUrl(text);
    if (!url) {
      await notify(env, message.chat.id, '请发送抖音视频分享链接，也可以直接粘贴整段分享文字。');
      return new Response('ok');
    }
    const response = await fetch(`https://api.github.com/repos/${env.GITHUB_REPOSITORY}/actions/workflows/${env.GITHUB_WORKFLOW}/dispatches`, {
      method: 'POST',
      headers: { Authorization: `Bearer ${env.GITHUB_DISPATCH_TOKEN}`, Accept: 'application/vnd.github+json', 'Content-Type': 'application/json', 'User-Agent': 'douyin-transcriber-webhook' },
      body: JSON.stringify({ ref: env.GITHUB_REF, inputs: { url, chat_id: id, request_id: String(payload.update_id) } }),
    });
    if (!response.ok) {
      await notify(env, message.chat.id, 'CI 暂时无法启动，请稍后重发。');
      return new Response('Dispatch failed', { status: 502 });
    }
    await notify(env, message.chat.id, '已交给远端 CI，完成后会在这里发回文字稿。');
    return new Response('ok');
  },
};

async function verifySecret(actual, expected) {
  if (!expected || typeof actual !== 'string' || !actual) return false;
  const encoder = new TextEncoder();
  const [a, b] = await Promise.all([
    crypto.subtle.digest('SHA-256', encoder.encode(actual)),
    crypto.subtle.digest('SHA-256', encoder.encode(expected)),
  ]);
  const viewA = new Uint8Array(a);
  const viewB = new Uint8Array(b);
  let diff = 0;
  for (let i = 0; i < viewA.length; i += 1) {
    diff |= viewA[i] ^ viewB[i];
  }
  return diff === 0;
}

export function parseAdminIds(raw) {
  const ids = new Set();
  for (const part of String(raw || '').split(',')) {
    const trimmed = part.trim();
    if (isUserId(trimmed)) ids.add(trimmed);
  }
  return ids;
}

function isUserId(id) {
  return typeof id === 'string' && /^[1-9]\d*$/.test(id) && Number.isSafeInteger(Number(id));
}

async function isAllowed(env, admins, id) {
  if (admins.has(id)) return true;
  const response = await allowlist(env).fetch(`https://allowlist/${id}`);
  return response.status === 204;
}

function allowlist(env) {
  return env.TELEGRAM_ALLOWLIST.getByName('users');
}

async function manageAllowlist(env, admins, actorId, command, args) {
  if (command === '/allowlist') {
    if (args.length) {
      await notify(env, actorId, '用法 /allowlist');
      return;
    }
    const response = await allowlist(env).fetch('https://allowlist/');
    const users = await response.json();
    const adminEntries = [...admins].map((admin) => `${admin}（管理员）`);
    const entries = [...adminEntries, ...users.filter((u) => !admins.has(u))];
    for (let offset = 0; offset < entries.length; offset += 200) {
      await notify(env, actorId, `白名单（共 ${entries.length} 人）\n${entries.slice(offset, offset + 200).join('\n')}`);
    }
    return;
  }

  const [user] = args;
  if (args.length !== 1 || !isUserId(user)) {
    await notify(env, actorId, `用法 ${command} 数字用户ID`);
    return;
  }
  if (admins.has(user)) {
    await notify(env, actorId, '管理员始终在白名单中。');
    return;
  }

  const adding = command === '/allow';
  const response = await allowlist(env).fetch(`https://allowlist/${user}`, { method: adding ? 'PUT' : 'DELETE' });
  if (!response.ok && response.status !== 404) throw Error('白名单更新失败');
  const result = adding ? `已允许 ${user} 使用机器人。` : `已删除 ${user} 的使用权限。`;
  await notify(env, actorId, response.status === 404 ? `${user} 不在白名单中。` : result);
}

export class TelegramAllowlist {
  constructor(state) {
    this.storage = state.storage;
  }

  async fetch(request) {
    const id = new URL(request.url).pathname.slice(1);
    if (request.method === 'PUT') {
      await this.storage.put(id, true);
      return new Response(null, { status: 204 });
    }
    if (request.method === 'DELETE') {
      const removed = await this.storage.delete(id);
      return new Response(null, { status: removed ? 204 : 404 });
    }
    if (!id) {
      const users = await this.storage.list();
      return Response.json([...users.keys()]);
    }
    return new Response(null, { status: await this.storage.get(id) ? 204 : 404 });
  }
}

export function douyinUrl(text) {
  const match = text.match(/(?:https?:\/\/)?(?:(?:www\.|v\.)?douyin\.com|(?:www\.)?iesdouyin\.com)\/[^\s<>"“”\u4e00-\u9fff]+/i);
  if (!match || (match.index > 0 && /[a-z0-9./@_-]/i.test(text[match.index - 1]))) return null;
  const raw = match[0].replace(/[。，！？；）)】\]》]+$/, '');
  let url;
  try {
    url = new URL(/^https?:/i.test(raw) ? raw : `https://${raw}`);
  } catch {
    return null;
  }
  const hosts = ['douyin.com', 'www.douyin.com', 'v.douyin.com', 'iesdouyin.com', 'www.iesdouyin.com'];
  if (!hosts.includes(url.hostname) || url.username || url.password || url.port) return null;
  url.hash = '';
  return url.href;
}

async function notify(env, chat, text) {
  try {
  const response = await fetch(`https://api.telegram.org/bot${env.TELEGRAM_BOT_TOKEN}/sendMessage`, {
    method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ chat_id: chat, text }),
  });
  return response.ok;
  } catch { return false; }
}
