// Random arguments, valid and broken, made from each tool's own schema: both servers must answer the same and ask Studio
// the same. Finds what the hand-written calls in parity.mjs do not think of. Only tools that do nothing but talk to the
// (fake) Studio take part: none that starts or closes programs, touches files or reads websites.
// Usage: node tests/fuzz.mjs <original dist/index.js> <server> [calls] [seed] [server flags]
// A difference comes back with the same seed.
import { readFileSync } from 'node:fs';
import { compare, connectPeer, normal, open, originalTool } from './parity.mjs';

const [nodeServer, rustExe, count = 1500, seed = Date.now() % 1e6, ...flags] = process.argv.slice(2), port = Number(process.env.PARITY_PORT ?? 63300);
const TOOLS = ['get_place_info', 'search_objects', 'get_project_structure', 'get_instance_properties', 'get_attributes', 'get_script_source', 'set_script_source', 'edit_script_lines', 'insert_script_lines',
  'delete_script_lines', 'set_properties', 'selection', 'execute_luau', 'eval_server_runtime', 'eval_client_runtime', 'get_request_status', 'grep_scripts', 'find_and_replace_in_scripts', 'get_runtime_logs',
  'get_memory_breakdown', 'get_scene_analysis', 'simulate_mouse_input', 'simulate_keyboard_input', 'breakpoints', 'get_simulation_state', 'get_device_simulator_state', 'get_connected_instances'];
const { tools } = JSON.parse(readFileSync(new URL('../assets/catalog.json', import.meta.url), 'utf8'));
const schemas = TOOLS.map((name) => tools.map(originalTool).find((t) => t.name === name) ?? (() => { throw new Error(`no tool ${name}`); })());

let state = Number(seed); // mulberry32
const random = () => { state = (state + 0x6D2B79F5) | 0; let t = Math.imul(state ^ (state >>> 15), 1 | state); t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t; return ((t ^ (t >>> 14)) >>> 0) / 2 ** 32; };
const chance = (p) => random() < p, pick = (list) => list[Math.floor(random() * list.length)];
const TEXTS = ['', ' ', 'x', 'game', 'game.Workspace.A', 'game.Workspace["a.b"]', 'game.Missing', 'edit', 'server', 'client-1', 'client-9', 'all', 'instance:abc', '1', '1-2', '2-1', '0-0', '3-', '-3', '1-2-3', ' 4 - 5 ', '٣', 'é😀\u0000\n"\\', '\ud800', 'null', '__proto__', 'a/b~c', 'fail', 'raw-error', 'x'.repeat(5000)];
// JavaScript loses a key with this name; the Rust server keeps it.
const KEYS = TEXTS.filter((t) => t !== '__proto__');
const NUMBERS = [0, -0, 1, 2, 3, 10, 100, -1, 0.5, 1.5, -2.5, 1e-7, 1e21, 2 ** 31, 2 ** 53, 2 ** 53 + 2, 1e308, 99999];
const any = () => pick([null, true, false, [], {}, [1, 'a', null], { a: { b: [1.0] } }, () => pick(TEXTS), () => pick(NUMBERS)]);
const settle = (v) => (typeof v === 'function' ? v() : v);
function value(schema, key = '') {
  if (chance(0.06)) return settle(any());
  if (schema.enum) return chance(0.93) ? pick(schema.enum) : pick(TEXTS);
  const options = schema.anyOf ?? schema.oneOf; if (options) return value(pick(options), key);
  switch (Array.isArray(schema.type) ? pick(schema.type) : schema.type) {
    case 'string': return pick(TEXTS);
    // Longer waits would only make the test slow.
    case 'number': case 'integer': return /wait|timeout|duration|poll/i.test(key) ? pick([-1, 0, 0.5, 1]) : chance(0.5) ? Math.floor(random() * 12) : pick(NUMBERS);
    case 'boolean': return chance(0.5);
    case 'array': return Array.from({ length: Math.floor(random() * 4) }, () => value(schema.items ?? {}));
    case 'object': return schema.properties ? object(schema) : Object.fromEntries(Array.from({ length: Math.floor(random() * 3) }, () => [pick(KEYS), typeof schema.additionalProperties === 'object' ? value(schema.additionalProperties) : settle(any())]));
    default: return settle(any());
  }
}
function object(schema) {
  const out = {};
  for (const [key, inner] of Object.entries(schema.properties ?? {})) if (chance(schema.required?.includes(key) ? 0.95 : 0.35)) out[key] = value(inner, key);
  if (chance(0.03)) out[pick(['extra', '', 'constructor'])] = settle(any());
  return out;
}
const calls = Array.from({ length: Number(count) }, () => { const tool = pick(schemas); return [tool.name, object(tool.inputSchema)]; });

// Two known differences: half an emoji stays half in JavaScript and becomes U+FFFD in Rust, and for a result that is no
// longer kept Rust tells the size of the whole message.
const whole = (v) => (typeof v === 'string' ? v.toWellFormed().replace(/\\ud[89a-f][0-9a-f]{2}/g, '\ufffd') : Array.isArray(v) ? v.map(whole) : v && typeof v === 'object' ? Object.fromEntries(Object.entries(v).map(([k, w]) => [whole(k), k === 'resultUnavailable' ? { ...w, bytes: 0 } : whole(w)])) : v);
async function run(label, at, cmd, args) {
  const s = open(label, at, cmd, args, { ROBLOX_STUDIO_MCP_RESPONSE_BUDGET_MS: '1500' }), seen = [], peers = [], results = {};
  try {
    await s.rpc('initialize', { protocolVersion: '2025-06-18', capabilities: {}, clientInfo: { name: 'fuzz', version: '1' } });
    s.child.stdin.write('{"jsonrpc":"2.0","method":"notifications/initialized"}\n');
    for (const role of ['edit', 'server', 'client-1']) peers.push(await connectPeer(`http://127.0.0.1:${at}`, `peer:${role}`, role, seen));
    for (const [index, [name, args2]] of calls.entries()) {
      seen.length = 0; const reply = await s.rpc('tools/call', { name, arguments: args2 });
      results[`${index} ${name} ${JSON.stringify(args2).slice(0, 300)}`] = whole(normal({ reply: reply.result ?? reply.error, studio: [...seen].sort((a, b) => a.peerId.localeCompare(b.peerId)) }));
    }
    return results;
  } finally { for (const p of peers) p.ws?.close(); s.close(); }
}
console.log(`seed ${seed}`);
const [node, rust] = await Promise.all([run('node', port, process.execPath, [nodeServer, ...flags]), run('rust', port + 1, rustExe, flags)]);
console.log(`${Object.values(node).filter((r) => r.studio.length).length} of ${count} calls reached Studio`);
process.exit(compare(node, rust) ? 0 : 1);
