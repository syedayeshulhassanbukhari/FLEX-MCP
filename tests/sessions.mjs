// Checks what parity.mjs cannot: several sessions on one port, takeover, cancelling, timeouts and reconnects.
// Uses a fake Studio plugin on test ports only. Usage: node tests/sessions.mjs <node-server-index.js> <rust-exe>
import { spawn } from 'node:child_process';
import assert from 'node:assert/strict';
import path from 'node:path';

const [nodeServer, rust] = process.argv.slice(2).map((file) => path.resolve(file));
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const until = async (what, check, ms = 8000) => { for (const end = Date.now() + ms; ;) { const v = await check(); if (v) return v; if (Date.now() > end) throw new Error(`timed out: ${what}`); await sleep(25); } };
const children = new Set();

function server(kind, port, env = {}, cwd = undefined) {
  const child = spawn(kind === 'rust' ? rust : process.execPath, kind === 'rust' ? [] : [nodeServer], { env: { ...process.env, ROBLOX_STUDIO_PORT: String(port), ROBLOX_STUDIO_AUTH_TOKEN: 'sessions-test', ROBLOX_STUDIO_ENV_FILE: 'none', ...env }, cwd, stdio: ['pipe', 'pipe', 'pipe'] });
  children.add(child);
  let id = 0, buffer = ''; const waiting = new Map(); const s = { child, stderr: '', replies: [] };
  child.stderr.on('data', (d) => { s.stderr += d; });
  child.stdout.setEncoding('utf8'); // a character may be split across chunks
  child.stdout.on('data', (d) => { buffer += d; for (let i; (i = buffer.indexOf('\n')) >= 0; buffer = buffer.slice(i + 1)) { const m = JSON.parse(buffer.slice(0, i)); s.replies.push(m.id); waiting.get(m.id)?.(m); } });
  s.send = (m) => child.stdin.write(`${JSON.stringify({ jsonrpc: '2.0', ...m })}\n`);
  s.start = (name, args = {}) => { const n = ++id; const reply = new Promise((r) => waiting.set(n, (m) => r(m.result ?? m))); s.send({ id: n, method: 'tools/call', params: { name, arguments: args } }); return { id: n, reply }; };
  s.call = (name, args) => Promise.race([s.start(name, args).reply, sleep(20000).then(() => { throw new Error(`no reply to ${name}\n${s.stderr}`); })]);
  s.ready = new Promise((r) => { waiting.set('init', r); s.send({ id: 'init', method: 'initialize', params: { protocolVersion: '2025-06-18', capabilities: {}, clientInfo: { name: 't', version: '1' } } }); }).then(() => s.send({ method: 'notifications/initialized' }));
  s.stop = async () => { const gone = new Promise((r) => child.once('exit', r)); child.stdin.end(); await gone; };
  return s;
}

async function studio(port, answer, { peerId = 'peer:edit', role = 'edit' } = {}) {
  const base = `http://127.0.0.1:${port}`;
  const s = { seen: [], cancels: [], acks: [], statuses: [], answer };
  s.connect = async () => {
    const ready = await fetch(`${base}/ready`, { method: 'POST', body: JSON.stringify({ peerId, transportPeerId: peerId, instanceId: 'instance:abc', role, placeId: 1, placeName: 'P', dataModelName: 'P', isRunning: false, pluginVersion: '3.7.0', pluginVariant: 'full', timestamp: 1 }), headers: { 'Content-Type': 'application/json' } }).then((r) => r.json(), () => undefined);
    if (!ready?.success) return false;
    s.token = ready.transportToken;
    s.ws = new WebSocket(`ws://127.0.0.1:${port}/studio?peerId=${encodeURIComponent(peerId)}&protocolVersion=1`, { headers: { 'X-Studio-Token': ready.transportToken } });
    s.ws.onmessage = async ({ data }) => {
      const m = JSON.parse(data);
      if (m.kind === 'cancel') s.cancels.push(m); if (m.kind === 'ack') s.acks.push(m); if (m.kind === 'status') s.statuses.push(m);
      if (m.kind !== 'request') return;
      s.seen.push(m); const response = await s.answer(m); if (response !== undefined) s.reply(m.requestId, response);
    };
    return new Promise((r) => { s.ws.onopen = () => r(true); s.ws.onerror = () => r(false); });
  };
  s.reply = (requestId, response) => s.ws.send(JSON.stringify({ kind: 'response', requestId, response }));
  await until('studio connects', s.connect);
  return s;
}
const ok = (m) => ({ success: true, saw: m.data.code ?? m.endpoint });
const body = (r) => r.structuredContent;

const TESTS = {
  async 'three Rust sessions share one Studio, and one takes over when the owner closes'(port) {
    const a = server('rust', port); await a.ready;
    const b = server('rust', port), c = server('rust', port); await Promise.all([b.ready, c.ready]);
    const s = await studio(port, ok);
    const got = await Promise.all([a, b, c].flatMap((x, i) => [x.call('execute_luau', { code: `${i}a` }), x.call('execute_luau', { code: `${i}b` })]));
    assert.deepEqual(got.map((r) => body(r).saw), ['0a', '0b', '1a', '1b', '2a', '2b']);
    assert.match((await b.call('get_place_info', { instance_id: 'zz' })).content[0].text, /unrecognized_instance_id/);
    await a.stop();
    assert.equal(body(await b.call('get_connected_instances')).instances.length, 0); // b took the port at once
    await until('studio reconnects', s.connect);
    assert.equal(body(await c.call('execute_luau', { code: 'after' })).saw, 'after');
  },
  async 'a Rust session works behind a Node owner'(port) {
    const a = server('node', port); await a.ready; const b = server('rust', port); await b.ready;
    await studio(port, ok);
    assert.equal(body(await b.call('execute_luau', { code: 'x' })).saw, 'x');
    assert.equal(body(await b.call('solo_playtest', { action: 'status' })).success, true);
  },
  async 'a Node session works behind a Rust owner'(port) {
    const a = server('rust', port); await a.ready; const b = server('node', port); await b.ready;
    const s = await studio(port, ok);
    assert.equal(body(await b.call('execute_luau', { code: 'x', operation_id: 'n1' })).saw, 'x');
    assert.equal(body(await a.call('get_request_status', { request_id: 'n1' })).state, 'settled');
    // A long eval is submitted, not held open.
    s.answer = () => undefined;
    assert.match((await b.call('get_place_info', { instance_id: 'zz' })).content[0].text, /unrecognized_instance_id/);
  },
  async 'cancelling stops a read, but never a write'(port) {
    const a = server('rust', port); await a.ready; const s = await studio(port, () => undefined);
    const read = a.start('grep_scripts', { pattern: 'x' }), write = a.start('execute_luau', { code: 'w', operation_id: 'w1' });
    await until('both sent', () => s.seen.length === 2);
    for (const { id } of [read, write]) a.send({ method: 'notifications/cancelled', params: { requestId: id } });
    await until('cancel arrives', () => s.cancels.length === 1);
    const [grep, luau] = ['/api/grep-scripts', '/api/execute-luau'].map((e) => s.seen.find((m) => m.endpoint === e).requestId);
    assert.equal(s.cancels[0].requestId, grep);
    s.reply(luau, { success: true });
    assert.equal(body(await a.call('get_request_status', { request_id: 'w1', wait_ms: 2000 })).outcome, 'success');
    assert.ok(!a.replies.includes(read.id) && !a.replies.includes(write.id));
  },
  async 'a call that outlives the budget is collected later'(port) {
    const a = server('rust', port, { ROBLOX_STUDIO_MCP_RESPONSE_BUDGET_MS: '1000' }); await a.ready; const s = await studio(port, () => undefined, { peerId: 'peer:server', role: 'server' });
    const [code, wait] = await Promise.all([a.call('eval_server_runtime', { code: 'slow', timeout_s: 30 }), a.call('eval_server_runtime', { wait_until: 'x', timeout_s: 30 })]);
    for (const r of [code, wait]) assert.equal(body(r).state, 'pending');
    s.reply(body(code).requestId, { ok: true, result: 'late' });
    s.reply(s.seen.find((m) => m.data.code.includes('__mcp_thread')).requestId, { ok: true, result: 'Tyes' });
    assert.equal(body(await a.call('get_request_status', { request_id: body(code).requestId, wait_ms: 900 })).response.result, 'late');
    assert.equal(body(await a.call('get_request_status', { request_id: body(wait).requestId, wait_ms: 900 })).result.value, 'yes');
  },
  async 'a timeout reports an unknown outcome, and a late answer still settles it'(port) {
    const a = server('rust', port); await a.ready; const s = await studio(port, () => undefined, { peerId: 'peer:server', role: 'server' });
    const r = body(await a.call('eval_server_runtime', { code: 'x', timeout_s: 1, operation_id: 't1' }));
    assert.deepEqual([r.error, r.stage, r.outcome], ['request_timeout', 'dispatched', 'unknown']);
    await until('cancel arrives', () => s.cancels[0]?.reason === 'timeout');
    s.reply('t1', { ok: true, result: 'late' }); await until('ack', () => s.acks[0]?.disposition === 'accepted');
    assert.equal(body(await a.call('eval_server_runtime', { code: 'x', timeout_s: 1, operation_id: 't1' })).result, 'late');
    s.reply('t1', { ok: true }); await until('second ack', () => s.acks[1]?.disposition === 'already_settled');
    assert.equal(s.seen.length, 1);
  },
  async 'a request survives a lost connection without being sent twice'(port) {
    const a = server('rust', port); await a.ready; const s = await studio(port, () => undefined);
    const call = a.call('execute_luau', { code: 'x', operation_id: 'r1' }); await until('sent', () => s.seen.length === 1);
    s.ws.close(); await sleep(150); await until('reconnect', s.connect); await sleep(150);
    s.reply('r1', { success: true, saw: 'once' });
    assert.equal(body(await call).saw, 'once'); assert.equal(s.seen.length, 1);
    const status = body(await a.call('get_request_status', { request_id: 'r1' })); assert.ok(status.connectionLostAt <= status.connectionRestoredAt);
  },
  async 'the socket refuses wrong tokens and garbage, and large replies pass'(port) {
    const a = server('rust', port); await a.ready; const s = await studio(port, ok);
    const refused = (token) => new Promise((r) => { const ws = new WebSocket(`ws://127.0.0.1:${port}/studio?peerId=peer:edit&protocolVersion=1`, { headers: { 'X-Studio-Token': token } }); ws.onopen = () => r(false); ws.onerror = () => r(true); });
    assert.ok(await refused('wrong') && await refused('') && await refused(s.token.slice(1)));
    const big = 'é'.repeat(6_000_000); s.answer = () => ({ success: true, big });
    assert.ok(body(await a.call('execute_luau', { code: 'y'.repeat(6_000_000) })).big === big); assert.equal(s.seen.at(-1).data.code.length, 6_000_000);
    // At most four requests are outstanding on one socket; the rest wait their turn.
    s.answer = () => undefined; s.seen.length = 0; const calls = Array.from({ length: 6 }, (_, i) => a.call('execute_luau', { code: `q${i}` }));
    await sleep(300); assert.equal(s.seen.length, 4); s.answer = ok; for (const m of s.seen.slice()) s.reply(m.requestId, ok(m));
    assert.deepEqual((await Promise.all(calls)).map((r) => body(r).saw), ['q0', 'q1', 'q2', 'q3', 'q4', 'q5']);
    const closed = new Promise((r) => { s.ws.onclose = (e) => r(e.code); }); s.ws.send('garbage'); assert.equal(await closed, 1007);
  },
  async 'files are found from the folder of the session that asks'(port) {
    const a = server('rust', port); await a.ready; const b = server('rust', port, {}, path.join(import.meta.dirname, 'captures')); await b.ready;
    for (const [s, ok] of [[a, false], [b, true]]) assert.equal(body(await s.call('capture_micro_profiler', { action: 'analyze', input_path: 'mixed.gprx' })).ok === true, ok);
  },
  async 'closing the client ends the server'(port) {
    const a = server('rust', port); await a.ready; await studio(port, ok);
    assert.equal(body(await a.call('solo_playtest', { action: 'status' })).success, true);
    await a.stop(); await until('port is free', () => fetch(`http://127.0.0.1:${port}/health`).then(() => false, () => true));
  },
};

let port = 59900, failed = 0;
await Promise.all(Object.entries(TESTS).map(async ([name, test]) => {
  try { await test(port++); console.log(`ok   ${name}`); } catch (error) { failed++; console.log(`FAIL ${name}\n${error.stack}`); }
}));
for (const child of children) child.kill();
console.log(failed ? `${failed} failed` : 'all session checks passed'); process.exit(failed ? 1 : 0);
