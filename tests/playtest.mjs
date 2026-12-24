// Full playtests, simulation and imports against the original Node server and the Rust server, with a fake
// Studio whose server and clients join, stall, leave and fail. Never touches a real Studio.
// Usage: node tests/playtest.mjs <node-server-index.js> <rust-exe> [scenario filter]
// The "windows" scenario needs `cargo build --release --example fake_studio` next to the server.
import { createServer } from 'node:http';
import { spawn } from 'node:child_process';
import { copyFileSync, mkdtempSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { compare, connectPeer, normal, open } from './parity.mjs';

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const ok = (more = {}) => ({ response: { success: true, ...more }, executionOutcome: 'success' });
const dir = mkdtempSync(path.join(tmpdir(), 'rsmcp-playtest-'));
const model = path.join(dir, 'a.rbxm');
writeFileSync(model, 'rbxm!');
const web = createServer((req, res) => {
  if (req.url === '/moved') { res.writeHead(302, { Location: '/a.rbxm' }); return res.end(); }
  if (req.url !== '/a.rbxm') { res.writeHead(404); return res.end('no'); }
  res.end('rbxm from the web');
});
await new Promise((r) => web.listen(0, '127.0.0.1', r));
const site = `http://127.0.0.1:${web.address().port}`;

/** One fake Studio. `rules` answers an endpoint before the defaults do; it returns undefined to fall through. */
class Studio {
  constructor(base, rules) {
    Object.assign(this, { base, rules, seen: [], sockets: new Map(), clients: [], session: undefined, solo: undefined, joining: Promise.resolve() });
  }
  answer = (endpoint, data, role, peer) => {
    const ruled = this.rules?.(endpoint, data, role, this, peer);
    if (ruled !== undefined) return ruled;
    switch (endpoint) {
      case '/api/multiplayer-test-state': return role === 'server'
        ? ok({ clients: this.clients.map((c) => ({ peerId: c.id, role: c.role, playerPresent: c.present, heartbeatAgeMs: c.age })), players: [], playerCount: this.clients.filter((c) => c.present).length })
        : ok({ session: this.session, soloSession: this.solo });
      case '/api/start-playtest': this.play(data.mode === 'run' ? 0 : 1); return ok({ message: 'started', testId: 'solo-1' });
      case '/api/stop-playtest': this.later(() => this.stop()); return ok({ message: 'stopping' });
      case '/api/multiplayer-test-start': this.session = { phase: 'starting', testId: 'test-1', numPlayers: data.numPlayers }; this.play(data.numPlayers, 'test-1'); return ok({ testId: 'test-1' });
      case '/api/multiplayer-test-end': this.session = { ...this.session, phase: 'completed' }; this.later(() => this.stop()); return ok({ message: 'ending' });
      case '/api/multiplayer-test-add-players': this.later(async () => { for (let i = 0; i < data.numPlayers; i++) await this.client('test-1'); }); return ok();
      case '/api/multiplayer-test-leave-client': this.later(() => this.leave(role)); return ok();
      case '/api/eval-runtime': return { response: { ok: true, bridge: 'ok', output: [], result: true } };
      case '/api/execute-luau': return ok({ output: [], returnValue: data.code.includes('NetworkSettings') ? '{"applied":{"a":1}}' : undefined, luau: data.code });
      default: return ok({ endpoint, echo: data });
    }
  };
  later(work) { this.joining = this.joining.then(() => sleep(30)).then(work); }
  play(clients, group) {
    this.later(async () => {
      await this.server(group);
      for (let i = 0; i < clients; i++) await this.client(group);
    });
  }
  async join(id, role, more = {}) {
    const peer = await connectPeer(this.base, id, role, this.seen, undefined, more, this.answer);
    if (peer.ws) this.sockets.set(id, peer.ws);
    if (peer.status !== 200) throw new Error(`${id}: ${JSON.stringify(peer.body)}`);
    return peer.body;
  }
  async server(group) { await this.join('peer:server', 'server', group ? { instanceId: 'instance:server', multiplayerGroupId: group } : {}); }
  async client(group) {
    const id = `peer:c${this.clients.length + 1}`;
    const { assignedRole } = await this.join(id, 'client', { transportPeerId: 'peer:server', ...(group ? { instanceId: `instance:${id}`, multiplayerGroupId: group } : {}) });
    this.clients.push({ id, role: assignedRole, present: true, age: 5 });
  }
  async drop(id) { await fetch(`${this.base}/disconnect`, { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ peerId: id }) }); this.sockets.get(id)?.close(); this.sockets.delete(id); }
  async leave(role) { const at = this.clients.findIndex((c) => c.role === role); if (at >= 0) await this.drop(this.clients.splice(at, 1)[0].id); }
  async stop() { for (const c of this.clients.splice(0)) await this.drop(c.id); await this.drop('peer:server'); }
}

const solo = (action, more) => ['solo_playtest', { action, ...more }];
const multi = (action, more) => ['multiplayer_playtest', { action, ...more }];
const never = () => null;
const on = (...pairs) => (endpoint, data, role, studio, peer) => { for (const [match, reply] of pairs) if (endpoint.endsWith(match)) { const r = typeof reply === 'function' ? reply(data, role, studio, peer) : { response: reply }; if (r !== undefined) return r; } return undefined; };

const SCENARIOS = {
  'solo play': { calls: [solo('status'), solo('start'), solo('status'), solo('start'), solo('stop'), solo('status'), solo('stop'), solo('start', { mode: 'run', instance_id: 'instance:abc' }), solo('stop', { timeout: 5 }), solo('start', { instance_id: 'nope' }), solo('stop', { instance_id: 'nope' }), solo('status', { instance_id: 'nope' }), solo('jump')] },
  'solo refused': { rules: on(['start-playtest', { success: false, message: 'not now' }]), calls: [solo('start')] },
  'solo refused with error': { rules: on(['start-playtest', { success: false, error: 'busy', detail: 1 }]), calls: [solo('start')] },
  'solo handler crash': { rules: on(['start-playtest', () => ({ error: 'crashed', executionOutcome: 'error' })]), calls: [solo('start')] },
  'solo studio busy': { rules: on(['start-playtest', (d, r, s) => { s.solo = { testId: 'solo-1', phase: 'failed', error: 'Cannot start: previous one is still in progress' }; return ok({ testId: 'solo-1' }); }]), calls: [solo('start')] },
  'solo studio failure': { rules: on(['start-playtest', (d, r, s) => { s.solo = { testId: 'solo-1', phase: 'failed', error: 'no license' }; return ok({ testId: 'solo-1' }); }]), calls: [solo('start')] },
  'solo nobody joins': { rules: on(['start-playtest', () => ok({ testId: 'solo-1' })]), calls: [solo('start', { ready_timeout_s: 1 }), solo('status')] },
  'solo client fails evals': { rules: on(['eval-runtime', (d, role) => role === 'client-1' ? { response: { ok: false, error: 'still loading' } } : undefined]), calls: [solo('start', { timeout: 2 }), solo('stop')] },
  'solo client leaves': { rules: on(['eval-runtime', (d, role, s) => { if (role !== 'client-1') return undefined; s.later(() => s.leave('client-1')); return { response: { ok: false, error: 'closing' } }; }]), calls: [solo('start'), solo('stop')] },
  'solo stop stalls': { rules: on(['stop-playtest', () => ok({ stopSignalAccepted: true, message: 'BindToClose is running' })]), calls: [solo('start'), solo('stop', { timeout: 1 })] },
  'solo stop stalls silently': { rules: on(['stop-playtest', () => ok()]), calls: [solo('start'), solo('stop', { timeout: 1 })] },
  'solo stop refused': { rules: on(['stop-playtest', { success: false, error: 'no', requiresBuiltInMcp: true, timedOut: true }]), calls: [solo('stop'), solo('start'), solo('stop')] },
  'solo stop crash': { rules: on(['stop-playtest', () => ({ error: 'crashed', executionOutcome: 'error' })]), calls: [solo('stop'), solo('start'), solo('stop')] },
  'multiplayer': { calls: [multi('status'), multi('end'), multi('start', { numPlayers: 2, testArgs: { a: 1 } }), multi('status'), multi('start', { numPlayers: 1 }), solo('start'), multi('leave_client', { target: 'client-2' }), multi('add_players', { numPlayers: 1 }), multi('leave_client'), multi('leave_client', { target: 'client-9' }), multi('leave_client', { target: 'server' }), multi('status', { instance_id: 'instance:server-server' }), multi('end', { value: 'bye' }), multi('status'), multi('end')] },
  'multiplayer arguments': { calls: [multi('start'), multi('start', { numPlayers: 0 }), multi('start', { numPlayers: 9 }), multi('start', { numPlayers: 1.5 }), multi('add_players', { numPlayers: 1 }), multi('add_players', { numPlayers: 0 }), multi('leave_client'), multi('jump'), multi('end', { instance_id: 'nope' }), multi('status', { instance_id: 'nope' })] },
  'multiplayer refused': { rules: on(['multiplayer-test-start', { error: 'cannot', message: 'no beta' }]), calls: [multi('start', { numPlayers: 1 })] },
  'multiplayer without id': { rules: on(['multiplayer-test-start', { success: true }]), calls: [multi('start', { numPlayers: 1 })] },
  'multiplayer studio failure': { rules: on(['multiplayer-test-start', (d, r, s) => { s.session = { phase: 'failed', testId: 'test-1', error: 'previous one is still in progress' }; return ok({ testId: 'test-1' }); }]), calls: [multi('start', { numPlayers: 1 }), multi('status')] },
  'multiplayer nobody joins': { rules: on(['multiplayer-test-start', (d, r, s) => { s.session = { phase: 'starting', testId: 'test-1' }; s.later(() => sleep(3000)); s.later(() => { s.session = { phase: 'completed', testId: 'test-1' }; }); return ok({ testId: 'test-1' }); }]), calls: [multi('start', { numPlayers: 1, ready_timeout_s: 1 }), multi('status')] },
  'multiplayer only server joins': { rules: on(['multiplayer-test-start', (d, r, s) => { s.session = { phase: 'running', testId: 'test-1' }; s.play(0, 'test-1'); return ok({ testId: 'test-1' }); }]), calls: [multi('start', { numPlayers: 1, ready_timeout_s: 1 }), multi('status')] },
  'multiplayer too many join': { rules: on(['multiplayer-test-start', (d, r, s) => { s.session = { phase: 'running', testId: 'test-1' }; s.later(() => s.server('test-1')); s.later(() => Promise.all([s.client('test-1'), s.join('peer:x', 'client', { transportPeerId: 'peer:server', instanceId: 'instance:x', multiplayerGroupId: 'test-1' })])); s.later(() => sleep(700)); return ok({ testId: 'test-1' }); }], ['multiplayer-test-end', (d, r, s) => { s.later(() => s.drop('peer:x')); return undefined; }]), calls: [multi('start', { numPlayers: 1, ready_timeout_s: 5 })] },
  'multiplayer evals fail': { rules: on(['eval-runtime', (d, role) => role === 'client-1' ? { response: { ok: false, error: 'still loading' } } : undefined]), calls: [multi('start', { numPlayers: 1, timeout: 2 }), multi('end')] },
  'multiplayer client leaves early': { rules: on(['eval-runtime', (d, role, s) => { if (role !== 'client-1') return undefined; s.later(() => s.leave('client-1')); return { response: { ok: false, error: 'closing' } }; }]), calls: [multi('start', { numPlayers: 2 }), multi('end')] },
  'multiplayer end stalls': { rules: on(['multiplayer-test-end', () => ok()]), calls: [multi('start', { numPlayers: 1 }), multi('end', { timeout: 1 }), multi('status')] },
  'multiplayer end refused': { rules: on(['multiplayer-test-end', { error: 'refused', message: 'cannot end' }]), calls: [multi('start', { numPlayers: 1 }), multi('end')] },
  'multiplayer add stalls': { rules: on(['multiplayer-test-add-players', () => ok()]), calls: [multi('start', { numPlayers: 1 }), multi('add_players', { numPlayers: 2, timeout: 1 }), multi('end')] },
  'multiplayer add refused': { rules: on(['multiplayer-test-add-players', { error: 'full' }]), calls: [multi('start', { numPlayers: 1 }), multi('add_players', { numPlayers: 1 }), multi('end')] },
  'multiplayer silent client': { calls: [multi('start', { numPlayers: 2 }), (s) => { s.clients[1].age = 20000; }, multi('status'), (s) => { s.clients[1].present = false; }, multi('status'), multi('end')] },
  'multiplayer client had left': { rules: on(['leave-client', { error: 'gone' }]), calls: [multi('start', { numPlayers: 2 }), multi('leave_client', { target: 'client-2' }), (s) => { s.clients[1].present = false; }, multi('leave_client', { target: 'client-2' }), multi('end')] },
  'multiplayer leave stalls': { rules: on(['leave-client', () => ok()]), calls: [multi('start', { numPlayers: 1 }), multi('leave_client', { timeout: 1 }), multi('end')] },
  'multiplayer server vanishes': { calls: [multi('start', { numPlayers: 1 }), async (s) => { await s.stop(); }, multi('end', { timeout: 1 }), (s) => { s.session.phase = 'completed'; }, multi('end')] },
  'slow start': { env: { ROBLOX_STUDIO_MCP_RESPONSE_BUDGET_MS: '1000' }, rules: on(['start-playtest', (d, r, s) => { s.later(() => sleep(2500)); return undefined; }]), calls: [solo('start'), solo('start'), 'collect', solo('stop')] },
  'cancelled start': { rules: on(['multiplayer-test-start', (d, r, s) => { s.session = { phase: 'running', testId: 'test-1' }; s.play(0, 'test-1'); return ok({ testId: 'test-1' }); }]), calls: [['cancel', 900, ...multi('start', { numPlayers: 2 })], () => sleep(2500), multi('status')] },
  // Real processes named like Studio's, one set per server, that both servers must find and close.
  'windows': { windows: true, rules: on(['multiplayer-test-state', () => ok({ session: { phase: 'idle' } })]), calls: [multi('status'), multi('start', { numPlayers: 1 }), multi('end'), multi('status'), multi('end')] },
  'simulation': {
    calls: [solo('start'), ['set_network_profile', { profile: 'good' }], ['set_network_profile', { profile: 'poor', target: 'all-clients', overrides: { InboundNetworkJitterMs: 5 } }], ['set_network_profile', { profile: 'custom' }], ['set_network_profile', { profile: 'custom', overrides: { InboundNetworkLossPercent: 0.25, bogus: 1 } }],
      ['set_network_profile', { profile: 'custom', overrides: { InboundNetworkLossPercent: 0.25 } }], ['set_network_profile', { profile: 'great', target: 'client-7' }], ['set_network_profile', { profile: 'great', target: 'edit' }],
      ['get_simulation_state', {}], ['get_simulation_state', { include: 'network', target: 'client-1' }], ['get_simulation_state', { target: 'server' }], ['get_simulation_state', { target: 'client-4' }], ['get_simulation_state', { target: 'spectator' }], ['get_simulation_state', { include: 'deviceSimulator', target: 'all-clients' }],
      ['reset_simulation_state', {}], ['reset_simulation_state', { network: false, target: 'edit' }], ['reset_simulation_state', { network: false, deviceSimulator: false }],
      ['get_device_simulator_state', {}], ['get_device_simulator_state', { deviceId: 'iphone', includeDeviceList: false, target: 'client-1' }], ['get_device_simulator_state', { deviceId: ' ' }], ['get_device_simulator_state', { target: 'server' }], ['get_device_simulator_state', { target: 'client-3' }],
      ['set_device_simulator', {}], ['set_device_simulator', { deviceId: 'iphone', orientation: 'Portrait', resolution: { width: 10, height: 20 }, pixelDensity: 1.5, scalingMode: 'x' }], ['set_device_simulator', { stopSimulation: true }], ['set_device_simulator', { stopSimulation: true, deviceId: 'a' }],
      ['set_device_simulator', { resolution: { width: 1.5, height: 2 } }], ['set_device_simulator', { pixelDensity: 0 }], ['set_device_simulator', { deviceId: '' }], ['set_device_simulator', { target: 'all-clients', deviceId: 'a' }], ['set_device_simulator', { target: 'all', deviceId: 'a' }], ['set_device_simulator', { resolution: { width: 1 } }], solo('stop'), ['set_device_simulator', { target: 'all-clients', deviceId: 'a' }], ['set_network_profile', { profile: 'good', target: 'all-clients' }], ['get_simulation_state', { target: 'all-clients' }]],
  },
  'simulation failures': {
    rules: on(['execute-luau', (d, role) => role === 'client-1' ? { response: { success: false, error: 'no settings' } } : ok({ returnValue: 'oops' })], ['get-network-simulation-state', (d, role) => role === 'edit' ? { response: { success: false, error: 'read_failed', message: 'm', x: 1 } } : { error: 'crashed' }], ['get-device-simulator-state', { success: false, error: 'device_missing', available: ['a'] }]),
    calls: [solo('start'), ['set_network_profile', { profile: 'good' }], ['get_simulation_state', {}], ['reset_simulation_state', {}], ['get_device_simulator_state', {}], ['set_device_simulator', { deviceId: 'a' }], ['set_device_simulator', { target: 'all-clients', deviceId: 'a' }]],
  },
  'imports': {
    calls: [['import_rbxm', { source: { path: model }, parent_path: 'game.Workspace' }], ['import_rbxm', { source: { path: path.join(dir, 'none.rbxm') }, parent_path: 'game.Workspace' }], ['import_rbxm', { source: { path: dir }, parent_path: 'game.Workspace' }],
      ['import_rbxm', { source: { url: `${site}/a.rbxm` }, parent_path: 'game.Workspace', operation_id: 'i1' }], ['import_rbxm', { source: { url: `${site}/moved` }, parent_path: 'game' }], ['import_rbxm', { source: { url: `${site}/none` }, parent_path: 'game' }], ['import_rbxm', { source: { url: 'ftp://x/y' }, parent_path: 'game' }], ['import_rbxm', { source: { url: 'nonsense' }, parent_path: 'game' }],
      ['import_rbxm', { source: { base64: 'cm J4\nbSE=' }, parent_path: 'game', target: 'server' }], ['import_rbxm', { source: { base64: 'cmJ4bSF=' }, parent_path: 'game' }], ['import_rbxm', { source: { base64: '!' }, parent_path: 'game' }], ['import_rbxm', { source: { path: model, url: 'x' }, parent_path: 'game' }], ['import_rbxm', { source: { path: model, base64: 'x' }, parent_path: 'game' }], ['import_rbxm', { source: { path: 5 }, parent_path: 'game' }],
      ['import_rbxm', { parent_path: 'game' }], ['import_rbxm', { source: { path: model }, parent_path: '' }], ['import_rbxm', { source: { path: model }, parent_path: 'game', operation_id: '   ' }], ['insert_asset', { assetId: 5 }], ['insert_asset', { assetId: 0 }], ['insert_asset', { assetId: 5, parentPath: 'game.A', position: { x: 1, y: 2, z: 3 }, operation_id: 'a1' }], ['insert_asset', { assetId: 5, position: { x: 'a' } }]],
  },
};

async function play(label, port, cmd, args, scenario) {
  const { child, rpc, close, stderr } = open(label, port, cmd, args, { ...(scenario.windows ? {} : { ROBLOX_STUDIO_TEST_WINDOW_CLEANUP: '0' }), ...scenario.env });
  const windows = scenario.windows ? ['--task EditFile --localPlaceFile', '-task StartServer -localProjectFile', '-task StartClient -localProjectFile'].map((task) => spawn(fakeStudio, [...task.split(' '), path.join(dir, `${label}.rbxl`)], { env: { ...process.env, FAKE_TITLE: task.includes('Edit') ? `Fake ${label} - Roblox Studio` : 'Server' } })) : [];
  const studio = new Studio(`http://127.0.0.1:${port}`, scenario.rules);
  const results = {}; let id;
  try {
    await rpc('initialize', { protocolVersion: '2025-06-18', capabilities: {}, clientInfo: { name: 'playtest', version: '1' } });
    child.stdin.write(`${JSON.stringify({ jsonrpc: '2.0', method: 'notifications/initialized' })}\n`);
    if (windows.length) await sleep(500);
    await studio.join('peer:edit', 'edit', windows.length ? { placeName: `Fake ${label}`, dataModelName: `Fake ${label}` } : {});
    for (const [index, step] of scenario.calls.entries()) {
      if (typeof step === 'function') { await step(studio); continue; }
      studio.seen.length = 0;
      let [name, args2] = step;
      if (step === 'collect') [name, args2] = ['get_request_status', { request_id: id, wait_ms: 20000 }];
      if (name === 'cancel') {
        void rpc('tools/call', { name: step[2], arguments: step[3] }).catch(() => {});
        await sleep(step[1]); child.stdin.write(`${JSON.stringify({ jsonrpc: '2.0', method: 'notifications/cancelled', params: { requestId: 2 } })}\n`);
        continue;
      }
      let { result, error } = await rpc('tools/call', { name, arguments: args2 });
      id = result?.structuredContent?.requestId ?? id;
      // A pending slow job answers within its budget; ask again until it settles.
      while (step === 'collect' && result?.structuredContent?.state === 'pending') ({ result, error } = await rpc('tools/call', { name, arguments: args2 }));
      await studio.joining;
      // How often a server polls depends on timing; what else it asks does not.
      const asked = studio.seen.filter((r) => !/test-state|eval-runtime/.test(r.endpoint)).map(({ endpoint, target, data }) => ({ endpoint, target, data }));
      results[`${index} ${name} ${step === 'collect' ? step : JSON.stringify(args2)}`] = { reply: result ?? { rpcError: error }, asked: asked.sort((a, b) => a.target.localeCompare(b.target)) };
    }
    const done = normal(results);
    return windows.length ? { ...done, survivors: windows.map((w) => w.exitCode === null) } : done;
  } catch (error) {
    return { ...normal(results), failed: `${error.message}\n${stderr()}` };
  } finally { for (const ws of studio.sockets.values()) ws.close(); close();
    for (const w of windows) w.kill();
  }
}

const [nodeServer, rustExe, filter] = process.argv.slice(2);
const names = Object.keys(SCENARIOS).filter((n) => !filter || n.includes(filter));
const all = [{}, {}];
const fakeStudio = path.join(dir, 'RobloxStudioBeta.exe');
if (names.includes('windows')) copyFileSync(path.join(path.dirname(rustExe), 'examples', 'fake_studio.exe'), fakeStudio);
let next = 0;
// A few at a time: each scenario runs two servers of its own.
await Promise.all(Array.from({ length: 6 }, async () => {
  while (next < names.length) {
    const index = next++, name = names[index], port = Number(process.env.PARITY_PORT ?? 59300) + index * 2;
    const runs = await Promise.all([play('node', port, process.execPath, [nodeServer], SCENARIOS[name]), play('rust', port + 1, rustExe, [], SCENARIOS[name])]);
    runs.forEach((run, i) => { for (const [key, value] of Object.entries(run)) all[i][`${name}: ${key}`] = value; });
  }
}));
web.close();
if (process.env.PARITY_OUT) writeFileSync(process.env.PARITY_OUT, JSON.stringify(all, null, 1));
process.exitCode = compare(...all) ? 0 : 1;
