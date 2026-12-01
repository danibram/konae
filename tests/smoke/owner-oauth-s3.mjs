import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { mkdtemp, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { createHash } from 'node:crypto';
import { get } from 'node:http';
import { createServer } from 'node:net';
import { setTimeout as sleep } from 'node:timers/promises';

const binary = process.argv[2];
const endpoint = process.env.KONAE_TEST_S3_ENDPOINT;
assert.ok(binary, 'Pass the Konae binary under test.');
assert.equal(new URL(endpoint).hostname, '127.0.0.1', 'Use an isolated loopback S3 fixture.');
const dir = await mkdtemp(join(tmpdir(), 'konae-oauth-run.'));
const listener = createServer();
await new Promise((resolve) => listener.listen(0, '127.0.0.1', resolve));
const { port } = listener.address();
await new Promise((resolve) => listener.close(resolve));
const origin = `http://127.0.0.1:${port}`;
const setupKey = 'isolated-owner-setup';
const env = {
  KONAE_DATA_DIR: dir,
  KONAE_BIND: '127.0.0.1',
  KONAE_KERNEL_PORT: String(port),
  KONAE_PUBLIC_ORIGIN: origin,
  KONAE_HOST_SUFFIX: 'localhost',
  KONAE_SETUP_KEY: setupKey,
  KONAE_MAIL_TRANSPORT: 'development',
  KONAE_STORAGE_BOOTSTRAP: '1',
  KONAE_STORAGE_SECRET: 'isolated fixture only secret text, never used in production',
  KONAE_STORAGE_S3_ENDPOINT: endpoint,
  KONAE_STORAGE_S3_REGION: 'us-east-1',
  KONAE_STORAGE_S3_BUCKET: process.env.KONAE_TEST_S3_BUCKET,
  KONAE_STORAGE_S3_ACCESS_KEY: process.env.KONAE_TEST_S3_ACCESS_KEY,
  KONAE_STORAGE_S3_SECRET_KEY: process.env.KONAE_TEST_S3_SECRET_KEY,
};
const inherited = Object.fromEntries(Object.entries(process.env).filter(([name]) => !name.startsWith('KONAE_')));
const child = spawn(binary, [], { env: { ...inherited, ...env }, stdio: ['ignore', 'pipe', 'pipe'] });
const stopped = new Promise((resolve) => child.once('close', resolve));
let serverLog = '';
child.stdout.on('data', chunk => { serverLog += chunk.toString(); });
child.stderr.on('data', chunk => { serverLog += chunk.toString(); });
const request = async (route, options = {}) => {
  const timeout = route === '/oauth/token' ? 8_000 : 30_000;
  try {
    return await fetch(origin + route, { redirect: 'manual', signal: AbortSignal.timeout(timeout), ...options });
  } catch (error) {
    throw new Error(`${options.method ?? 'GET'} ${route.split('?')[0]}: ${error.name}`, { cause: error });
  }
};
const post = (route, data, extra = {}) => request(route, { method: 'POST', headers: { 'content-type': 'application/json', ...extra }, body: JSON.stringify(data) });
const form = (route, data, extra = {}) => request(route, { method: 'POST', headers: { 'content-type': 'application/x-www-form-urlencoded', ...extra }, body: new URLSearchParams(data) });
try {
  const deadline = Date.now() + 45000;
  while (!serverLog.includes('Konae listening on')) {
    if (Date.now() > deadline || child.exitCode !== null) throw new Error(serverLog || 'Local server did not start.');
    await sleep(100);
  }
  const signup = await post('/_konae/owner/signup', { email: 'owner@example.test', password: 'owner-fixture-password', setupKey: env.KONAE_SETUP_KEY });
  assert.equal(signup.status, 200, await signup.clone().text());
  const cookie = signup.headers.get('set-cookie').split(';')[0];
  const redirect = 'http://127.0.0.1:49711/callback';
  const registration = await post('/oauth/register', { redirect_uris: [redirect], client_name: 'fixture' });
  assert.equal(registration.status, 201);
  const { client_id } = await registration.json();
  const verifier = 'x'.repeat(43);
  const args = {
    client_id, redirect_uri: redirect, response_type: 'code', code_challenge_method: 'S256',
    code_challenge: createHash('sha256').update(verifier).digest('base64url'),
    scope: 'read write publish', resource: origin + '/mcp', state: 'fixture',
  };
  const page = await request('/oauth/authorize?' + new URLSearchParams(args), { headers: { cookie } });
  assert.equal(page.status, 200);
  const csrf = (await page.text()).match(/name=csrf value="([^"]+)"/)[1];
  const consent = await form('/oauth/authorize', { ...args, csrf }, { cookie });
  assert.equal(consent.status, 303);
  const code = new URL(consent.headers.get('location')).searchParams.get('code');
  const exchange = { grant_type: 'authorization_code', client_id, redirect_uri: redirect, resource: args.resource, code_verifier: verifier, code };
  const exchanged = await Promise.all([
    form('/oauth/token', exchange),
    form('/oauth/token', exchange),
  ]);
  assert.deepEqual(exchanged.map(response => response.status).sort(), [200, 400]);
  const token = exchanged.find(response => response.status === 200);
  const { access_token } = await token.json();
  assert.equal(typeof access_token, 'string');
  assert.equal((await request('/_konae/owner/config')).status, 200);

  const call = async (name, args = {}) => {
    const response = await post('/mcp', {
      jsonrpc: '2.0', id: 1, method: 'tools/call', params: { name, arguments: args },
    }, { authorization: `Bearer ${access_token}` });
    assert.equal(response.status, 200, `${name} failed`);
    const { error, result } = await response.json();
    assert.equal(error, undefined, name);
    assert.ok(!result.isError, name);
    return result.structuredContent.result;
  };

  const projectId = 'oauth-smoke';
  const pageHtml = '<!doctype html><main>OAuth publication proof</main>';
  const artifact = { version: 1, entrypoint: 'index.html', files: { 'index.html': pageHtml } };
  const manifest = { version: 1, visibility: 'public' };
  const payload = Buffer.from(JSON.stringify({
    project: { id: projectId, name: 'OAuth smoke', slug: projectId, manifest, files: artifact.files },
    visibility: 'public',
    artifact,
  }));
  assert.equal((await call('session_inspect')).can.publish, true);
  await call('project_create', { projectId, name: 'OAuth smoke', slug: projectId });
  const { sourcesRevision } = await call('project_inspect', { projectId });
  const { transferId } = await call('transfer_begin', {
    projectId, size: payload.length, sha256: createHash('sha256').update(payload).digest('hex'),
  });
  await call('transfer_write', { transferId, offset: 0, data: payload.toString('base64') });
  await call('transfer_complete', { transferId });
  const { planId } = await call('release_plan', { transferId, observedSourcesRevision: sourcesRevision });
  const { hostname } = await call('release_apply', { planId });
  const { deployment } = await call('project_inspect', { projectId });
  assert.equal(deployment.hostname, hostname);
  const published = await new Promise((resolve, reject) => {
    get(origin, { headers: { Host: hostname }, signal: AbortSignal.timeout(8_000) }, resolve).on('error', reject);
  });
  assert.equal(published.statusCode, 200);
  let pageBody = '';
  for await (const chunk of published.setEncoding('utf8')) pageBody += chunk;
  assert.match(pageBody, /OAuth publication proof/);
  console.log('Owner OAuth and first publication passed with installation storage in S3.');
} catch (error) {
  if (serverLog) console.error(serverLog.trim());
  throw error;
} finally {
  if (child.exitCode === null && child.signalCode === null) child.kill('SIGKILL');
  await stopped;
  await rm(dir, { recursive: true, force: true });
}
