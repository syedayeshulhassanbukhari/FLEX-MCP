// Compares manage_instance with the original server. Both start copies of examples/fake_studio.rs, use a register and
// a temp folder of their own, and close only what they started: a real Studio that is open is never touched.
// For that reason closing a connected Studio that no server started is not tried here.
// Usage: node tests/instances.mjs <node-server-index.js> <debug build of the Rust server> [filter]
// Needs `cargo build --examples`.
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { copyFileSync, existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, utimesSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { fakeWeb } from './fake-web.mjs';
import { compare, connectPeer, normal, open } from './parity.mjs';

const [nodeServer, rustExe, filter = ''] = process.argv.slice(2);
const root = mkdtempSync(path.join(tmpdir(), 'rsmcp-instances-'));
const studio = path.join(root, 'RobloxStudioBeta.exe');
copyFileSync(path.join(path.dirname(rustExe), 'examples', 'fake_studio.exe'), studio);
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const until = async (what, check, ms = 30000) => { for (const end = Date.now() + ms; Date.now() < end; await sleep(50)) { const found = await check(); if (found) return found; } throw new Error(`never happened: ${what}`); };
const runs = (pid) => { try { process.kill(pid, 0); return true; } catch { return false; } };
const started = new Set();

/** One server with its own folders. `s.call` returns the JSON a tool answered. */
async function serve(kind, port, name, env = {}, web, shared) {
  const dir = shared ?? path.join(root, `${name.replaceAll(' ', '-')}-${kind}`), register = path.join(dir, 'register');
  mkdirSync(path.join(dir, 'temp'), { recursive: true }); mkdirSync(path.join(dir, 'work'), { recursive: true });
  const all = { ROBLOXSTUDIO_MCP_MANAGED_INSTANCE_REGISTRY_DIR: register, TEMP: path.join(dir, 'temp'), TMP: path.join(dir, 'temp'), ROBLOX_STUDIO_EXE: studio, FAKE_REMOVED: 'still here', ...(web ? { ROBLOX_STUDIO_TEST_WEB: web.url } : {}), ...env };
  const s = kind === 'node' ? open('node', port, process.execPath, [...(web ? ['--import', new URL('./fake-web.mjs', import.meta.url).href] : []), nodeServer], all) : open('rust', port, rustExe, [], all);
  await s.rpc('initialize', { protocolVersion: '2025-06-18', capabilities: {}, clientInfo: { name: 'instances', version: '1' } });
  s.child.stdin.write(`${JSON.stringify({ jsonrpc: '2.0', method: 'notifications/initialized' })}\n`);
  const sockets = [];
  s.raw = async (args) => { const reply = await s.rpc('tools/call', { name: 'manage_instance', arguments: args }); return reply.result ?? { rpcError: reply.error }; };
  s.call = async (args) => { const reply = await s.raw(args); const body = reply.structuredContent ?? reply; for (const one of [body, ...(body.managed instanceof Array ? body.managed : [])]) if (one.pid) started.add(one.pid); return body; };
  s.launch = (more) => s.call({ action: 'launch', ...more });
  s.direct = async (args) => { const reply = await fetch(`http://127.0.0.1:${port}/mcp/manage_instance`, { method: 'POST', headers: { 'Content-Type': 'application/json', 'X-MCP-Auth': 'parity-test-token' }, body: JSON.stringify(args) }); return { status: reply.status, body: await reply.json() }; };
  s.plugin = async (placeName, more = {}, version) => { const peer = await connectPeer(`http://127.0.0.1:${port}`, `peer:${more.instanceId ?? 'a'}`, 'edit', [], version, { instanceId: 'instance:one', placeName, dataModelName: placeName, placeId: 0, ...more }); if (peer.ws) sockets.push(peer.ws); return peer; };
  s.baseplate = () => until('a baseplate file', () => { const at = path.join(dir, 'temp', 'robloxstudio-mcp-baseplates'); return existsSync(at) && readdirSync(at).find((f) => f.endsWith('.rbxl')); });
  s.files = () => readdirSync(register).filter((f) => !f.startsWith('events-')).sort();
  s.record = (id) => JSON.parse(readFileSync(path.join(register, `${id}.json`), 'utf8'));
  s.end = () => { for (const ws of sockets) ws.close(); s.close(); };
  return Object.assign(s, { dir, register, work: path.join(dir, 'work') });
}

const id = (n) => `00000000-0000-4000-8000-00000000000${n}`;
const report = async (file) => (await until('the report', () => existsSync(file) && readFileSync(file, 'utf8'))).split('\n');
const SCENARIOS = {
  'wrong arguments': async (s) => {
    const out = {}, file = 'C:/none/a.rbxl';
    const calls = [
      {}, { action: 'nope' }, { action: 'status', instance_id: 'a', launch_id: 'b' }, { action: 'launch' }, { action: 'launch', source: 'local_file' }, { action: 'launch', source: 'published_place' }, { action: 'launch', source: 'published_place', place_id: 0 },
      { action: 'launch', source: 'place_revision', place_id: 5 }, { action: 'launch', source: 'local_file', local_place_file: file, studio_executable: '' }, { action: 'launch', source: 'local_file', local_place_file: file, studio_working_directory: ' ' },
      { action: 'launch', source: 'local_file', local_place_file: file, timeout_ms: -1 }, { action: 'launch', source: 'local_file', local_place_file: file, require_process_identity: 1 },
      ...[{ set: { '1a': 'x' } }, { set: { A: 5 } }, { set: 5 }, { remove: ['a b'] }, { remove: [5] }, { remove: 'A' }, { more: 1 }, 5, { set: { A: 'x\0' } }].map((process_environment) => ({ action: 'launch', source: 'local_file', local_place_file: file, process_environment })),
      { action: 'authorize' }, { action: 'complete' }, { action: 'authorize', launch_id: id(1) }, { action: 'complete', launch_id: id(1) }, { action: 'status', launch_id: id(1) }, { action: 'status', instance_id: 'instance:x' }, { action: 'close', launch_id: id(1) }, { action: 'close', instance_id: 'instance:x' },
      { action: 'close' }, { action: 'status' }, { action: 'list_place_versions', place_id: 3 }, { action: 'status', extra: 1 },
    ];
    for (const args of calls) out[JSON.stringify(args)] = { mcp: await s.raw(args), direct: await s.direct(args) };
    // The original shows PowerShell's own error text here.
    const missing = await s.raw({ action: 'launch', source: 'baseplate', studio_executable: path.join(s.dir, 'none', 'RobloxStudioBeta.exe') });
    return { ...out, missing: [missing.isError, missing.structuredContent.error], left: [s.files(), readdirSync(path.join(s.dir, 'temp', 'robloxstudio-mcp-baseplates'))] };
  },
  'a baseplate that connects': async (s) => {
    const file = path.join(s.dir, 'report.txt'), launch = s.launch({ source: 'baseplate', studio_working_directory: s.work, process_environment: { set: { FAKE_REPORT: file, FAKE_KEPT: 'a "b" é \\' }, remove: ['FAKE_REMOVED'] } });
    const place = await s.baseplate(), told = await report(file);
    await s.plugin('Other place', { instanceId: 'instance:other' });
    await sleep(700);
    await s.plugin(place);
    const opened = await launch, health = await (await fetch(`http://127.0.0.1:${s.port}/health`)).json();
    const byLaunch = await s.call({ action: 'status', launch_id: opened.launch_id }), byInstance = await s.call({ action: 'status', instance_id: 'instance:one' }), other = await s.call({ action: 'status', instance_id: 'instance:other' });
    const all = await s.call({ action: 'status' }), stored = s.record(opened.launch_id), direct = await s.direct({ action: 'status', launch_id: opened.launch_id });
    assert.ok(runs(opened.pid));
    const closed = await s.call({ action: 'close', instance_id: 'instance:one' });
    assert.ok(!runs(opened.pid));
    const after = [await s.call({ action: 'status', launch_id: opened.launch_id }), await s.call({ action: 'close', launch_id: opened.launch_id }), await s.call({ action: 'close', instance_id: 'instance:one' }), await s.call({ action: 'status' })];
    return { told, opened, byLaunch, byInstance, other, all, stored, direct, closed, after, capabilities: health.capabilities, left: readdirSync(path.join(s.dir, 'temp', 'robloxstudio-mcp-baseplates')), record: s.record(opened.launch_id) };
  },
  'files that connect later': async (s) => {
    const one = path.join(s.dir, 'My place.rbxl'), two = path.join(s.dir, 'two.rbxl'), file = path.join(s.dir, 'report.txt');
    const first = await s.launch({ source: 'local_file', local_place_file: one, wait_for_connection: false, process_environment: { set: { FAKE_REPORT: file } } }), second = await s.launch({ source: 'local_file', local_place_file: two, wait_for_connection: false });
    const told = await report(file), many = await s.call({ action: 'close' });
    many.managed.sort((a, b) => a.local_place_file.localeCompare(b.local_place_file));
    await s.plugin('My place.rbxl');
    const joined = await s.call({ action: 'status', launch_id: first.launch_id }), closed = await s.call({ action: 'close', launch_id: first.launch_id });
    const only = await s.call({ action: 'close' });
    return { first, second, told, many, joined, closed, only, alive: [first, second].map((l) => runs(l.pid)) };
  },
  'no connection': async (s) => {
    const launch = await s.launch({ source: 'baseplate', timeout_ms: 1500 });
    const waiting = s.launch({ source: 'local_file', local_place_file: path.join(s.dir, 'old.rbxl'), timeout_ms: 5000 });
    await until('the second launch', () => s.files().filter((f) => f.endsWith('.json')).length > 1);
    const refused = await s.plugin('old.rbxl', { instanceId: 'instance:old' }, '3.6.0');
    const late = await s.launch({ source: 'local_file', local_place_file: path.join(s.dir, 'late.rbxl'), timeout_ms: 1000, wait_for_connection: false });
    await sleep(1500);
    return { launch, refused: refused.status, rejected: await waiting, late: await s.call({ action: 'status', launch_id: late.launch_id }), alive: runs(launch.pid), lateRuns: runs(late.pid), closed: await s.call({ action: 'close', launch_id: late.launch_id }) };
  },
  'Studio ends by itself': async (s) => {
    const launch = s.launch({ source: 'local_file', local_place_file: path.join(s.dir, 'gone.rbxl') });
    const stored = await until('the record', () => existsSync(s.register) && s.files().find((f) => f.endsWith('.json')));
    const { nativeProcessId } = s.record(stored.replace('.json', ''));
    process.kill(nativeProcessId);
    const failed = await launch, second = await s.launch({ source: 'local_file', local_place_file: path.join(s.dir, 'gone too.rbxl'), wait_for_connection: false });
    await s.plugin('gone too.rbxl');
    await s.call({ action: 'status', launch_id: second.launch_id });
    process.kill(second.pid); await until('it has ended', () => !runs(second.pid));
    return { failed, after: await s.call({ action: 'close', launch_id: second.launch_id }) };
  },
  'exact process': async (s) => {
    const file = path.join(s.dir, 'report.txt'), step = (action, launch_id) => s.call({ action, launch_id });
    const held = await s.launch({ source: 'baseplate', require_process_identity: true, process_environment: { set: { FAKE_REPORT: file } } });
    const early = await step('complete', held.launch_id), waiting = await step('status', held.launch_id);
    await sleep(500);
    assert.ok(runs(held.pid) && !existsSync(file));
    const steps = [await step('authorize', held.launch_id), await step('authorize', held.launch_id)], told = await report(file);
    steps.push(await step('complete', held.launch_id), await step('complete', held.launch_id), await step('authorize', held.launch_id));
    await s.plugin(await s.baseplate());
    steps.push(await step('status', held.launch_id), await step('close', held.launch_id), await step('complete', held.launch_id));
    const unused = await s.launch({ source: 'baseplate', require_process_identity: true }), dropped = await step('close', unused.launch_id);
    const authorized = await s.launch({ source: 'baseplate', require_process_identity: true });
    steps.push(await step('authorize', authorized.launch_id), await step('close', authorized.launch_id));
    const last = await s.launch({ source: 'baseplate', require_process_identity: true });
    assert.ok(runs(last.pid) && !runs(unused.pid) && !runs(authorized.pid) && !runs(held.pid));
    s.child.kill();
    await until('the held Studio ends with its server', () => !runs(last.pid), 10000);
    return { held, early, waiting, told, steps, unused, dropped };
  },
  'a register with leftovers': async (s) => {
    const boot = JSON.parse(readFileSync(path.join(root, 'boot.json'), 'utf8')), now = Date.now(), base = { version: 1, source: 'local_file', exe: studio, args: [], launchedAt: now - 60000, bootId: boot, state: 'launching', ownerPid: 4, processAuthorizationState: 'released' };
    const put = (n, value) => writeFileSync(path.join(s.register, `${id(n)}.json`), typeof value === 'string' ? value : JSON.stringify({ recordId: id(n), ...value }));
    const orphan = spawn(studio, [], { stdio: 'ignore' }), foreign = spawn(studio, [], { stdio: 'ignore' });
    started.add(orphan.pid).add(foreign.pid);
    const time = await until('the start time', () => startTime(orphan.pid));
    mkdirSync(s.register, { recursive: true });
    put(1, { ...base, bootId: 'earlier' }); put(2, '{'); put(3, { ...base, version: 2, recordId: id(3) }); put(4, { ...base, closedAt: now - 25 * 3600e3, exitedAt: now - 25 * 3600e3 }); put(5, { ...base, closedAt: now - 1000 }); put(6, '{"version":1}');
    put(7, { ...base, ownerPid: 999999, processAuthorizationState: 'pending', nativeProcessId: orphan.pid, nativeProcessStartedAt: time, spawnPid: orphan.pid });
    put(8, { ...base, nativeProcessId: foreign.pid, nativeProcessStartedAt: '123456789', spawnPid: foreign.pid, instanceId: 'instance:reused' });
    writeFileSync(path.join(s.register, 'events-2020-01-01.jsonl'), '{}\n');
    // A lock whose holder has gone.
    mkdirSync(path.join(s.register, '.lock')); writeFileSync(path.join(s.register, '.lock', 'owner.json'), JSON.stringify({ pid: 999999, token: 'x', createdAt: 1 }));
    // Baseplate copies: one old, one new, one that is not ours.
    const temp = path.join(s.dir, 'temp', 'robloxstudio-mcp-baseplates'); mkdirSync(temp, { recursive: true });
    for (const name of ['Baseplate-999999-1.rbxl', 'Baseplate-999999-2.rbxl', 'Other.rbxl']) writeFileSync(path.join(temp, name), 'x');
    for (const name of ['Baseplate-999999-1.rbxl', 'Other.rbxl']) utimesSync(path.join(temp, name), new Date(now - 2 * 86400e3), new Date(now - 2 * 86400e3));
    const status = await s.call({ action: 'status' }), files = s.files(), rows = Object.fromEntries([1, 3, 5, 7, 8].map((n) => [n, s.record(id(n))]));
    rows[1] = [rows[1].state, rows[1].failureReason, 'closedAt' in rows[1]];
    const alive = [runs(orphan.pid), runs(foreign.pid)];
    const events = readdirSync(s.register).filter((f) => f.startsWith('events-')).flatMap((f) => readFileSync(path.join(s.register, f), 'utf8').trim().split('\n').map((l) => JSON.parse(l))).map(({ ts, ...e }) => e).sort((a, b) => JSON.stringify(a).localeCompare(JSON.stringify(b)));
    const next = await s.launch({ source: 'baseplate', wait_for_connection: false }), places = readdirSync(temp).filter((f) => !f.includes(next.local_place_file.split('\\').at(-1)));
    await s.call({ action: 'close', launch_id: next.launch_id });
    return { status, files, rows, alive, events, places };
  },
  'published places': { web: true, env: { ROBLOX_OPEN_CLOUD_API_KEY: 'key-a' }, run: async (s, web) => {
    const file = path.join(s.dir, 'report.txt'), more = { wait_for_connection: false, process_environment: { set: { FAKE_REPORT: file } } };
    const launch = s.launch({ source: 'place_revision', place_id: 9.7, place_version: 3, process_environment: { set: { FAKE_REPORT: file } } }), revision = await report(file);
    await s.plugin('Any name', { placeId: 9 });
    const opened = await launch, closed = await s.call({ action: 'close' });
    const wrong = [await s.launch({ source: 'published_place', place_id: 404 }), await s.launch({ source: 'published_place', place_id: 5 })];
    const place = await s.launch({ source: 'published_place', place_id: 12, ...more, process_environment: { set: { FAKE_REPORT: `${file}2` } } }), published = await report(`${file}2`);
    await s.plugin('Another', { placeId: 13, instanceId: 'instance:13' });
    const waiting = await s.call({ action: 'status', launch_id: place.launch_id });
    await s.plugin('Right', { placeId: 12, instanceId: 'instance:12' });
    const joined = await s.call({ action: 'status', instance_id: 'instance:12' }), ended = await s.call({ action: 'close', instance_id: 'instance:12' });
    web.log.length = 0;
    const versions = [];
    for (const args of [{ place_id: 3 }, { place_id: 3, max_page_size: 900, page_token: 'p2' }, { place_id: 3, max_page_size: -2.5 }, { place_id: 403 }, {}]) versions.push(await s.call({ action: 'list_place_versions', ...args }));
    return { revision, opened, closed, wrong, published, waiting, joined, ended, versions, web: web.log };
  } },
};

/** The creation time of a process, as the servers write it. */
const startTime = (pid) => new Promise((resolve) => { let text = ''; const shell = spawn('powershell.exe', ['-NoProfile', '-Command', `(Get-Process -Id ${pid}).StartTime.ToUniversalTime().ToFileTimeUtc()`]); shell.stdout.on('data', (d) => { text += d; }); shell.on('close', () => resolve(text.trim())); });

// Values that differ between two runs.
const clean = (value, dir) => JSON.parse(JSON.stringify(normal(JSON.parse(JSON.stringify(value).replaceAll(JSON.stringify(dir).slice(1, -1), '<dir>').replaceAll(JSON.stringify(root).slice(1, -1), '<root>')
  // How often it looked is a matter of timing.
  .replace(/("consecutive(?:_confirmed_misses|ConfirmedMisses)":)\d+/g, '$10').replace(/("bootId":)"[^"]+"/g, '$1"<boot>"')
  .replace(/Baseplate-\d+-\d+/g, 'Baseplate-<n>')
  .replace(/("(?:launch_id|recordId)":)"(?!00000000)[^"]+"/g, '$1"<id>"').replace(/(Launch )[0-9a-f-]{36}/g, '$1<id>')
  .replace(/("(?:pid|nativeProcessId|spawnPid|ownerPid|launchedAt|attachedAt|connectionDeadlineAt|failedAt|exitedAt|closedAt|lastProcessObservationAt|lastSuccessfulProcessObservationAt|firstConfirmedMissAt)":)\d+/g, '$10')
  .replace(/("(?:process_started_at_file_time|nativeProcessStartedAt|last_process_observation_at|last_successful_process_observation_at|launched_at|connected_at|failed_at|exited_at)":)"[^"]+"/g, '$1"<time>"')))));

// The original cannot list processes while any Studio process ends, which other scenarios here cause all the time,
// and on a busy computer its check through PowerShell times out.
const DISTURBED = /Command failed: powershell|Timed out verifying Studio process/;
async function play(kind, name, port, attempt = 1) {
  const scenario = SCENARIOS[name], run = scenario.run ?? scenario, web = scenario.web ? await fakeWeb() : undefined;
  const s = await serve(kind, port, `${name} ${attempt}`, scenario.env, web); s.port = port;
  let out, problem;
  try { out = clean(await run(s, web), s.dir); } catch (error) { problem = `${name} on ${kind}: ${error.stack}\n${s.stderr()}`; } finally { s.end(); web?.close(); }
  if (kind === 'node' && attempt < 4 && (problem || DISTURBED.test(JSON.stringify(out)))) { console.log(`     again on the original: ${name}`); await sleep(500); return play(kind, name, port, attempt + 1); }
  if (problem) console.log(problem);
  return out ?? { stopped: kind };
}

/** Launches of one server are found and closed by the other, through the register they share. */
async function shared(from, to, port) {
  const dir = path.join(root, `shared-${from}`), one = await serve(from, port, 'x', {}, undefined, dir), two = await serve(to, port + 1, 'x', {}, undefined, dir);
  try {
    const launch = await one.launch({ source: 'baseplate', wait_for_connection: false });
    const status = await two.call({ action: 'status', launch_id: launch.launch_id });
    assert.deepEqual([status.pid, status.state, status.process_running], [launch.pid, 'launching', true]);
    assert.equal((await two.call({ action: 'status' })).managed.length, 1);
    assert.equal((await two.call({ action: 'close', launch_id: launch.launch_id })).close_status, 'closed');
    assert.ok(!runs(launch.pid));
    const after = await one.call({ action: 'status', launch_id: launch.launch_id });
    assert.equal(after.process_running, false);
    // Neither may end what the other still holds.
    const held = await one.launch({ source: 'baseplate', require_process_identity: true });
    await two.call({ action: 'status' });
    assert.ok(runs(held.pid));
    assert.match(JSON.stringify(await two.call({ action: 'authorize', launch_id: held.launch_id })), /is not retained by this broker process/);
    assert.equal((await one.call({ action: 'authorize', launch_id: held.launch_id })).process_authorized, true);
    assert.equal((await one.call({ action: 'close', launch_id: held.launch_id })).close_status, 'closed');
  } finally { one.end(); two.end(); }
}

/** A session that does not own the port lets the owner launch, with its own relative paths and its own API key. */
async function forwarded(port) {
  const web = await fakeWeb(), dir = path.join(root, 'forwarded'), owner = await serve('rust', port, 'x', { ROBLOX_OPEN_CLOUD_API_KEY: 'key-owner' }, web, dir), second = await serve('rust', port, 'x', { ROBLOX_OPEN_CLOUD_API_KEY: 'key-second' }, web, dir);
  try {
    const launch = await second.launch({ source: 'local_file', local_place_file: 'some.rbxl', wait_for_connection: false });
    assert.equal(launch.local_place_file, path.resolve('some.rbxl'));
    assert.equal(owner.record(launch.launch_id).ownerPid, owner.child.pid);
    assert.equal((await second.call({ action: 'close', launch_id: launch.launch_id })).close_status, 'closed');
    await second.call({ action: 'list_place_versions', place_id: 3 });
    assert.equal(web.log.at(-1).key, 'key-second');
  } finally { second.end(); owner.end(); web.close(); }
}

let port = Number(process.env.PARITY_PORT ?? 61200), failed = false;
const names = Object.keys(SCENARIOS).filter((n) => n.includes(filter)), results = { node: {}, rust: {} };
const flat = (name, out) => Object.fromEntries(Object.entries(out).map(([k, v]) => [`${name}: ${k}`, v]));
// The start time of this computer, as the original writes it.
await new Promise((resolve) => { let text = ''; const shell = spawn('powershell.exe', ['-NoProfile', '-Command', '(Get-CimInstance Win32_OperatingSystem).LastBootUpTime.ToUniversalTime().ToString("o")']); shell.stdout.on('data', (d) => { text += d; }); shell.on('close', () => { writeFileSync(path.join(root, 'boot.json'), JSON.stringify(text.trim())); resolve(); }); });
const check = async (what, work) => { try { await work(); console.log(`ok   ${what}`); } catch (error) { failed = true; console.log(`FAIL ${what}\n${error.stack}`); } };
await Promise.all(names.flatMap((name) => ['node', 'rust'].map(async (kind) => { Object.assign(results[kind], flat(name, await play(kind, name, port++))); })));
if (!filter) { // One after the other, because the original is disturbed by any Studio that ends.
  await check('the original closes what the Rust server started', () => shared('rust', 'node', (port += 2) - 2));
  await check('the Rust server closes what the original started', () => shared('node', 'rust', (port += 2) - 2));
  await check('a second session launches through the owner', () => forwarded(port++));
}
if (process.env.PARITY_OUT) writeFileSync(process.env.PARITY_OUT, JSON.stringify(results, null, 1));
const same = compare(results.node, results.rust);
const left = [...started].filter(runs);
for (const pid of left) process.kill(pid); // only programs this test started
if (left.length) console.log(`stopped ${left.length} stand-ins that were still open`);
process.exit(same && !failed ? 0 : 1);
