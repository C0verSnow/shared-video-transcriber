import { createDecipheriv } from 'node:crypto';
import { execFileSync } from 'node:child_process';
import { mkdirSync, rmSync, writeFileSync, existsSync } from 'node:fs';
import { join } from 'node:path';

const PROFILE_AAD = Buffer.from('learnwords-browser-profile-v1');

async function main() {
  const supabaseUrl = (process.env.SUPABASE_URL || '').trim().replace(/\/+$/, '');
  const serviceKey = (process.env.SUPABASE_SERVICE_ROLE_KEY || '').trim();
  const profileKey = (process.env.BROWSER_PROFILE_KEY || '').trim();
  if (!supabaseUrl || !serviceKey || !profileKey) {
    console.log('未配置豆包档案密钥，跳过豆包档案恢复');
    return;
  }
  const bucket = (process.env.SUPABASE_SESSION_BUCKET || 'browser-sessions').trim();
  const objectName = (process.env.SUPABASE_PROFILE_OBJECT || 'doubao-profile.tar.gz.enc').trim();
  const targetDir = process.env.DOUBAO_PROFILE_DIR || '/tmp/doubao-profile';

  const url = `${supabaseUrl}/storage/v1/object/authenticated/${bucket}/${objectName}`;
  const response = await fetch(url, {
    headers: {
      Authorization: `Bearer ${serviceKey}`,
      apikey: serviceKey,
    },
    signal: AbortSignal.timeout(120_000),
  });
  if (!response.ok) {
    throw new Error(`豆包档案下载失败（HTTP ${response.status}）`);
  }
  const encrypted = Buffer.from(await response.arrayBuffer());
  if (encrypted.length <= 28) {
    throw new Error('豆包加密档案体积异常');
  }
  const key = Buffer.from(profileKey, 'base64url');
  const nonce = encrypted.subarray(0, 12);
  const tag = encrypted.subarray(encrypted.length - 16);
  const ciphertext = encrypted.subarray(12, encrypted.length - 16);

  const decipher = createDecipheriv('aes-256-gcm', key, nonce);
  decipher.setAAD(PROFILE_AAD);
  decipher.setAuthTag(tag);
  const plaintext = Buffer.concat([decipher.update(ciphertext), decipher.final()]);

  rmSync(targetDir, { recursive: true, force: true });
  mkdirSync(targetDir, { recursive: true, mode: 0o777 });
  const archivePath = join(targetDir, 'profile.tar.gz');
  writeFileSync(archivePath, plaintext);
  execFileSync('tar', ['-xzf', archivePath, '-C', targetDir], { stdio: 'inherit' });
  rmSync(archivePath, { force: true });

  const profileSubdir = join(targetDir, 'profile');
  for (const lockName of ['SingletonLock', 'SingletonCookie', 'SingletonSocket']) {
    const lockPath = join(profileSubdir, lockName);
    if (existsSync(lockPath)) {
      rmSync(lockPath, { force: true });
    }
  }
  execFileSync('chmod', ['-R', 'a+rwX', targetDir]);
  console.log(`豆包档案已只读恢复到 ${targetDir}`);
}

main().catch((error) => {
  console.error(`豆包档案恢复失败（不影响原始文字稿投递）：${error.message}`);
  process.exitCode = 1;
});
