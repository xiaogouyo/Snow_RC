// Deployment smoke checks. Uses only public responses, never administrator credentials.
const assert = require('node:assert/strict');
const origin = process.argv[2] || 'https://rc.snoweven.com';
const expectedHash = process.argv[3];
const results = [];
async function request(path, options = {}) {
  return fetch(new URL(path, origin), { ...options, signal: AbortSignal.timeout(15000) });
}
async function post(path, body, expected) {
  const response = await request(path, { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body) });
  assert.equal(response.status, expected, `${path} status`);
  results.push({ path, status: response.status });
}
(async () => {
  for (const [path, text] of [['/', '轻盈连接'], ['/account', '创建 SnowRC 账号'], ['/privacy', '隐私说明'], ['/terms', '使用说明']]) {
    const response = await request(path);
    assert.equal(response.status, 200, path);
    assert.match(response.headers.get('content-type'), /text\/html/);
    assert.ok(response.headers.get('content-security-policy')?.includes("script-src 'self'"));
    assert.ok((await response.text()).includes(text), path);
    results.push({ path, status: 200 });
  }
  for (const path of ['/assets/site.css', '/assets/account.js', '/assets/snowrc.png', '/assets/password-strength.js']) {
    const response = await request(path);
    assert.equal(response.status, 200, path);
    assert.ok((await response.arrayBuffer()).byteLength > 100);
    results.push({ path, status: 200 });
  }
  const health = await (await request('/health')).json();
  assert.equal(health.service, 'snowrc-coordination');
  assert.equal(health.status, 'ok');
  const configResponse = await request('/v1/auth/config');
  assert.equal(configResponse.status, 200);
  assert.equal(configResponse.headers.get('cache-control'), 'no-store');
  const config = await configResponse.json();
  assert.deepEqual(Object.keys(config).sort(), ['email_registration', 'qq_login']);
  assert.equal(typeof config.email_registration, 'boolean');
  assert.equal(typeof config.qq_login, 'boolean');
  const registration = { email: 'deployment-check@example.invalid', password: 'not-a-real-user-password', code: '' };
  await post('/v1/auth/register', registration, 400);
  const deniedRpc = await request('/v1/rpc', { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ op: 'devices' }) });
  assert.ok([401, 403, 404].includes(deniedRpc.status), 'Existing RPC access-code protection remains in place');
  results.push({ path: '/v1/rpc', status: deniedRpc.status });
  await post('/v1/guest', { op: 'register', ...registration }, 403);
  if (!config.email_registration) await post('/v1/auth/email-code', { email: registration.email, purpose: 'register' }, 503);
  if (!config.qq_login) await post('/v1/auth/qq/start', { name: 'Deployment check' }, 503);
  const admin = await request('/admin');
  assert.equal(admin.status, 200, 'Admin sign-in remains accessible');
  const download = await request('/downloads/SnowRC-windows-x64.exe', { headers: { Range: 'bytes=0-1' } });
  assert.equal(download.status, 206);
  assert.equal(Buffer.from(await download.arrayBuffer()).toString(), 'MZ');
  assert.ok(download.headers.get('content-disposition')?.includes('SnowRC.exe'));
  const checksum = await (await request('/downloads/SHA256SUMS.txt')).text();
  assert.match(checksum, /^[a-f0-9]{64}  SnowRC-windows-x64\.exe\s*$/);
  if (expectedHash) assert.equal(checksum.split(' ')[0], expectedHash.toLowerCase());
  const redirect = await fetch(origin.replace('https:', 'http:'), { redirect: 'manual', signal: AbortSignal.timeout(10000) });
  assert.ok([301, 302, 307, 308].includes(redirect.status));
  assert.ok(redirect.headers.get('location')?.startsWith('https://rc.snoweven.com'));
  console.log(JSON.stringify({ checks: results, health, capabilities: config, admin: 'accessible', download: 'range-and-checksum-verified', https: 'verified' }, null, 2));
})().catch(error => { console.error(error.message); process.exitCode = 1; });
