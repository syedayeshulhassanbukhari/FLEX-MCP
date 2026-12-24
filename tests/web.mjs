// Compares the tools that use Roblox's web APIs with the original server. Everything goes to a stand-in for
// Roblox (fake-web.mjs) and to a fake Studio, so nothing is uploaded, sold or changed.
// Usage: node tests/web.mjs <node-server-index.js> <debug build of the Rust server> [filter]
import assert from 'node:assert/strict';
import { mkdtempSync, writeFileSync } from 'node:fs';
import { deflateSync, crc32 } from 'node:zlib';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { fakeWeb } from './fake-web.mjs';
import { compare, connectPeer, normal, open } from './parity.mjs';

const [nodeServer, rustExe, filter = ''] = process.argv.slice(2);
const dir = mkdtempSync(path.join(tmpdir(), 'rsmcp-web-'));
const file = (name, bytes) => { const p = path.join(dir, name); writeFileSync(p, bytes); return p; };
const chunk = (type, data) => { const body = Buffer.concat([Buffer.from(type), data]), n = Buffer.alloc(8); n.writeUInt32BE(data.length); n.writeUInt32BE(crc32(body), 4); return Buffer.concat([n.subarray(0, 4), body, n.subarray(4)]); };
const picture = (w, h, shade = 9) => { const head = Buffer.alloc(13); head.writeUInt32BE(w); head.writeUInt32BE(h, 4); head.set([8, 2, 0, 0, 0], 8); return Buffer.concat([Buffer.from('89504e470d0a1a0a', 'hex'), chunk('IHDR', head), chunk('IDAT', deflateSync(Buffer.concat(Array.from({ length: h }, () => Buffer.concat([Buffer.from([0]), Buffer.alloc(w * 3, shade)]))))), chunk('IEND', Buffer.alloc(0))]); };
const icon = file('icon.png', picture(8, 8)), sound = file('a.mp3', 'ID3 x'), wrong = file('a.txt', 'text'), big = file('big.png', Buffer.alloc(21 * 1024 * 1024));
const image = Object.fromEntries([3, 4, 5, 6, 7].map((w) => [w, file(`w${w}.png`, picture(w, 2))]));
const other = file('other.png', picture(6, 2, 200)), wide = file('wide.png', picture(2048, 3));

// What the fake Studio answers.
function studio(endpoint, data) {
  if (endpoint === '/api/place-info') return { response: { gameId: 7 } };
  if (endpoint === '/api/execute-luau') return { response: { success: true, returnValue: data.code.includes('LoadAsset(910)') ? '911' : 'nil' } };
  if (endpoint === '/api/generate-model') return data.prompt === 'fails' ? { response: { success: false, error: 'no quota' } } : { response: { success: true, model: data } };
  if (endpoint !== '/api/preview-asset') return { response: { success: true, endpoint, echo: data } };
  if (data.assetId === 5) return { response: { error: 'cannot load' } };
  if (data.assetId === 16) return { response: { summary: {}, hierarchy: [] } };
  const part = { name: 'p', className: 'Part' };
  return { response: { summary: { totalInstances: 200, hasSounds: true, hasMeshes: true, classCounts: { Part: 199 }, scriptCount: 2 }, hierarchy: [{ name: 'm', className: 'Model', properties: { A: 1 }, children: Array(120).fill(part) }, part, { ...part, truncated: true, childCount: 4 }], sounds: [{ name: 's', className: 'Sound', soundId: 'rbxassetid://12', volume: 0.5, timeLength: 3, looped: true, path: 'a.b' }, { name: 't', className: 'Sound', assetId: 'http://x/?id=12' }, ...[13, 14, 15, 17, 18].map((assetId) => ({ name: 'u', className: 'Sound', assetId })), { name: 'v', className: 'Sound', soundId: 'none' }] } };
}

const KEY = { ROBLOX_OPEN_CLOUD_API_KEY: 'key-a', ROBLOX_CREATOR_USER_ID: '5' }, COOKIE = { ROBLOSECURITY: 'biscuit' };
const m = (action, more) => ['manage_monetization', { action, kind: 'developer_product', ...more }], e = (action, more) => ['manage_experience', { action, ...more }];
const up = (displayName, more) => ['upload_asset', { filePath: sound, assetType: 'Audio', displayName, ...more }], gen = (more) => ['generate_model', more], ask = (request_id, wait_ms = 9000) => ['get_request_status', { request_id, wait_ms }];
const GROUPS = {
  store: [{}, [
    ['search_assets', { assetType: 'Model', query: ' tree ', maxResults: 5, sortBy: 'Top', robloxCreatedOnly: true }], ['search_assets', { assetType: 'Image' }], ['search_assets', { assetType: 'VFX', query: 'fire' }], ['search_assets', { assetType: 'Particle', query: 'fire Effect' }], ['search_assets', { assetType: 'VFX' }],
    ['search_assets', { assetType: 'Nope' }], ['search_assets', { assetType: 'Audio', maxResults: 1.5 }], ['search_assets', { assetType: 'Audio', query: 'broken' }], ['get_asset_details', { assetId: 3 }], ['get_asset_details', { assetId: 404 }], ['get_asset_details', { assetId: 0 }],
    ['get_asset_thumbnail', { assetId: 1 }], ['get_asset_thumbnail', { assetId: 2, size: '150x150' }], ['get_asset_thumbnail', {}],
    ['preview_asset', { assetId: 1 }], ['preview_asset', { assetId: 1, includeAudio: false, includeProperties: true, maxDepth: 2 }], ['preview_asset', { assetId: 5 }], ['preview_asset', { assetId: 16 }], ['preview_asset', { assetId: 1, maxAudioPreviews: 1.5 }],
    up('x'), up('x', { assetType: 'Decal', filePath: icon }), m('list'), e('get'), e('update', { name: 'x', voice_chat_enabled: true }), gen({ image_path: icon }),
  ]],
  previews: [KEY, [['preview_asset', { assetId: 1, maxAudioPreviews: 5 }], ['preview_asset', { assetId: 1, maxAudioPreviews: 2 }], ['preview_asset', { assetId: 16 }]]],
  uploads: [KEY, [
    up('at once'), up('error'), up('no id'), up('no path'), up('refused'), up('crash'), up('at once', { filePath: wrong }), up('at once', { filePath: `${dir}/missing.mp3` }), up('at once', { filePath: dir }), up('at once', { filePath: big, assetType: 'Decal' }),
    up('at once', { filePath: icon, assetType: 'Decal', description: 'é "q"', groupId: '9', userId: '8' }), up('later', { filePath: icon, assetType: 'Decal', userId: '8' }), ['upload_asset', {}],
  ]],
  'uploads without a creator': [{ ROBLOX_OPEN_CLOUD_API_KEY: 'key-a' }, [up('x'), gen({ image_path: icon }), gen({ prompt: 'x' })]],
  'uploads with a cookie': [COOKIE, [
    up('at once', { filePath: icon, assetType: 'Decal' }), up('later', { filePath: icon, assetType: 'Decal', groupId: '9' }), up('refused', { filePath: icon, assetType: 'Decal' }), up('error', { filePath: icon, assetType: 'Decal' }),
    up('at once', { filePath: wrong, assetType: 'Decal' }), up('x'), gen({ image_path: icon, operation_id: 'c1' }), gen({ image_path: icon, operation_id: 'c1' }), ask('c1'),
  ]],
  products: [KEY, [
    m('list'), m('list', { page_token: 'p2', universe_id: 7 }), m('get', { id: 1 }), m('get', { id: 99 }), m('get'), m('get', { id: 1, price: 5 }), m('create'), m('create', { name: ' sword ' }), m('create', { name: 'Shield', for_sale: true }), m('create', { name: ' ' }),
    m('create', { name: 'Shield', price: 50, for_sale: true, description: 'é', image_path: icon }), m('create', { name: 'shield' }), m('update', { id: 1 }), m('update', { id: 1, name: 'Shield' }), m('update', { id: 1, name: 'Sword', price: 7, managed_pricing: false }), m('update', { id: 98, price: 3 }),
    m('create', { name: 'Rude' }), m('create', { name: 'A', image_path: wrong }), m('create', { name: 'A', image_path: `${dir}/none.png` }), m('list', { universe_id: 403 }), m('create', { name: 'A', universe_id: 403 }), m('list', { universe_id: 401 }), m('list', { universe_id: 429 }),
    m('create', { name: 'Ghost', universe_id: 500 }), m('create', { name: 'ghost', universe_id: 500 }), m('update', { id: 1, name: 'Ghost', universe_id: 500 }), m('create', { name: 'Pass', kind: 'game_pass', price: 1 }), m('list', { kind: 'game_pass' }), m('list', { instance_id: 'zz' }), m('nope'), ['manage_monetization', {}],
  ]],
  experience: [KEY, [
    e('get'), e('get', { universe_id: 404 }), e('get', { universe_id: 6 }), e('get', { universe_id: 6, place_id: 3 }), e('get', { name: 'x' }), e('get', { instance_id: 'zz' }), e('update'), e('update', { name: ' New ', description: '', server_size: 30 }),
    e('update', { private_server_price: 5 }), e('update', { private_server_price: 5, confirm: true }), e('update', { disable_private_servers: true, confirm: true }), e('update', { disable_private_servers: true, private_server_price: 1 }), e('update', { disable_private_servers: false }),
    e('update', { voice_chat_enabled: true, devices: { desktop: false, vr: true }, social_links: [{ kind: 'discord', uri: ' https://www.discord.gg/a/ ', title: 'chat' }], remove_social_links: ['twitter'] }),
    e('update', { social_links: [{ kind: 'discord', uri: 'a' }, { kind: 'discord', uri: 'b' }] }), e('update', { social_links: [{ kind: 'discord', uri: 'a' }], remove_social_links: ['discord'] }), e('update', { social_links: [{ kind: 'discord', uri: ' ' }] }),
    e('update', { universe_id: 11, name: 'Stale', voice_chat_enabled: true, devices: { mobile: true }, social_links: [{ kind: 'youtube', uri: 'https://y.com' }], private_server_price: 0, confirm: true }), e('update', { place_id: 9, name: 'x', voice_chat_enabled: true }), e('update', { universe_id: 8, name: 'x', voice_chat_enabled: true }), e('set_visibility'), ['manage_experience', {}],
  ]],
  models: [KEY, [
    gen({}), gen({ prompt: ' ' }), gen({ prompt: 'x', schema: 'Body1', schema_groups: ['a'] }), gen({ prompt: 'x', schema_groups: [] }), gen({ prompt: 'x', size: { x: 1, y: 2 } }), gen({ image_asset_id: 5, image_path: icon }), gen({ image_base64: 'AAAA' }), gen({ image_asset_id: 0 }), gen({ prompt: 'x', instance_id: 'zz' }), gen({ image_path: icon, instance_id: 'zz' }),
    gen({ prompt: 'x', name: 'N', size: { x: 1, y: 2, z: 3.5 }, max_triangles: 100, generate_textures: false, operation_id: 'p1' }), gen({ prompt: 'fails' }), gen({ image_asset_id: 5.7, schema_groups: ['a'] }), gen({ prompt: 'x', async: true, operation_id: 'p2' }), ask('p2'),
    gen({ image_path: `${dir}/none.png` }), gen({ image_path: wide, prompt: 'big' }),
  ]],
  'model retries': [KEY, [
    gen({ image_path: image[6], operation_id: 'g1' }), gen({ image_path: image[6], operation_id: 'g1' }), gen({ image_path: other, operation_id: 'g1' }), ask('g1'),
    gen({ image_path: image[3], operation_id: 'g3' }), ask('g3', 0), gen({ image_path: image[3], operation_id: 'g3' }), gen({ image_path: image[4], operation_id: 'g4' }), gen({ image_path: image[4], operation_id: 'g4' }), ask('g4'), gen({ image_path: image[4] }),
  ]],
  'model jobs': [KEY, [
    gen({ image_path: image[5], operation_id: 'g5' }), ask('g5', 0), gen({ image_path: image[5], operation_id: 'g5' }), gen({ image_path: image[7], async: true, operation_id: 'g7' }), ask('g7'), gen({ image_path: image[7], async: true, operation_id: 'g7' }), gen({ image_path: image[3], async: true, operation_id: 'g8' }), ask('g8'),
  ]],
};

const start = async (kind, port, env, web) => {
  const s = kind === 'node' ? open('node', port, process.execPath, ['--import', new URL('./fake-web.mjs', import.meta.url).href, nodeServer], { ...env, ROBLOX_STUDIO_TEST_WEB: web.url }) : open('rust', port, rustExe, [], { ...env, ROBLOX_STUDIO_TEST_WEB: web.url });
  await s.rpc('initialize', { protocolVersion: '2025-06-18', capabilities: {}, clientInfo: { name: 'web', version: '1' } });
  s.child.stdin.write(`${JSON.stringify({ jsonrpc: '2.0', method: 'notifications/initialized' })}\n`);
  s.call = async (name, args) => { const reply = await s.rpc('tools/call', { name, arguments: args }); return reply.result ?? { rpcError: reply.error }; };
  return s;
};

async function group(kind, name, port) {
  const [env, calls] = GROUPS[name], web = await fakeWeb(), seen = [], out = {};
  const server = await start(kind, port, env, web);
  const peer = await connectPeer(`http://127.0.0.1:${port}`, 'peer:edit', 'edit', seen, undefined, {}, studio);
  try {
    for (const [i, [tool, args]] of calls.entries()) {
      web.log.length = seen.length = 0;
      const reply = await server.call(tool, args);
      if (args.async) await new Promise((r) => setTimeout(r, 200)); // so that its first requests do not count for the next call
      // Whether Studio already has the job when its first status is written is a matter of timing.
      if (args.async) for (const status of [reply.structuredContent ?? {}]) { if (status.stage !== 'preparing') delete status.stage; delete status.dispatchedAt; reply.content = undefined; }
      out[`${name} ${i}: ${tool} ${JSON.stringify(args)}`] = { reply, web: args.async ? undefined : [...web.log], studio: args.async ? undefined : [...seen] };
    }
    // Without the schema check that MCP calls go through.
    if (calls.at(-1)[0] !== 'upload_asset') {
    const direct = await fetch(`http://127.0.0.1:${port}/mcp/${calls.at(-1)[0]}`, { method: 'POST', headers: { 'Content-Type': 'application/json', 'X-MCP-Auth': 'parity-test-token' }, body: '{"action":"update","kind":"game_pass","price":"5","voice_chat_enabled":1}' });
    out[`${name} direct`] = { status: direct.status, body: await direct.json() };
    }
    return normal(JSON.parse(JSON.stringify(out).replaceAll(JSON.stringify(dir).slice(1, -1), '<tmp>')));
  } finally { peer.ws?.close(); server.close(); web.close(); }
}

/** A second session uses its own key, also when another process owns the port. */
async function sessions(ownerKind, port) {
  const web = await fakeWeb(), seen = [];
  const owner = await start(ownerKind, port, { ...KEY, ROBLOX_OPEN_CLOUD_API_KEY: 'key-owner' }, web), second = await start('rust', port, { ...KEY, ROBLOX_OPEN_CLOUD_API_KEY: 'key-second' }, web);
  const peer = await connectPeer(`http://127.0.0.1:${port}`, 'peer:edit', 'edit', seen, undefined, {}, studio);
  const json = async (...args) => (await second.call(...args)).structuredContent;
  try {
    assert.equal((await json(...m('list'))).universe_id, 7);
    assert.equal((await json(...e('get', { instance_id: 'zz' }))).error, 'unrecognized_instance_id');
    assert.equal((await json(...up('later', { filePath: icon, assetType: 'Decal' }))).imageId, '911');
    assert.equal((await json('preview_asset', { assetId: 1 })).audio.returned, 1);
    assert.equal((await json(...gen({ image_path: image[7], operation_id: 's1', async: true }))).phase, 'uploading');
    const done = await json(...ask('s1'));
    assert.equal(done.phase, 'completed'); assert.equal(done.response.model.image.asset_id, 911);
    assert.equal((await json(...gen({ image_path: image[7], operation_id: 's1' }))).model.image.asset_id, 911);
    const keyed = web.log.filter((r) => r.key);
    assert.ok(keyed.length > 5 && keyed.every((r) => r.key === 'key-second'), JSON.stringify(keyed.map((r) => r.key)));
    assert.equal(web.log.filter((r) => r.call === 'POST apis.roblox.com/assets/v1/assets').length, 2);
  } finally { peer.ws?.close(); second.close(); owner.close(); web.close(); }
}

let port = Number(process.env.PARITY_PORT ?? 59400), failed = false;
const names = Object.keys(GROUPS).filter((n) => n.includes(filter));
const results = { node: {}, rust: {} };
await Promise.all([
  ...names.flatMap((name) => ['node', 'rust'].map(async (kind) => { Object.assign(results[kind], await group(kind, name, port++)); })),
  ...(filter ? [] : ['rust', 'node'].map(async (kind) => { try { await sessions(kind, port++); console.log(`ok   a session behind a ${kind} owner uses its own key`); } catch (error) { failed = true; console.log(`FAIL a session behind a ${kind} owner\n${error.stack}`); } })),
]);
if (process.env.PARITY_OUT) writeFileSync(process.env.PARITY_OUT, JSON.stringify(results, null, 1));
process.exit(compare(results.node, results.rust) && !failed ? 0 : 1);
