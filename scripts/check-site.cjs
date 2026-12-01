// Deployment smoke checks. Uses only public responses, never administrator credentials.
const assert = require('node:assert/strict');
const { createHash } = require('node:crypto');
const origin = process.argv[2] || 'https://rc.snoweven.com';
const expectedHash = process.argv[3];
const expectedSetupHash = process.argv[4];
const results = [];
async function request(path, options = {}) {
  return fetch(new URL(path, origin), { signal: AbortSignal.timeout(15000), ...options });
}
async function post(path, body, expected) {
  const response = await request(path, { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body) });
  assert.equal(response.status, expected, `${path} status`);
  results.push({ path, status: response.status });
}
(async () => {
  for (const [path, text] of [['/', '轻盈连接'], ['/account', '创建 SnowRC 账号'], ['/privacy', '隐私说明'], ['/terms', '使用说明'], ['/errors.html', '错误码速查']]) {
    const response = await request(path);
    assert.equal(response.status, 200, path);
    assert.match(response.headers.get('content-type'), /text\/html/);
    assert.ok(response.headers.get('content-security-policy')?.includes("script-src 'self'"));
    const html = await response.text();
    assert.ok(html.includes(text), path);
    if (path === '/') {
      const primary = [...html.matchAll(/<a class="primary" href="([^"]+)"/g)].map(match => match[1]);
      assert.ok(primary.length > 0 && primary.every(href => href === '/downloads/SnowRC-windows-x64-setup.exe'), 'Primary downloads must open the installer');
    }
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
  const checksum = await (await request('/downloads/SHA256SUMS.txt')).text();
  const hashes = new Map(checksum.trim().split(/\r?\n/).map(line => {
    const match = /^([a-f0-9]{64})  ([\w.-]+)$/.exec(line);
    assert.ok(match, 'Invalid download checksum entry');
    return [match[2], match[1]];
  }));
  for (const [name, expected] of [['SnowRC-windows-x64.exe', expectedHash], ['SnowRC-windows-x64-setup.exe', expectedSetupHash]]) {
    const path = '/downloads/' + name;
    const range = await request(path, { headers: { Range: 'bytes=0-1' } });
    assert.equal(range.status, 206, path);
    assert.equal(Buffer.from(await range.arrayBuffer()).toString(), 'MZ', path);
    const downloadName = name === 'SnowRC-windows-x64.exe' ? 'SnowRC.exe' : name;
    assert.equal(range.headers.get('content-disposition'), `attachment; filename=${downloadName}`, path);
    const file = await request(path, { signal: AbortSignal.timeout(120000) });
    assert.equal(file.status, 200, path);
    const digest = createHash('sha256').update(Buffer.from(await file.arrayBuffer())).digest('hex');
    assert.equal(digest, hashes.get(name), path);
    if (expected) assert.equal(digest, expected.toLowerCase(), path);
  }
  assert.notEqual(hashes.get('SnowRC-windows-x64.exe'), hashes.get('SnowRC-windows-x64-setup.exe'));
  const redirect = await fetch(origin.replace('https:', 'http:'), { redirect: 'manual', signal: AbortSignal.timeout(10000) });
  assert.ok([301, 302, 307, 308].includes(redirect.status));
  assert.ok(redirect.headers.get('location')?.startsWith('https://rc.snoweven.com'));
  console.log(JSON.stringify({ checks: results, health, capabilities: config, admin: 'accessible', download: 'range-and-checksum-verified', https: 'verified' }, null, 2));
})().catch(error => { console.error(error.message); process.exitCode = 1; });
