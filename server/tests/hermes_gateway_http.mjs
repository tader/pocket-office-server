import test from 'node:test';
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

for (const release of releases) test(`Switchboard ${release.tag} (${release.role}): Pocket HTTP → released Switchboard peer → Hermes gateway`, { timeout: 90000 }, async t => {
  const receiptFile = path.join(pluginRoot, `../../output/sprint2-hermes-http-${release.tag}-result.json`), milestones = [];
  const scratch = fs.mkdtempSync(path.join(pluginRoot, 'test/.integration-'));
  const children = [], servers = [];
  let result = { status: 'running', core: release, milestones };
  t.after(async () => {
    for (const child of children) if (child.exitCode === null && child.signalCode === null) child.kill('SIGTERM');
    for (const child of children) {
      await Promise.race([new Promise(r => child.exitCode !== null || child.signalCode !== null ? r() : child.once('exit', r)), delay(4000)]);
      if (child.exitCode === null && child.signalCode === null) { child.kill('SIGKILL'); await new Promise(r => child.once('exit', r)); }
    }
    for (const s of servers) { s.closeAllConnections(); await new Promise(r => s.close(r)); }
    fs.rmSync(scratch, { recursive: true, force: true });
    fs.writeFileSync(receiptFile, JSON.stringify({ ...result, finishedAt: new Date().toISOString() }, null, 2) + '\n');
  });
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

    const gateway = new Gateway(); let held;
    gateway.onStream = id => new Response(new ReadableStream({ start(controller) {
      held = { id, controller }; controller.enqueue(Buffer.from(frames([event(id, 0, 'message.delta', { delta: 'peer-live-before-eof' })])));
    } }), { headers: { 'content-type': 'text/event-stream' } });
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
    const session = await remoteCall('hermes.session.create', { profile: 'default', operationId: 'peer-session' });
    assert.equal(session.status, 'accepted');
    const runArgs = { profile: 'default', operationId: 'peer-run/key:exact', sessionId: session.sessionId, input: 'inert mock only' };
    const admitted = await remoteCall('hermes.run.create', runArgs); assert.equal(admitted.status, 'accepted');
    await waitFor(() => held, 'sse_attached');
    const live = await waitFor(async () => {
      const p = await remoteCall('hermes.run.events', { profile: 'default', runId: admitted.result.run_id }); return p.events.length ? p : undefined;
    }, 'peer_live_batch_without_eof');
    assert.equal(live.events[0].delta, 'peer-live-before-eof'); assert.equal(live.observing, true);
    milestones.push('peer_event_batch_delivered_while_native_sse_remains_open');
    gateway.runs.get(`default:${held.id}`).status = 'completed';
    held.controller.enqueue(Buffer.from(frames([event(held.id, 1, 'run.completed')]))); held.controller.close();
    await waitFor(async () => (await remoteCall('hermes.run.events', { profile: 'default', runId: admitted.result.run_id })).state === 'settled', 'terminal_commit');
    const writesBeforeReload = gateway.writes().length;
    assert.equal((await owner.call('POST', '/api/admin/plugins/hermes/reload', {})).data.status, 'active');
    assert.deepEqual(await remoteCall('hermes.run.create', runArgs), admitted);
    assert.equal(gateway.writes().length, writesBeforeReload);
    const retired = await remoteCall('hermes.run.retire', { profile: 'default', runId: admitted.result.run_id }); assert.equal(retired.retired, true);
    const retiredPage = await remoteCall('hermes.run.events', { profile: 'default', runId: admitted.result.run_id }); assert.equal(retiredPage.coverage.reason, 'terminal_snapshot_retired');
    assert.deepEqual(await remoteCall('hermes.run.create', runArgs), admitted); assert.equal(gateway.writes().length, writesBeforeReload);
    milestones.push('loader_reload_durable_replay_and_scoped_retirement_over_peer');

    const apiToken = (await central.call('POST', '/api/tokens', { name: 'Hermes fixture operation discovery' })).data.secret;
    const tool = async (name, args) => {
      const r = await fetch(central.origin + '/mcp', { method: 'POST', headers: { authorization: `Bearer ${apiToken}`, 'content-type': 'application/json' }, body: JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'tools/call', params: { name, arguments: args } }) });
      const v = await r.json(); assert.equal(v.error, undefined); assert.notEqual(v.result.isError, true); return v.result;
    };
    const described = await tool('get_operation', { connection: remote.id, operationId: 'hermes.retention.status' });
    assert.equal(described.structuredContent.id, 'hermes.retention.status');
    const invoked = await tool('call_operation', { connection: remote.id, operationId: 'hermes.retention.status', body: { profile: 'default' } });
    assert.match(invoked.content[0].text, /HTTP 200/); assert.match(invoked.content[0].text, /immutableReceiptsPreserved/);
    milestones.push('actual_mcp_get_operation_and_call_operation_via_peer');
    // Exercise the actual Rust HTTP transport and worker, not the injected Rust fixture.
    const pocketPort=await availablePort(),pocketOrigin=`http://127.0.0.1:${pocketPort}`;
    const deviceKey='isolated-pocket-device-key-for-hermes-http-fixture';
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
    assert.equal((await fetch(pocketOrigin+'/v1/agents/sources/agent/profiles')).status,401);
    assert.equal((await pocketCall('GET','/v1/capabilities')).hermesProtocol,1);
    assert.equal((await pocketCall('GET','/v1/agents/sources/agent/profiles')).profiles[0].available,true);
    const create={opId:randomUUID(),title:'Isolated socket fixture'};
    const sessionReceipt=await pocketCall('POST','/v1/agents/sources/agent/sessions',create);
    assert.equal(sessionReceipt.status,'accepted');assert.ok(sessionReceipt.sessionId);
    const beforeReplay=gateway.writes().length;
    assert.deepEqual(await pocketCall('POST','/v1/agents/sources/agent/sessions',create),sessionReceipt);
    assert.equal(gateway.writes().length,beforeReplay);
    const listed=await pocketCall('GET','/v1/agents/sources/agent/sessions');assert.ok(listed.sessions.some(s=>s.id===sessionReceipt.sessionId));
    const runBody={opId:randomUUID(),input:'inert local mock only'};
    const runReceipt=await pocketCall('POST',`/v1/agents/sessions/${sessionReceipt.sessionId}/runs`,runBody);
    assert.equal(runReceipt.status,'accepted');assert.ok(runReceipt.runId);
    const runPath=`/v1/agents/runs/${runReceipt.runId}`;
    const livePage=await waitFor(async()=>{const p=await pocketCall('GET',runPath+'/events');return p.events?.length?p:undefined;},'rust_worker_commits_native_events',30000);
    assert.equal(livePage.events[0].event.delta,'peer-live-before-eof');
    const streamResponse=await fetch(pocketOrigin+runPath+'/stream',{headers:{Authorization:`Bearer ${deviceKey}`},signal:AbortSignal.timeout(10000)});
    assert.equal(streamResponse.status,200);const streamReader=streamResponse.body.getReader();let streamText='';
    while(!streamText.includes('peer-live-before-eof')){const part=await streamReader.read();assert.equal(part.done,false);streamText+=new TextDecoder().decode(part.value)}
    assert.match(streamText,/agent.event/);await streamReader.cancel();
    milestones.push('rust_http_auth_profile_real_session_create_exact_replay_run_and_live_sse');
    const nativeRun=runReceipt.remoteRunId;assert.equal(held.id,nativeRun);
    const nativeState=gateway.runs.get(`default:${nativeRun}`);
    nativeState.execution_generation=7;
    nativeState.pending_controls=[{kind:'approval',prompt_id:'fixture-approval',execution_generation:7,detail:{question:'Inert fixture approval'}}];
    const pending=await pocketCall('GET',runPath+'?refresh=true');assert.equal(pending.controls[0].available,true);
    const approval={opId:randomUUID(),kind:'approval',requestId:'fixture-approval',executionGeneration:7,choice:'once'};
    const answer=await pocketCall('POST',runPath+'/actions',approval);assert.equal(answer.status,'accepted');
    const afterAnswer=gateway.writes().length;
    assert.deepEqual(await pocketCall('POST',runPath+'/actions',approval),answer);assert.equal(gateway.writes().length,afterAnswer);
    await pocketCall('POST',runPath+'/actions',{...approval,opId:randomUUID()},409);assert.equal(gateway.writes().length,afterAnswer);
    nativeState.pending_controls=[{kind:'clarify',prompt_id:'fixture-question',execution_generation:8,question:'Which inert option?'}];nativeState.execution_generation=8;
    await pocketCall('GET',runPath+'?refresh=true');
    const clarify={opId:randomUUID(),kind:'clarify',requestId:'fixture-question',executionGeneration:8,answer:'Fixture only'};
    gateway.failWrite=true;const uncertain=await pocketCall('POST',runPath+'/actions',clarify);gateway.failWrite=false;assert.equal(uncertain.status,'uncertain');
    const afterUncertain=gateway.writes().length;
    assert.deepEqual(await pocketCall('POST',runPath+'/actions',clarify),uncertain);assert.equal(gateway.writes().length,afterUncertain);
    await pocketCall('POST',runPath+'/actions',{...clarify,opId:randomUUID()},409);assert.equal(gateway.writes().length,afterUncertain);
    milestones.push('real_http_generation_controls_exact_replay_and_uncertain_answer_claim');

    gateway.runs.get(`default:${nativeRun}`).status='completed';held.controller.enqueue(Buffer.from(frames([event(nativeRun,1,'run.completed')])));held.controller.close();
    await waitFor(async()=>{const r=await pocketCall('GET',runPath+'?refresh=true');return r.status==='completed'?r:undefined;},'rust_terminal_run',30000);
    const writesBeforeRestart=gateway.writes().length;
    pocket.kill('SIGTERM');await new Promise(r=>pocket.once('exit',r));pocket=await launchPocket();
    assert.deepEqual(await pocketCall('POST',`/v1/agents/sessions/${sessionReceipt.sessionId}/runs`,runBody),runReceipt);
    assert.equal(gateway.writes().length,writesBeforeRestart);
    const restored=await pocketCall('GET',runPath+'/events');assert.ok(restored.events.some(e=>e.event.delta==='peer-live-before-eof'));
    milestones.push('rust_process_restart_preserves_receipts_and_durable_event_cursor');
    result = { status: 'passed', core: release, milestones, providerWrites: 'mock_gateway_only', realModelRuns: 0 };
  } catch (error) {
    result = { status: ['EPERM', 'EACCES'].includes(error.code) ? 'blocked_socket_permission' : 'failed', core: release, milestones, errorCode: error.code ?? 'assertion_or_fixture_failure', error: String(error.message).slice(0,1500) };
    if (result.status === 'blocked_socket_permission') throw new Error('Integration fixture requires loopback sockets: sandbox denied them. Root can run npm run test:integration on the same frozen source; no escalation attempted.');
    throw error;
  }
});
