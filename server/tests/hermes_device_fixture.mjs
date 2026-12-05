// Long-lived, isolated physical-device acceptance backend. No adb or provider calls.
// Start explicitly; prints only a private configuration path and loopback ports.
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import http from 'node:http';
import { spawn, execFileSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';
import { setTimeout as delay } from 'node:timers/promises';
import { Gateway, secret, event, frames } from '../../plugins/switchboard-plugin-hermes/test/mock.js';
import { randomUUID } from 'node:crypto';
import { operations } from '../../plugins/switchboard-plugin-hermes/lib/operations.js';

const workspace = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../..');
const pluginRoot = path.join(workspace,'plugins/switchboard-plugin-hermes');
const releases = [
  { tag: 'v0.9.0', commit: 'af10250cab41991ae5f5214de1222bab3fd7de71', role: 'primary_deployed' },
];
const coreRepo = process.env.SWITCHBOARD_CORE_REPO;
const modules = process.env.SWITCHBOARD_CORE_NODE_MODULES ?? (coreRepo ? path.join(coreRepo, 'node_modules') : undefined);
async function waitFor(fn, label, ms = 15000) {
  const end = Date.now() + ms;
  while (Date.now() < end) { const value = await fn(); if (value) return value; await delay(50); }
  throw new Error(`fixture_timeout_${label}`);
}
function listen(server) {
  return new Promise((resolve, reject) => {
    server.once('error', reject);
    server.listen(0, '127.0.0.1', () => resolve(server.address().port));
  });
}
async function availablePort() {
  const s = http.createServer(); const port = await listen(s); await new Promise(r => s.close(r)); return port;
}


function deviceGateway() {
  const gateway = new Gateway(), nativeFetch = gateway.fetch;
  const logs = new Map(), listeners = new Map();
  gateway.deviceCounts = { runs: 0, approvals: 0, clarifications: 0, sessions: 0 };
  function append(id, name, fields = {}) {
    const rows = logs.get(id) ?? []; const e = event(id, rows.length, name, fields);
    rows.push(e); logs.set(id, rows);
    for (const controller of listeners.get(id) ?? []) { try { controller.enqueue(Buffer.from(frames([e]))); } catch {} }
  }
  gateway.onStream = (id, init) => { let attached;
    return new Response(new ReadableStream({
    start(controller) {
      attached = controller;
      const after = Number(init.headers['Last-Event-ID'] ?? -1);
      for (const e of logs.get(id) ?? []) if (e.seq > after) controller.enqueue(Buffer.from(frames([e])));
      const row = gateway.runs.get(`default:${id}`);
      if (row?.status === 'completed') controller.close();
      else { const set = listeners.get(id) ?? new Set(); set.add(controller); listeners.set(id, set); }
    },
    cancel() { listeners.get(id)?.delete(attached); },
  }), { headers: { 'content-type': 'text/event-stream' } }); };
  gateway.fetch = async (url, init = {}) => {
    const u = new URL(url), route = u.pathname;
    const history = route.match(/^\/api\/sessions\/([^/]+)\/messages$/);
    if (history && init.headers.authorization === `Bearer ${secret}`) {
      const id = decodeURIComponent(history[1]);
      if (!gateway.sessions.has(`default:${id}`)) return new Response('{}', { status: 404 });
      const rows = [
        { id: 101, role: 'user', content: 'Fixture history user', timestamp: 1 },
        { id: 'fixture-tool-message', role: 'tool', content: 'Fixture history tool result', tool_call_id: 'fixture-call', timestamp: 2 },
        { id: 103, role: 'assistant', content: 'Fixture history assistant', timestamp: 3 },
      ];
      const offset = Number(u.searchParams.get('offset') ?? 0), limit = Number(u.searchParams.get('limit') ?? 100);
      const data = rows.slice(offset, offset + limit);
      return new Response(JSON.stringify({ object: 'list', session_id: id, data, pagination: { offset, limit, order: 'latest', returned: data.length } }), { headers: { 'content-type': 'application/json' } });
    }
    const response = await nativeFetch(url, init);
    if (!response.ok || init.method !== 'POST') return response;
    if (route === '/api/sessions') gateway.deviceCounts.sessions++;
    if (route === '/v1/runs') {
      const admitted = await response.clone().json(), id = admitted.run_id;
      const row = gateway.runs.get(`default:${id}`);
      row.execution_generation = 7;
      row.pending_controls = [
        { kind: 'approval', prompt_id: 'fixture-approval', execution_generation: 7, detail: { command: 'inert fixture tool; no execution' } },
        { kind: 'clarify', prompt_id: 'fixture-question', execution_generation: 7, question: 'Which fixture option?', choices: ['Fixture A', 'Fixture B'] },
      ];
      gateway.deviceCounts.runs++;
      append(id, 'message.delta', { delta: 'Fixture live assistant' });
      append(id, 'tool.started', { tool_call_id: 'fixture-call', tool: 'inert-fixture', preview: 'Fixture tool started' });
      append(id, 'tool.completed', { tool_call_id: 'fixture-call', tool: 'inert-fixture', preview: 'Fixture tool completed', error: false });
    }
    const action = route.match(/^\/v1\/runs\/([^/]+)\/(approval|clarify)$/);
    if (action) {
      const id = decodeURIComponent(action[1]), kind = action[2], body = JSON.parse(init.body);
      const row = gateway.runs.get(`default:${id}`);
      assert.equal(body.execution_generation, 7);
      assert.equal(body.request_id, kind === 'approval' ? 'fixture-approval' : 'fixture-question');
      if (kind === 'approval') { assert.ok(['once', 'deny'].includes(body.choice)); gateway.deviceCounts.approvals++; }
      else { assert.ok(body.answer); gateway.deviceCounts.clarifications++; }
      row.pending_controls = row.pending_controls.filter(p => !(p.kind === kind && p.prompt_id === body.request_id));
      if (!row.pending_controls.length) { row.status = 'completed'; append(id, 'run.completed'); for (const c of listeners.get(id) ?? []) { try { c.close(); } catch {} } listeners.delete(id); }
    }
    return response;
  };
  return gateway;
}

async function main() {
  const release = releases[0], fixtureId = randomUUID();
  const args = process.argv.slice(2);
  const option = (name, fallback) => { const at = args.indexOf(name); return at < 0 ? fallback : args[at + 1]; };
  assert.ok(args.every((v,n) => n % 2 === 0 ? ['--config', '--ttl-ms'].includes(v) : !!v), 'Only --config PATH and --ttl-ms N are supported');
  const configPath = path.resolve(option('--config', `/tmp/pocket-hermes-qa-${fixtureId}.json`));
  assert.ok(!fs.existsSync(configPath), 'Refuse to overwrite existing config');
  const ttl = Number(option('--ttl-ms', 30 * 60 * 1000));
  assert.ok(Number.isInteger(ttl) && ttl >= 60000 && ttl <= 3600000);
  const scratch = fs.mkdtempSync(path.join('/tmp/', 'pocket-hermes-device-'));
  const children = [], servers = [], milestones = [];
  let timer, closed = false, configWritten = false, finish;
  const ended = new Promise(resolve => { finish = resolve; });
  async function cleanup() {
    if (closed) return; closed = true; clearTimeout(timer);
    for (const child of children) if (child.exitCode === null && child.signalCode === null) child.kill('SIGTERM');
    for (const child of children) {
      await Promise.race([new Promise(r => child.exitCode !== null || child.signalCode !== null ? r() : child.once('exit', r)), delay(3000)]);
      if (child.exitCode === null && child.signalCode === null) { child.kill('SIGKILL'); await new Promise(r => child.once('exit', r)); }
    }
    for (const server of servers) { server.closeAllConnections(); await new Promise(r => server.close(r)); }
    if (configWritten) fs.rmSync(configPath, { force: true });
    fs.rmSync(scratch, { recursive: true, force: true });
  }
  const signal = () => finish();
  process.once('SIGINT', signal); process.once('SIGTERM', signal); process.once('SIGHUP', signal);
  try {
    assert.ok(coreRepo, 'Set SWITCHBOARD_CORE_REPO to a local core repository containing both immutable release commits; no personal path default or automatic fetch is used.');
    // Export the tag into fixture-owned storage: no checkout, branch, fetch or core edit.
    const commit = execFileSync('git', ['-C', coreRepo, 'rev-parse', `${release.commit}^{commit}`], { encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'] }).trim();
    assert.equal(commit, release.commit, 'fixture must export inspected immutable release commit');
    const core = path.join(scratch, 'core'); fs.mkdirSync(core);
    const archive = execFileSync('git', ['-C', coreRepo, 'archive', '--format=tar', release.commit], { maxBuffer: 64 * 1024 * 1024 });
    execFileSync('tar', ['-xf', '-', '-C', core], { input: archive });
    assert.equal(JSON.parse(fs.readFileSync(path.join(core, 'package.json'))).version, release.tag.slice(1));
    // Reuse read-only installed modules only if every direct runtime version matches the release lock.
    const lock = JSON.parse(fs.readFileSync(path.join(core, 'package-lock.json')));
    for (const name of Object.keys(JSON.parse(fs.readFileSync(path.join(core, 'package.json'))).dependencies)) {
      const installed = JSON.parse(fs.readFileSync(path.join(modules, name, 'package.json'))).version;
      assert.equal(installed, lock.packages[`node_modules/${name}`].version, `release dependency mismatch: ${name}`);
    }
    fs.symlinkSync(path.resolve(modules), path.join(core, 'node_modules'), 'dir');
    milestones.push('immutable_released_core_and_locked_direct_dependencies_verified');

    const gateway = deviceGateway();
    const upstream = http.createServer(async (request, response) => {
      try {
        let body = ''; for await (const chunk of request) body += chunk;
        const headers = Object.fromEntries(Object.entries(request.headers).map(([k, v]) => [k === 'idempotency-key' ? 'Idempotency-Key' : k, v]));
        const res = await gateway.fetch(`http://127.0.0.1${request.url}`, { method: request.method, headers, body: body || undefined });
        response.writeHead(res.status, Object.fromEntries(res.headers)); response.flushHeaders();
        const reader = res.body?.getReader(); if (!reader) { response.end(); return; }
        response.once('close', () => { void reader.cancel().catch(() => {}); });
        try { for (;;) { const r = await reader.read(); if (r.done) break; response.write(r.value); } }
        finally { reader.releaseLock(); }
        response.end();
      } catch { if (!response.headersSent) response.writeHead(500); response.end(); }
    });
    servers.push(upstream);
    const gatewayPort = await listen(upstream); milestones.push('real_mock_gateway_socket');

    async function launch(role, extra = {}) {
      const data = path.join(scratch, role), home = path.join(scratch, `${role}-home`);
      fs.mkdirSync(home, { recursive: true });
      if (role === 'owner') {
        const installed = path.join(data, 'plugins/hermes'); fs.mkdirSync(installed, { recursive: true });
        // Never recursively copy the fixture's own core/data back into itself.
        for (const file of ['plugin.json', 'package.json', 'index.js', 'lib', 'types']) fs.cpSync(path.join(pluginRoot, file), path.join(installed, file), { recursive: true });
      }
      const port = await availablePort(); let output = '';
      const child = spawn(process.execPath, ['--import', path.join(pluginRoot, 'test/integration/network-guard.mjs'), 'server/main.ts'], {
        cwd: core,
        env: { PATH: process.env.PATH ?? '/usr/bin:/bin', HOME: home, TMPDIR: scratch,
          SWITCHBOARD_DATA_DIR: data, SWITCHBOARD_PORT: String(port), SWITCHBOARD_HOST: '127.0.0.1', SWITCHBOARD_PUBLIC_URL: `http://127.0.0.1:${port}`,
          SWITCHBOARD_WATCH_PLUGINS: 'false', SWITCHBOARD_GITHUB_TOKEN: '', ...extra },
        stdio: ['ignore', 'pipe', 'pipe'],
      });
      children.push(child); child.stdout.on('data', b => output += b); child.stderr.on('data', b => output += b);
      await waitFor(() => { if (child.exitCode !== null || child.signalCode !== null) throw new Error(`fixture_core_${role}_exited`); return output.includes('Switchboard listening'); }, `${role}_startup`);
      const origin = `http://127.0.0.1:${port}`; let cookie = '';
      const call = async (method, route, body) => {
        const res = await fetch(origin + route, { method, headers: { cookie, 'content-type': 'application/json', 'sec-fetch-site': 'same-origin' }, body: body === undefined ? undefined : JSON.stringify(body), signal: AbortSignal.timeout(10000) });
        const set = res.headers.get('set-cookie'); if (set) cookie = set.split(';')[0];
        const text = await res.text(); return { status: res.status, data: text ? JSON.parse(text) : undefined };
      };
      const invitation = output.match(/\/invite#(\S+)/)?.[1]; assert.ok(invitation, 'isolated core should offer first-admin invitation');
      assert.equal((await call('POST', '/api/auth/invite', { token: invitation, password: 'fixture-only-local-password' })).status, 200);
      return { call, origin, child };
    }
    const central = await launch('central');
    const me = (await central.call('GET', '/api/me')).data;
    const enrollment = await central.call('POST', '/api/admin/peers', { name: 'Hermes fixture owner', ownerUserId: me.id });
    assert.equal(enrollment.status, 201);
    const owner = await launch('owner', { SWITCHBOARD_PEER_URL: central.origin, SWITCHBOARD_PEER_TOKEN: enrollment.data.token });
    const plugin = await owner.call('GET', '/api/admin/plugins/hermes');
    assert.equal(plugin.data.status, 'active', 'actual released core loader must accept setup and validate service');
    assert.ok((await owner.call('GET', '/api/services')).data.some(s => s.id === 'hermes-gateway'));
    milestones.push('actual_plugin_loader_and_service_validation');
    const connected = await owner.call('POST', '/api/connections', { service: 'hermes-gateway', method: 'gateway', name: 'hermes-fixture', config: {
      profiles: JSON.stringify([{ id: 'default', baseUrl: `http://127.0.0.1:${gatewayPort}` }]), tokens: JSON.stringify({ default: secret }),
    } });
    assert.equal(connected.status, 200); assert.equal(connected.data.status, 'connected');
    const connectionId = connected.data.connection.id;
    assert.ok(!JSON.stringify(connected.data.connection.config).includes(secret));
    const localSpec = await owner.call('GET', `/api/connections/${connectionId}/openapi`);
    assert.equal(localSpec.status, 200);
    assert.deepEqual(localSpec.data.operations.map(o => o.id).sort(), operations.map(o => o.id).sort());
    const direct = await owner.call('POST', `/proxy/${connectionId}/operations/hermes.profiles.list`, {});
    assert.equal(direct.status, 200); assert.equal(direct.data.profiles[0].available, true);
    assert.ok(!JSON.stringify(direct.data).includes(secret));
    milestones.push('actual_openapi_discovery_and_authorized_rest_bridge');

    const peerId = await waitFor(async () => (await owner.call('GET', '/api/admin/peers')).data.find(p => p.state === 'online')?.id, 'peer_online');
    assert.equal((await owner.call('PUT', `/api/connections/${connectionId}/shares`, { peerIds: [peerId] })).status, 200);
    const remote = await waitFor(async () => (await central.call('GET', '/api/connections')).data.find(c => c.name === 'hermes-fixture'), 'shared_connection');
    assert.deepEqual(remote.config, {});
    const remoteSpec = await central.call('GET', `/api/connections/${remote.id}/openapi`);
    assert.deepEqual(remoteSpec.data.operations.map(o => o.id).sort(), operations.map(o => o.id).sort());
    const remoteCall = async (operation, args = {}) => {
      const res = await central.call('POST', '/api/call', { connection: remote.id, method: 'POST', url: `/operations/${operation}`, body: args });
      assert.equal(res.status, 200); assert.equal(res.data.status, 200);
      return JSON.parse(res.data.body);
    };
    assert.equal((await remoteCall('hermes.profiles.list')).profiles[0].available, true);
    milestones.push('actual_two_core_peer_openapi_and_json_calls');

    const apiToken = (await central.call('POST', '/api/tokens', { name: 'Isolated Hermes device fixture' })).data.secret;
    const pocketPort=await availablePort(),pocketOrigin=`http://127.0.0.1:${pocketPort}`;
    const deviceKey=randomUUID()+randomUUID();
    const sourceFile=path.join(scratch,'chat-sources.json');
    fs.writeFileSync(sourceFile,JSON.stringify([{id:'agent',label:'Fixture agent',kind:'agent',transport:'hermes-rest-v1',connection:remote.id,profile:'default',backendId:'fixture-v1',allowSend:true,enabled:true}]));
    const pocketData=path.join(scratch,'pocket.sqlite');
    const launchPocket=async()=>{
      const child=spawn(path.join(workspace,'server/target/debug/pocket-server'),[],{cwd:scratch,env:{PATH:process.env.PATH,HOME:path.join(scratch,'pocket-home'),POCKET_DB:pocketData,POCKET_DEVICE_TOKEN:deviceKey,POCKET_CHAT_SOURCES:sourceFile,POCKET_LISTEN:`127.0.0.1:${pocketPort}`,SWITCHBOARD_URL:central.origin,SWITCHBOARD_TOKEN:apiToken},stdio:['ignore','pipe','pipe']});
      children.push(child);let log='';child.stdout.on('data',b=>log+=b);child.stderr.on('data',b=>log+=b);
      await waitFor(()=>{if(child.exitCode!==null)throw Error('pocket_fixture_exited:'+log.slice(-1000));return log.includes('Pocket server listening');},'pocket_http_ready');return child;
    };
    let pocket=await launchPocket();
    const pocketCall=async(method,route,body,expected=200)=>{
      const r=await fetch(pocketOrigin+route,{method,headers:{Authorization:`Bearer ${deviceKey}`,'content-type':'application/json'},body:body===undefined?undefined:JSON.stringify(body),signal:AbortSignal.timeout(15000)});
      const v=await r.json();assert.equal(r.status,expected,`Pocket ${method} ${route}: ${JSON.stringify(v)}`);return v;
    };

    assert.equal((await pocketCall('GET', '/v1/capabilities')).hermesProtocol, 1);
    assert.equal((await pocketCall('GET', '/v1/agents/sources/agent/profiles')).profiles[0].available, true);
    const controlToken = randomUUID()+randomUUID();
    const control = http.createServer(async (request, response) => {
      if (request.headers.authorization !== `Bearer ${controlToken}`) { response.writeHead(401); response.end(); return; }
      response.setHeader('content-type', 'application/json'); response.setHeader('cache-control', 'no-store');
      if (request.method === 'GET' && request.url === '/state') {
        response.end(JSON.stringify({ fixtureId, providerCalls: 0, counts: gateway.deviceCounts, nativePostCount: gateway.writes().length }));
      } else if (request.method === 'POST' && request.url === '/shutdown') {
        response.end('{"stopping":true}'); finish();
      } else { response.writeHead(404); response.end('{}'); }
    });
    servers.push(control); const controlPort = await listen(control);
    fs.writeFileSync(configPath, JSON.stringify({ protocol: 1, fixtureId, url: pocketOrigin, token: deviceKey,
      sourceId: 'agent', profile: 'default', controlUrl: `http://127.0.0.1:${controlPort}`, controlToken,
      expiresAt: Date.now()+ttl, mockOnly: true, core: release.tag }, null, 2)+'\n', { mode: 0o600, flag: 'wx' });
    configWritten = true;
    timer = setTimeout(finish, ttl);
    process.stdout.write(JSON.stringify({ ready: true, configPath, pocketPort, controlPort, fixtureId,
      instruction: 'Root: adb reverse both ports, push config privately, invoke hermesConfig runner hook; no token command arguments.' })+'\n');
    await ended;
    process.stdout.write(JSON.stringify({ stopped: true, fixtureId, counts: gateway.deviceCounts, providerCalls: 0 })+'\n');
  } finally {
    process.removeListener('SIGINT', signal); process.removeListener('SIGTERM', signal); process.removeListener('SIGHUP', signal);
    await cleanup();
  }
}
async function selfTest() {
  // In-memory native protocol check: no sockets, cores, device or external services.
  const gateway = deviceGateway();
  const call = (route, body, extra = {}) => gateway.fetch(`http://127.0.0.1${route}`, {
    method: body === undefined ? 'GET' : 'POST',
    headers: { authorization: `Bearer ${secret}`, ...extra },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  assert.equal((await call('/api/sessions', { id: 'fixture-session', title: 'Fixture' })).status, 201);
  const admitted = await (await call('/v1/runs', { session_id: 'fixture-session', input: 'inert' }, { 'Idempotency-Key': 'fixture-run' })).json();
  const id = admitted.run_id;
  const state = await (await call(`/v1/runs/${id}`)).json();
  assert.equal(state.execution_generation, 7); assert.equal(state.pending_controls.length, 2);
  const nativeStream = await call(`/v1/runs/${id}/events`), reader = nativeStream.body.getReader();
  const first = new TextDecoder().decode((await reader.read()).value); assert.match(first, /Fixture live assistant/); await reader.cancel();
  const history = await (await call('/api/sessions/fixture-session/messages?offset=0&limit=100')).json();
  assert.equal(history.data[0].id, 101); assert.equal(history.data[1].tool_call_id, 'fixture-call'); assert.equal(history.session_id, 'fixture-session');
  assert.equal((await call(`/v1/runs/${id}/approval`, { request_id: 'fixture-approval', execution_generation: 7, choice: 'once' })).status, 200);
  assert.equal((await call(`/v1/runs/${id}/clarify`, { request_id: 'fixture-question', execution_generation: 7, answer: 'Fixture A' })).status, 200);
  assert.equal((await (await call(`/v1/runs/${id}`)).json()).status, 'completed');
  const replay = await call(`/v1/runs/${id}/events`, undefined, { 'Last-Event-ID': '2' });
  assert.match(await replay.text(), /id: 3\ndata: .*run.completed/);
  assert.deepEqual(gateway.deviceCounts, { runs: 1, approvals: 1, clarifications: 1, sessions: 1 });
  assert.equal(gateway.writes().length, 4);
  process.stdout.write('PASS: in-memory device gateway history, live/replayed SSE, exact controls and mock-only counts; no sockets/device/providers.\n');
}
(process.argv.includes('--self-test') ? selfTest() : main()).catch(error => { process.stderr.write(`Hermes device fixture failed: ${error.code ?? error.name}; inspect local prerequisites, no secrets printed.\n`); process.exitCode = 1; });
