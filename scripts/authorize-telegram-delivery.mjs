const chat = (process.env.TELEGRAM_CHAT_ID || '').trim();
const allowedRaw = process.env.TELEGRAM_ALLOWED_USER_IDS || '';
const secret = process.env.TELEGRAM_WEBHOOK_SECRET;
const authorizeUrl =
  process.env.WEBHOOK_AUTHORIZE_URL ||
  'https://douyin-transcriber-webhook.f1515xcn.workers.dev/telegram/authorize';

if (!/^[1-9]\d*$/.test(chat) || !Number.isSafeInteger(Number(chat))) {
  throw Error('Telegram 聊天 ID 无效');
}

const admins = new Set(
  allowedRaw
    .split(',')
    .map((id) => id.trim())
    .filter(Boolean),
);

if (!admins.has(chat)) {
  if (!secret) throw Error('缺少 Telegram 白名单校验密钥');
  const response = await fetch(authorizeUrl, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json', 'X-Telegram-Bot-Api-Secret-Token': secret },
    body: JSON.stringify({ chat_id: chat }),
    signal: AbortSignal.timeout(15000),
  });
  if (response.status !== 204) throw Error(`Telegram 白名单未授权交付（HTTP ${response.status}）`);
}

process.stdout.write(chat);
