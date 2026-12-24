// The Keys page of the Studio panel (/settings) and call_service, with a settings file and a web service made here.
// Usage: node tests/settings.mjs <debug build of the Rust server>
import assert from 'node:assert/strict';
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import http from 'node:http';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { connectPeer, open } from './parity.mjs';

const dir = mkdtempSync(path.join(tmpdir(), 'rsmcp-settings-')), file = path.join(dir, 'sub', '.env');
const PORT = Number(process.env.PARITY_PORT ?? 63700), base = `http://127.0.0.1:${PORT}`, SECRET = 'zb_top-secret #1';
const seen = [];
const service = (port) => new Promise((done) => {
  const server = http.createServer((q, s) => {
    let body = ''; q.on('data', (d) => { body += d; }); q.on('end', () => {
      seen.push({ port, method: q.method, url: q.url, key: q.headers.authorization, body });
      if (q.url.endsWith('/introspect')) return s.writeHead(JSON.parse(body).apiKey === 'wrong' ? 401 : 200).end(JSON.stringify({ name: 'n', authorizedUserId: 5, enabled: true, expired: false, scopes: [{ name: 'asset', operations: ['read', 'write'], userIds: ['*'], groupIds: ['*'] }] }));
      if (q.url.startsWith('/groups.roblox.com/')) return s.writeHead(q.url.endsWith('/9') ? 200 : 400).end('{"name":"My Group"}');
      if (q.url === '/api/away') return s.writeHead(302, { location: `http://127.0.0.1:${PORT + 3}/stolen` }).end();
      if (q.url === '/api/long') return s.end('x'.repeat(150_000));
      s.writeHead(q.url === '/api/no' ? 403 : 200).end(JSON.stringify({ url: q.url, echo: q.headers.authorization ?? null }));
    });
  }).listen(port, '127.0.0.1', () => done(server));
});
const servers = [await service(PORT + 2), await service(PORT + 3)];
const { rpc, close } = open('settings', PORT, process.argv[2], [], { ROBLOX_STUDIO_ENV_FILE: file, ROBLOX_STUDIO_TEST_WEB: `http://127.0.0.1:${PORT + 2}`, ROBLOX_OPEN_CLOUD_API_KEY: '', ROBLOX_CREATOR_USER_ID: '77' });
let checks = 0;
const check = (actual, expected, what) => { assert.deepEqual(actual, expected, what); checks++; };
const call = async (args) => { const { result } = await rpc('tools/call', { name: 'call_service', arguments: args }); const s = result.structuredContent; return s.error === 'tool_failed' ? s.message : s; };
const sockets = [];
try {
  await rpc('initialize', { protocolVersion: '2025-06-18', capabilities: {}, clientInfo: { name: 'settings', version: '1' } });
  const join = async (id, role) => { const c = await connectPeer(base, id, role, []); sockets.push(c.ws); return c.body.transportToken; };
  const token = await join('peer:edit', 'edit'), serverToken = await join('peer:server', 'server');
  const post = async (body, headers = {}) => {
    const r = await fetch(`${base}/settings`, { method: 'POST', headers: { 'content-type': 'application/json', 'x-studio-token': token, ...headers }, body: JSON.stringify({ peerId: 'peer:edit', ...body }) });
    const text = await r.text(); assert(!text.includes('top-secret') && !text.includes('cloud-key'), 'a key left the server'); return { status: r.status, body: JSON.parse(text) };
  };
  const state = ({ body }) => Object.fromEntries(body.settings.map((s) => [s.name, `${s.set}/${s.fixed}/${s.value}`]));

  // Only a connected Studio that is being edited may look or change.
  for (const [body, headers, status] of [[{}, { 'x-studio-token': '' }, 401], [{}, { 'x-studio-token': 'f'.repeat(token.length) }, 401], [{ peerId: 'peer:nobody' }, {}, 401], [{ peerId: 'peer:server' }, {}, 401], [{ peerId: 'peer:server' }, { 'x-studio-token': serverToken }, 401], [{}, { origin: 'https://evil.example' }, 403]]) {
    check((await post({ keys: [{ name: 'a', url: 'https://a.example', key: 'k' }], ...body }, headers)).status, status, JSON.stringify([body, status]));
  }
  check(existsSync(file), false, 'nothing was saved yet');
  const first = await post({});
  check(state(first), { ROBLOX_OPEN_CLOUD_API_KEY: 'false/false/null', ROBLOX_CREATOR_USER_ID: 'true/true/null', ROBLOX_CREATOR_GROUP_ID: 'false/false/null', BLENDER_PORT: 'false/false/null' }, 'nothing set');
  check(first.body.keys, [], 'no keys');

  // A saved key works at once, without a restart.
  const list = async () => JSON.stringify((await rpc('tools/call', { name: 'manage_monetization', arguments: { action: 'list', kind: 'game_pass', universe_id: 7 } })).result);
  const before = await list();
  const saved = await post({ settings: { ROBLOX_OPEN_CLOUD_API_KEY: ' cloud-key ', ROBLOX_CREATOR_GROUP_ID: '9', BLENDER_PORT: '9999' } });
  check(state(saved), { ROBLOX_OPEN_CLOUD_API_KEY: 'true/false/null', ROBLOX_CREATOR_USER_ID: 'true/true/null', ROBLOX_CREATOR_GROUP_ID: 'true/false/9', BLENDER_PORT: 'true/false/9999' }, 'saved');
  assert(before.includes('ROBLOX_OPEN_CLOUD_API_KEY') && !(await list()).includes('ROBLOX_OPEN_CLOUD_API_KEY'), 'the key is used at once'); checks++;

  // What may not be saved changes nothing.
  writeFileSync(file, `# mine\n${readFileSync(file, 'utf8')}`);
  const untouched = readFileSync(file, 'utf8'), good = { name: 'x', url: 'https://x.example', key: 'k' };
  for (const change of [
    { settings: { ROBLOX_STUDIO_EXE: 'C:\\evil.exe' } }, { settings: { ROBLOX_STUDIO_FFMPEG: 'evil' } }, { settings: { ROBLOSECURITY: 'x' } }, { settings: { MCP_PLUGINS_DIR: 'x' } }, { settings: { BLENDER_PORT: '70000' } }, { settings: { BLENDER_PORT: 5 } }, { settings: { ROBLOX_OPEN_CLOUD_API_KEY: 5 } }, { service: good },
    { settings: { ROBLOX_CREATOR_GROUP_ID: 'abc' } }, { settings: { ROBLOX_OPEN_CLOUD_API_KEY: 'a\nROBLOX_STUDIO_EXE=evil' } }, { settings: { ROBLOX_OPEN_CLOUD_API_KEY: 'a"b' } }, { settings: { ROBLOX_CREATOR_GROUP_ID: '9', ROBLOX_STUDIO_EXE: 'x' } },
    ...['', '9lives', 'ROBLOX_STUDIO_AUTH', 'ROBLOX_STUDIO_AUTH_TOKEN', 'roblox-studio exe', 'ROBLOSECURITY', 'Blender', 'BLENDER_PORT', 'MCP_X', 'ROBLOX_CREATOR_USER_ID', 'X_TOKEN_URL', 'x'.repeat(61)].map((name) => ({ keys: [{ ...good, name }] })),
    ...['', 'x.example', 'http://x.example', 'file:///c:/x', 'https://u:p@x.example', 'https://x.example?a=1', 'https://x.example#a'].filter(Boolean).map((url) => ({ keys: [{ ...good, url }] })), { keys: [{ ...good, key: '' }] }, { keys: [{ ...good, key: 'a\r\nb' }] },
    { keys: [good, { ...good, name: 'X_TOKEN' }] }, { keys: [good, { name: 'y', key: '' }] }, // all of it or nothing
  ]) { const r = await post(change); check([r.status, readFileSync(file, 'utf8') === untouched, typeof r.body.message], [400, true, 'string'], JSON.stringify(change)); }

  // "Check my setup" is only for the panel as well, sends the key to Roblox alone, and never shows it.
  const ask = async (body, headers = {}) => {
    const r = await fetch(`${base}/check`, { method: 'POST', headers: { 'content-type': 'application/json', 'x-studio-token': token, ...headers }, body: JSON.stringify({ peerId: 'peer:edit', ...body }) });
    const text = await r.text(); assert(!text.includes('cloud-key'), 'a key left the server'); return { status: r.status, find: (title) => (JSON.parse(text).checks ?? []).filter((c) => c.title === title).map((c) => `${c.state} ${c.text}`) };
  };
  for (const [body, headers] of [[{}, { 'x-studio-token': '' }], [{ peerId: 'peer:server' }, { 'x-studio-token': serverToken }], [{ peerId: 'peer:nobody' }, {}]]) check((await ask(body, headers)).status, 401, 'the check is for the panel');
  seen.length = 0;
  const report = await ask({ panel: '0.9' });
  check(report.find('Open Cloud key').map((t) => t.slice(0, 55)), ['ok Valid. Works for uploads and models from Blender.', 'info Not allowed: game passes, developer products, expe'], 'the key');
  check(report.find('Upload owner'), ['ok Group My Group (9).', 'info Both a group and a user are set. Uploads go to the group.'], 'the owner');
  check(report.find('Settings file'), ['ok Readable, 3 values set.'], 'the file');
  check(seen.map((s) => [s.url, s.body.includes('cloud-key'), s.key]).sort(), [['/apis.roblox.com/api-keys/v1/introspect', true, undefined], ['/groups.roblox.com/v1/groups/9', false, undefined]], 'who gets the key');
  writeFileSync(file, untouched.replace('cloud-key', 'wrong').replace('"9"', '"8"'));
  const bad = await ask({});
  check([bad.find('Open Cloud key')[0].slice(0, 36), bad.find('Upload owner')[0]], ['bad Roblox does not accept this key.', 'bad Roblox knows no group 8.'], 'a wrong key and group');
  writeFileSync(file, untouched);

  // Several keys at once: saved, used, never shown.
  const HOW = 'The user adds keys and web addresses in Studio: FLEX MCP panel, Keys. Never ask for a key in the chat.';
  check(await call({ service: 'taskBoard', path: '/api/me' }), `No service "TASKBOARD". ${HOW}`, 'none yet');
  const board = { name: 'TASKBOARD_TOKEN', url: `http://127.0.0.1:${PORT + 2}` }, plainKey = { name: 'GEMINI_API_KEY', url: null };
  const added = await post({ keys: [{ name: ' taskBoard ', url: `${board.url}/`, key: ` ${SECRET} ` }, { name: 'Gemini API key', key: 'top-secret-2', url: '' }, { name: 'Open Cloud API', key: 'cloud-key-2' }] });
  check(added.body.keys, [plainKey, board], 'added');
  assert(readFileSync(file, 'utf8').includes('ROBLOX_OPEN_CLOUD_API_KEY="cloud-key-2"') && !readFileSync(file, 'utf8').includes('GEMINI_API_KEY_URL')); checks++;
  assert(readFileSync(file, 'utf8').startsWith('# mine\n')); checks++;
  seen.length = 0;
  check(await call({ service: 'taskBoard', path: '/api/me?x=1' }), { success: true, status: 200, response: { url: '/api/me?x=1', echo: 'Bearer ***' } }, 'called');
  check(await call({ service: 'TASKBOARD', path: '/api/no', method: 'POST', body: { a: 1 } }), { success: false, status: 403, response: { url: '/api/no', echo: 'Bearer ***' } }, 'refused by the service');
  check(seen.map((s) => [s.method, s.url, s.key, s.body]), [['GET', '/api/me?x=1', `Bearer ${SECRET}`, ''], ['POST', '/api/no', `Bearer ${SECRET}`, '{"a":1}']], 'what the service got');
  const long = await call({ service: 'taskboard', path: '/api/long' }); check([long.truncated, long.response.length], [true, 100_000], 'long answer');
  // A name that fits several services is not guessed. A key saved again without its address loses it.
  const both = await post({ keys: [{ name: 'shop_live_key', key: 'k1', url: 'https://live.example' }, { name: 'shop_test_key', key: 'k2', url: 'https://test.example' }] });
  check(both.body.keys.length, 4, 'four keys');
  assert((await call({ service: 'shop', path: '/' })).startsWith('No service "SHOP". Saved services: SHOP_LIVE_KEY, SHOP_TEST_KEY, TASKBOARD_TOKEN. Saved keys without a web address: GEMINI_API_KEY.')); checks++;
  check((await post({ keys: [{ name: 'shop_live_key', key: 'k3' }] })).body.keys[1], { name: 'SHOP_LIVE_KEY', url: null }, 'the address goes with the old key');
  await post({ remove: 'SHOP_LIVE_KEY' }); await post({ remove: 'SHOP_TEST_KEY' });
  check((await post({ remove: 'ROBLOX_OPEN_CLOUD_API_KEY' })).body.settings[0].set, true, 'only saved keys are removed this way');
  // The key stays with its service.
  seen.length = 0;
  await call({ service: 'taskboard', path: '/api/away' }); check(seen.map((s) => [s.port - PORT, s.key]), [[2, `Bearer ${SECRET}`], [3, undefined]], 'redirect');
  for (const wrong of ['@127.0.0.1:1/', `.evil.example/`, 'https://evil.example/', '']) { seen.length = 0; check([await call({ service: 'taskboard', path: wrong }), seen.length], ['path must start with "/", for example /api/me', 0], wrong); }
  seen.length = 0; await call({ service: 'taskboard', path: `//127.0.0.1:${PORT + 3}/x` }); check(seen.map((s) => s.port - PORT), [2], 'two slashes');
  check(await call({ service: 'nope', path: '/' }), `No service "NOPE". Saved services: TASKBOARD_TOKEN. Saved keys without a web address: GEMINI_API_KEY. A script can load them with node --env-file="${file}"; never print a key. ${HOW}`, 'unknown');

  const removed = await post({ remove: 'TASKBOARD_TOKEN', settings: { ROBLOX_OPEN_CLOUD_API_KEY: '' } });
  check([removed.body.keys, state(removed).ROBLOX_OPEN_CLOUD_API_KEY], [[plainKey], 'false/false/null'], 'removed');
  check(readFileSync(file, 'utf8').split('\n').sort(), ['', '# mine', 'BLENDER_PORT="9999"', 'GEMINI_API_KEY="top-secret-2"', 'ROBLOX_CREATOR_GROUP_ID="9"'], 'the file at the end');

  // The bundled skill needs no Studio.
  const skill = (await rpc('tools/call', { name: 'get_roblox_skills', arguments: { action: 'get', name: 'ponytail' } })).result.structuredContent;
  assert(skill.skill.content.includes('You are a lazy senior developer')); checks++;
  console.log(`${checks} checks passed`);
} finally {
  for (const s of sockets) s?.close(); for (const s of servers) { s.closeAllConnections(); s.close(); } close(); rmSync(dir, { recursive: true, force: true });
}
