// Runs the same calls against the original Node server and the Rust server through a fake Studio plugin,
// then compares every MCP reply and every request that reached the plugin. Never touches a real Studio.
// Usage: node tests/parity.mjs <node-server-index.js> [rust-exe] [server flags]
import { spawn } from 'node:child_process';
import { isDeepStrictEqual } from 'node:util';
import { existsSync, mkdtempSync, readFileSync, readdirSync, statSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { pathToFileURL } from 'node:url';
import { topology } from './topology.mjs';

const TOKEN = 'parity-test-token';
// The skills come from the installed Studio. Naming it skips the original's check for an unfinished update.
const versions = path.join(process.env.LOCALAPPDATA ?? '', 'Roblox', 'Versions');
const STUDIO = (existsSync(versions) ? readdirSync(versions) : []).map((v) => path.join(versions, v, 'RobloxStudioBeta.exe')).filter((exe) => existsSync(exe)).sort((a, b) => statSync(b).mtimeMs - statSync(a).mtimeMs)[0];
const PORT = Number(process.env.PARITY_PORT ?? 59851);
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const outDir = mkdtempSync(path.join(tmpdir(), 'rsmcp-parity-'));

// What the fake Studio answers. Throwing `undefined` never happens; null means "do not answer".
function studio(endpoint, data, target, peerId, seen = []) {
  switch (endpoint) {
    case '/api/place-info': return { response: { placeName: 'Fake', placeId: 1, gameId: 7, pluginVersion: 'stripped', nested: { pluginVersion: 'kept' } } };
    case '/api/search-objects': return { response: { results: [{ path: 'game.Workspace.A', name: 'A', className: 'Part' }], count: 1, truncated: true, maxResults: 1, path: 'game', query: data.query ?? '', searchType: data.searchType } };
    case '/api/project-structure': return { response: data.path ? { path: 'game.Workspace', name: 'Workspace', className: 'Workspace', children: [{ path: 'game.Workspace["a.b"]', name: 'a.b', className: 'Folder', childCount: 3, hasMore: true }, { path: 'game.Workspace.S', name: 'S', className: 'Script', enabled: false, hasSource: true }] } : { type: 'service_overview', timestamp: 1, note: "Use path parameter to explore specific locations (e.g., 'game.ServerScriptService')", services: [{ path: 'game.Workspace', name: 'Workspace', className: 'Workspace', childCount: 2, hasChildren: true }] } };
    case '/api/get-script-source': return data.instancePath === 'game.Missing' ? { response: { error: 'Instance not found', pathWarning: 'w' } } : { response: { instancePath: data.instancePath, className: 'Script', lineCount: 2, revision: 'r1', numberedSource: '1: local x = 1\n2:   return x', source: 'x', isPartial: data.startLine !== undefined, startLine: data.startLine ?? 1, endLine: data.endLine ?? 2, enabled: false } };
    case '/api/grep-scripts': return { response: { pattern: data.pattern, totalMatches: 2, scriptsSearched: 3, scriptsMatched: 1, truncated: false, options: { filesOnly: false, caseSensitive: false, usePattern: false, contextLines: 1, maxResults: 100, maxResultsPerScript: 0 }, results: [{ instancePath: 'game.S', name: 'S', className: 'Script', matches: [{ line: 2, column: 1, text: 'b', before: ['a'], after: ['c'] }, { line: 3, column: 1, text: 'c', before: ['b'], after: ['d'] }] }] } };
    case '/api/execute-luau':
      if (data.code === 'fail') return { response: { success: false, error: 'boom', output: [] }, executionOutcome: 'error' };
      if (data.code === 'transport-error') return { error: 'handler crashed', executionOutcome: 'error' };
      if (data.code === 'raw-error') return { error: 'plain failure' };
      return { response: { success: true, message: 'Code executed successfully', output: [], returnValue: '42 é "q"' }, executionOutcome: 'success' };
    case '/api/eval-runtime':
      if (data.code.includes('__mcp_thread')) {
        if (data.code.includes('never(')) return { response: { ok: false, bridge: 'ok', error: 'x:1: Expected identifier' } };
        const polls = seen.filter((m) => m.data?.code?.includes('__mcp_thread') && !m.data.code.includes('never(')).length; // counted for each server
        return { response: { ok: true, bridge: 'ok', output: [], result: polls % 3 === 0 ? 'Ttrue' : 'Ffalse' } };
      }
      return { response: { ok: true, bridge: 'ok', output: [], result: `ran on ${target}` } };
    case '/api/get-runtime-logs': return { response: { entries: [{ seq: 1, ts: target === 'edit' ? 2 : 1, message: target }], totalDropped: 1, nextSince: 5 } };
    case '/api/get-memory-breakdown': return target === 'server' ? { response: { error: 'nope' } } : { response: { total: 5 } };
    case '/api/export-rbxm': return { response: { base64: Buffer.from('rbxm!').toString('base64'), instance_count: 1 } };
    case '/api/capture-script-profiler': return { response: { ok: true, functions: [], raw_json: '{"a":1}' } };
    default: return { response: { success: true, endpoint, echo: data } };
  }
}

const S = 'game.ServerScriptService.S';
const CALLS = [
  ['get_connected_instances', {}], ['get_place_info', {}], ['get_place_info', { instance_id: 'nope' }], ['get_place_info', { bogus: 1 }],
  ['search_objects', { query: 'A' }], ['search_objects', { query: 'A', searchType: 'class', maxResults: 1 }], ['search_objects', { query: 5 }],
  ['get_project_structure', {}], ['get_project_structure', { path: 'game.Workspace', maxDepth: 2 }], ['get_project_structure', { maxDepth: 0 }],
  ['get_instance_properties', { instancePath: S }], ['get_instance_properties', {}], ['get_attributes', { instancePath: S }],
  ['get_script_source', { instancePath: S }], ['get_script_source', { instancePath: S, line_range: '1-2' }], ['get_script_source', { instancePath: S, line_range: 'x' }],
  ['get_script_source', { instancePath: S, line_range: '-5' }], ['get_script_source', { instancePath: 'game.Missing' }],
  ['set_script_source', { instancePath: S, source: 'x' }], ['set_script_source', { instancePath: S, source: '', expected_revision: 'r' }], ['set_script_source', { instancePath: S }],
  ['edit_script_lines', { instancePath: S, old_string: 'a', new_string: 'b' }], ['edit_script_lines', { instancePath: S, old_string: 'a', new_string: 'b', line_range: '4' }],
  ['edit_script_lines', { instancePath: S, old_string: 'a', new_string: 'b', line_range: '4-6' }],
  ['edit_script_lines', { instancePath: S, edits: [{ old_string: 'a', new_string: 'b' }, { old_string: 'c', new_string: 'd', line_range: '9' }], expected_revision: 'r', dry_run: true }],
  ['edit_script_lines', { instancePath: S, edits: [], old_string: 'a' }], ['edit_script_lines', { instancePath: S }],
  ['insert_script_lines', { instancePath: S, afterLine: 0, newContent: 'q' }], ['insert_script_lines', { instancePath: S, newContent: 'q', expected_revision: 'r' }],
  ['delete_script_lines', { instancePath: S, line_range: '2-3' }], ['delete_script_lines', { instancePath: S, line_range: '2-' }], ['delete_script_lines', { instancePath: S }],
  ['set_properties', { instancePath: S, properties: { Name: 'x' } }], ['set_properties', { instancePath: S, properties: { Name: 'x' }, atomic: true, dryRun: true }], ['set_properties', { instancePath: S, properties: { Name: 'x' }, dryRun: true }],
  ['selection', { action: 'get' }], ['selection', { action: 'set', paths: ['game.A'] }], ['selection', { action: 'set', paths: ['game.A'], mode: 'add' }], ['selection', { action: 'set' }],
  ['selection', { action: 'view', path: 'game.A', angleY: 10 }], ['selection', { action: 'view', padding: 11 }], ['selection', {}],
  ['execute_luau', { code: 'return 42' }], ['execute_luau', { code: 'return 42', target: 'server' }], ['execute_luau', { code: 'return 42', target: 'client-9' }], ['execute_luau', { code: 'return 42', target: 'all' }],
  ['execute_luau', { code: 'fail' }], ['execute_luau', { code: 'transport-error' }], ['execute_luau', { code: 'raw-error' }], ['execute_luau', {}], ['execute_luau', { code: '' }],
  ['execute_luau', { code: 'once', operation_id: 'op1' }], ['execute_luau', { code: 'once', operation_id: 'op1' }], ['execute_luau', { code: 'other', operation_id: 'op1' }], ['get_request_status', { request_id: 'op1' }],
  ['execute_luau', { code: 'transport-error', operation_id: 'op2' }], ['execute_luau', { code: 'transport-error', operation_id: 'op2' }], ['get_request_status', { request_id: 'op2' }],
  ['get_request_status', { request_id: 'unknown-id' }], ['get_request_status', { request_id: 'unknown-id', wait_ms: 100 }], ['get_request_status', { request_id: 'op1', wait_ms: 60000 }],
  ['eval_server_runtime', { code: 'x' }], ['eval_client_runtime', { code: 'x' }], ['eval_client_runtime', { code: 'x', target: 'server' }], ['eval_server_runtime', {}],
  ['eval_server_runtime', { wait_until: 'ready', poll_ms: 50 }], ['eval_server_runtime', { code: 'go', wait_until: 'ready', poll_ms: 50 }], ['eval_server_runtime', { wait_until: 'never(', timeout_s: 1 }],
  ['eval_server_runtime', { code: 'x', timeout_s: 3 }], ['eval_server_runtime', { code: 'x', timeout_s: 60, operation_id: 'long1' }],
  ['grep_scripts', { pattern: 'b' }], ['grep_scripts', { pattern: 'b', classFilter: 'Script', contextLines: 1 }], ['grep_scripts', { pattern: 'b', classFilter: 'Nope' }],
  ['find_and_replace_in_scripts', { pattern: 'a', replacement: 'b', dryRun: true }], ['find_and_replace_in_scripts', { pattern: 'a', replacement: '', expected_revisions: { [S]: 'r' } }], ['find_and_replace_in_scripts', { pattern: 'a', replacement: 'b', maxReplacements: 0 }],
  ['get_runtime_logs', {}], ['get_runtime_logs', { tail: 1, filter: 'x' }], ['get_runtime_logs', { tail: 0 }], ['get_runtime_logs', { cursor: 'bad' }], ['get_runtime_logs', { multiplayer_group_id: 'g' }],
  ['get_memory_breakdown', {}], ['get_memory_breakdown', { target: 'server' }], ['get_memory_breakdown', { target: 'edit', tags: ['Instances'] }],
  ['get_scene_analysis', { target: 'edit', topN: 3 }], ['get_scene_analysis', {}],
  ['simulate_mouse_input', { action: 'click', x: 1, y: 2 }], ['simulate_mouse_input', { action: 'scroll', x: 1, y: 2 }], ['simulate_keyboard_input', { keyCode: 'W', action: 'tap' }], ['simulate_keyboard_input', {}],
  ['breakpoints', { action: 'list' }], ['breakpoints', { action: 'set', script_path: S, line: 3, target: 'server' }],
  ['capture_script_profiler', { duration_ms: 100 }], ['capture_script_profiler', { target: 'edit' }], ['capture_script_profiler', { output_path: path.join(outDir, 'prof.json') }],
  ['export_rbxm', { instance_paths: ['game.A'], output_path: path.join(outDir, 'sub', 'a.rbxm') }], ['export_rbxm', { instance_paths: [], output_path: 'x' }],
  ['find_and_replace_in_scripts', {}], ['set_script_source', { instancePath: 5, source: 6 }], ['grep_scripts', { pattern: 'a', contextLines: -1.5, maxResults: 0 }], ['search_objects', { searchType: 5 }],
  ['execute_luau', { code: 'x', operation_id: '' }], ['edit_script_lines', { instancePath: S, edits: [{ old_string: 'a' }, 3] }], ['find_and_replace_in_scripts', { pattern: 'a', replacement: 'b', expected_revisions: { 'a/b': 1 } }],
  ['get_place_info', { instance_id: 'instance:abc' }], ['execute_luau', { code: 'x', instance_id: 'instance:abc', target: 'server' }], ['get_runtime_logs', { cursor_by_instance: {} }], ['get_runtime_logs', { cursor: 'eyJ2ZXJzaW9uIjoxLCJpbnN0YW5jZUlkIjoiaW5zdGFuY2U6YWJjIiwicGVlcnMiOnsicGVlcjplZGl0Ijo1fX0' }],
  ['solo_playtest', { action: 'status' }], ['get_simulation_state', {}], ['get_device_simulator_state', { target: 'edit' }], ['set_network_profile', { profile: 'nope' }], ['set_network_profile', { profile: 'poor', target: 'server' }],
  ['import_rbxm', { source: { base64: 'cmJ4bSE=' }, parent_path: 'game.Workspace' }], ['import_rbxm', { source: {}, parent_path: 'game' }], ['manage_monetization', {}], ['insert_asset', {}],
  ['get_request_status', { request_id: 'op1' }], ['get_request_status', { request_id: 'unknown-id' }],
  ['get_roblox_skills', { action: 'list' }], ['get_roblox_skills', { action: 'get' }], ['get_roblox_skills', { action: 'get', name: 'nope' }], ['get_roblox_skills', {}], ['get_roblox_docs', {}], ['get_roblox_docs', { name: '' }], ['get_roblox_docs', { name: 'Part', doc_type: 'x' }],
  // These read create.roblox.com.
  ['get_roblox_docs', { name: 'ProximityPrompt' }], ['get_roblox_docs', { name: 'KeyCode', doc_type: 'enums', section: 'items' }], ['get_roblox_docs', { name: 'Vector3', doc_type: 'datatypes', section: 'nope' }], ['get_roblox_docs', { name: 'tweenservce' }], ['get_roblox_docs', { name: 'Enum.KeyCode', doc_type: 'enums' }], ['get_roblox_docs', { name: 'Humanoid' }],
  ['load_tool', { name: 'breakpoints' }], ['load_tool', { name: 'execute_luau' }], ['breakpoints', { action: 'list' }],
  ['no_such_tool', {}],
];

// Values that legitimately differ between two runs.
const VOLATILE = /^(queuedAt|dispatchedAt|settledAt|waiterEndedAt|executionStartedAt|executionCompletedAt|elapsed_ms|elapsedMs|rejectedAt|lastActivity|connectedAt|createdAt|transportToken|retry_after|startedAt|updatedAt)$/;
export function normal(value, key) {
  if (key !== undefined && VOLATILE.test(key)) return `<${key}>`;
  if (typeof value === 'string') {
    if (/^\s*[{[]/.test(value)) { try { return { json: normal(JSON.parse(value)) }; } catch { /* plain text */ } }
    return value.replace(/owns port \d+/g, 'owns port <port>').replace(/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/g, '<uuid>');
  }
  if (Array.isArray(value)) return value.map((v) => normal(v));
  if (value && typeof value === 'object') return Object.fromEntries(Object.entries(value).map(([k, v]) => [k, normal(v, k)]));
  return value;
}

export async function connectPeer(base, peerId, role, seen, version = '3.7.0', more = {}, answer = studio) {
  const ready = await fetch(`${base}/ready`, { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ peerId, transportPeerId: peerId, instanceId: 'instance:abc', role, placeId: 1, placeName: 'Fake', dataModelName: 'Fake', isRunning: role !== 'edit', pluginVersion: version, pluginVariant: 'full', timestamp: 1, ...more }) });
  const body = await ready.json();
  if (!ready.ok) return { status: ready.status, body };
  if (!body.transportToken) return { status: ready.status, body };
  const ws = new WebSocket(`${base.replace('http', 'ws')}/studio?peerId=${encodeURIComponent(peerId)}&protocolVersion=${body.protocolVersion}`, { headers: { 'X-Studio-Token': body.transportToken } });
  ws.onmessage = async (event) => {
    const m = JSON.parse(event.data);
    if (m.kind !== 'request') return;
    seen.push({ endpoint: m.endpoint, target: m.target, peerId: m.peerId, data: m.data });
    ws.send(JSON.stringify({ kind: 'progress', requestId: m.requestId, phase: 'executing' }));
    const reply = answer(m.endpoint, m.data, m.target, m.peerId, seen);
    const sent = reply instanceof Promise ? await reply : reply;
    if (sent && ws.readyState === 1) ws.send(JSON.stringify({ kind: 'response', requestId: m.requestId, ...sent }));
  };
  await new Promise((resolve, reject) => { ws.onopen = resolve; ws.onerror = () => reject(new Error('socket refused')); });
  return { status: ready.status, body, ws };
}

/** Starts one MCP server and speaks JSON-RPC with it over stdio. */
export function open(label, port, cmd, args, env = {}) {
  const child = spawn(cmd, args, { env: { ...process.env, ROBLOX_STUDIO_PORT: String(port), ROBLOX_STUDIO_AUTH_TOKEN: TOKEN, ROBLOX_STUDIO_ENV_FILE: 'none', ...(STUDIO ? { ROBLOX_STUDIO_EXE: STUDIO } : {}), ...env }, stdio: ['pipe', 'pipe', 'pipe'] });
  let stderr = '', buffer = '', nextId = 0;
  const waiting = new Map();
  child.stderr.on('data', (d) => { stderr += d; });
  child.stdout.setEncoding('utf8');
  child.stdout.on('data', (d) => { buffer += d; for (let i; (i = buffer.indexOf('\n')) >= 0; buffer = buffer.slice(i + 1)) { const l = buffer.slice(0, i); if (l.trim()) { const m = JSON.parse(l); waiting.get(m.id)?.(m); } } });
  const rpc = (method, params) => new Promise((resolve, reject) => {
    const id = ++nextId; const t = setTimeout(() => reject(new Error(`${label}: no reply to ${method} ${JSON.stringify(params)}\n${stderr}`)), 45000);
    waiting.set(id, (m) => { clearTimeout(t); resolve(m); }); child.stdin.write(`${JSON.stringify({ jsonrpc: '2.0', id, method, params })}\n`);
  });
  const close = () => { child.stdin.end(); setTimeout(() => child.kill(), 1500).unref(); };
  return { child, rpc, close, stderr: () => stderr };
}

// What this server adds to the original: three tools, the ponytail skill and the sentences about them.
const ADDED = ['import_from_blender', 'call_service', 'save_place'];
const OURS = [ // our text, the original's
  [/"name":"robloxstudio-mcp","version":"[\d.]+"/g, '"name":"robloxstudio-mcp"'],
  ['Read several scripts in one get_script_source call and change several in one edit_script_lines call (scripts), not with execute_luau; reserve', 'Batch replacements in edit_script_lines; reserve'],
  ['To show one object or place, pass view to capture_screenshot.', 'Use selection action=view before capture_screenshot when the viewport must frame a specific instance.'],
  ["Use to read all or part of a script's source, or with scripts the needed parts of several.", "Use to read all or part of a script's source."],
  ['Use for exact replacements in one script, or with scripts in several; scripts that fail are marked, the rest saved.', 'Use for exact replacements in one script; batched edits apply all or none.'],
  ['Use to capture the Studio viewport, one object or place with view, a frame sequence', 'Use to capture the Studio viewport, a frame sequence'],
  [/ A script that the replacement would break.*?If Studio refuses a write partway,/g, ' If a write fails partway,'],
  [/\\n- (Shorter, and without moving|For several scripts, pass scripts|Every change gets an undo step|No script tool saves|Studio leaves Roblox's own UI).*?(?=\\n)/g, ''],
  [/## Saving\\n.*?(?=## )/g, ''],
  [/ When a key, an upload or the connection does not work and the reason is unclear.*?how to fix it\./g, ''],
];
/** A tool as the original has it, without the arguments that we added. */
export function originalTool(tool) {
  const { properties } = tool.inputSchema ?? {};
  if (tool.name === 'capture_screenshot') { delete properties.view; delete properties.roblox_ui; }
  if (tool.name === 'find_and_replace_in_scripts') delete properties.all_or_none;
  if (['get_script_source', 'edit_script_lines'].includes(tool.name)) { delete properties.scripts; delete properties.all_or_none; tool.inputSchema.required = ['instancePath']; }
  return tool;
}
function original(reply) {
  const out = JSON.parse(OURS.reduce((all, [ours, theirs]) => all.replaceAll(ours, theirs), JSON.stringify(reply)).replaceAll(', ponytail', '').replace(/ Before writing or changing scripts, read the ponytail skill .*? follow it\. Never ask for a key .*? panel, Keys\./, '').replace(', and ponytail: the rules for small, clean script changes.', '.').replace(/ It also holds ponytail, .*? FLEX MCP panel\./, ''));
  out.result?.tools?.forEach(originalTool);
  const fewer = (list) => { if (list?.skills) { list.skills = list.skills.filter((s) => s.name !== 'ponytail'); list.count = list.skills.length; } return list; };
  fewer(out.result?.structuredContent);
  const text = out.result?.content?.[0];
  if (text?.text?.includes('"name":"ponytail"')) text.text = JSON.stringify(fewer(JSON.parse(text.text)));
  return out;
}

async function run(label, port, cmd, args) {
  const base = `http://127.0.0.1:${port}`;
  const { child, rpc, close, stderr } = open(label, port, cmd, args);
  const results = {}; const sockets = [];
  try {
    const init = await rpc('initialize', { protocolVersion: '2025-06-18', capabilities: {}, clientInfo: { name: 'parity', version: '1' } });
    child.stdin.write(`${JSON.stringify({ jsonrpc: '2.0', method: 'notifications/initialized' })}\n`);
    results.initialize = original(init).result; results['tools/list'] = original(await rpc('tools/list', {})).result;
    const list = results['tools/list'], names = list.tools.find((t) => t.name === 'load_tool')?.inputSchema.properties.name;
    list.tools = list.tools.filter((t) => !ADDED.includes(t.name)); if (names) names.enum = names.enum.filter((n) => !ADDED.includes(n));
    results['resources/list'] = (await rpc('resources/list', {})).result; results['resources/templates/list'] = (await rpc('resources/templates/list', {})).result;
    results.guide = original(await rpc('resources/read', { uri: 'robloxstudio://tool-guides' })); for (const uri of ['robloxdocs://classes/Folder', 'robloxdocs://classes/NoSuchClass', 'robloxdocs://nope/Part', 'other://x']) results[`read ${uri}`] = await rpc('resources/read', { uri }); results.ping = await rpc('ping', {}); results.badMethod = await rpc('nope', {});
    results.noStudio = await rpc('tools/call', { name: 'get_place_info', arguments: {} });
    results.wrongVersion = await connectPeer(base, 'peer:old', 'edit', [], '0.0.1');
    results.rejectedListing = await rpc('tools/call', { name: 'get_connected_instances', arguments: {} });
    const seen = [];
    const skills = (await rpc('tools/call', { name: 'get_roblox_skills', arguments: { action: 'list' } })).result?.structuredContent?.skills ?? [];
    for (const { name } of skills.filter((s) => s.name !== 'ponytail')) results[`skill ${name}`] = (await rpc('tools/call', { name: 'get_roblox_skills', arguments: { action: 'get', name } })).result;
    for (const [peer, role] of [['peer:edit', 'edit'], ['peer:server', 'server']]) { const c = await connectPeer(base, peer, role, seen); if (!c.ws) throw new Error(JSON.stringify(c)); sockets.push(c.ws); results[`ready ${role}`] = { ...c.body, transportToken: typeof c.body.transportToken }; }
    results.duplicateRole = await connectPeer(base, 'peer:edit2', 'edit', []);
    for (const [index, [name, args2]] of CALLS.entries()) {
      seen.length = 0;
      const reply = original(await rpc('tools/call', { name, arguments: args2 }));
      results[`${index} ${name} ${JSON.stringify(args2)}`.replaceAll(JSON.stringify(outDir).slice(1, -1), '<tmp>')] = { reply: reply.result ?? { rpcError: reply.error }, studio: [...seen].sort((a, b) => a.peerId.localeCompare(b.peerId)) };
    }
    const http = async (route, init2 = {}, auth = true) => { const r = await fetch(base + route, { ...init2, headers: { 'Content-Type': 'application/json', ...(auth ? { 'X-MCP-Auth': TOKEN } : {}), ...init2.headers } }); const t = await r.text(); let b; try { b = JSON.parse(t.match(/^data: (.*)$/m)?.[1] ?? t); } catch { b = '<not json>'; } return { status: r.status, body: b }; };
    results['http unauthorized'] = await http('/mcp/get_place_info', { method: 'POST', body: '{}' }, false);
    results['http wrong token'] = await http('/topology', { headers: { 'X-MCP-Auth': 'wrong' } });
    results['http evil origin'] = await http('/health', { headers: { Origin: 'http://evil.example' } });
    results['http direct tool'] = await http('/mcp/get_place_info', { method: 'POST', body: '{}' });
    results['http direct routing error'] = await http('/mcp/get_place_info', { method: 'POST', body: '{"instance_id":"zz"}' });
    results['http proxy'] = await http('/proxy', { method: 'POST', body: JSON.stringify({ endpoint: '/api/place-info', data: {}, targetPeerId: 'peer:edit', operationId: 'p1' }) });
    results['http proxy missing'] = await http('/proxy', { method: 'POST', body: '{}' });
    results['http proxy failure'] = await http('/proxy', { method: 'POST', body: JSON.stringify({ endpoint: '/api/execute-luau', data: { code: 'transport-error' }, targetPeerId: 'peer:edit', operationId: 'p2' }) });
    results['http status'] = await http('/request-status?requestId=p1'); results['http status bad'] = await http('/request-status');
    results['http topology'] = Object.keys((await http('/topology')).body); results['http studio get'] = await http('/studio'); results['http response gone'] = await http('/response', { method: 'POST', body: '{}' });
    results['http rpc'] = await http('/mcp', { method: 'POST', headers: { Accept: 'application/json, text/event-stream', 'MCP-Protocol-Version': '2025-06-18' }, body: JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'tools/call', params: { name: 'get_place_info', arguments: {} } }) });
    await topology({
      http, results, outDir,
      call: async (name, args2) => { seen.length = 0; const reply = await rpc('tools/call', { name, arguments: args2 }); if (reply.result?.isError) await sleep(60); return { reply: reply.result ?? reply.error, studio: [...seen].sort((a, b) => a.peerId.localeCompare(b.peerId)) }; },
      join: async (what, id, role, more) => { const c = await connectPeer(base, id, role, seen, undefined, more); if (c.ws) sockets.push(c.ws); results[`join ${what}`] = { status: c.status, body: c.body }; },
    });
    return { results: normal(results), stderr: stderr() };
  } finally { for (const s of sockets) s.close(); close(); }
}

/** Prints what differs between the two servers and returns whether nothing does. */
export function compare(a, b) {
  let bad = 0;
  const keys = [...new Set([...Object.keys(a), ...Object.keys(b)])];
  for (const key of keys) if (!isDeepStrictEqual(a[key], b[key])) { bad++; if (bad <= 25) console.log(`DIFF ${key}\n  node: ${JSON.stringify(a[key])?.slice(0, 900)}\n  rust: ${JSON.stringify(b[key])?.slice(0, 900)}`); }
  console.log(`${keys.length - bad}/${keys.length} checks identical`);
  return bad === 0;
}

if (import.meta.url === pathToFileURL(process.argv[1]).href) {
  // Flags after the two servers go to both of them, for example --compact --defer-tools.
  const [nodeServer, rustExe, ...extra] = process.argv.slice(2);
  const runs = await Promise.all([run('node', PORT, process.execPath, [nodeServer, ...extra]), ...(rustExe ? [run('rust', PORT + 1, rustExe, extra)] : [])]);
  writeFileSync(process.env.PARITY_OUT ?? path.join(outDir, 'parity.json'), JSON.stringify(runs.map((r) => r.results), null, 1));
  if (rustExe) process.exitCode = compare(runs[0].results, runs[1].results) ? 0 : 1;
  else console.log(`recorded ${Object.keys(runs[0].results).length} results`);
}
