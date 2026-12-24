// A stand-in for Roblox's web APIs. As `node --import` it also sends the original server's own requests here.
import http from 'node:http';
import { createHash } from 'node:crypto';

const target = process.env.ROBLOX_STUDIO_TEST_WEB;
if (target) {
  const real = globalThis.fetch;
  globalThis.fetch = (url, init) => real(String(url).replace(/^https:\/\//, `${target}/`), init);
}

const LABEL = 'Studio Assistant Source Image';
const png = (b) => b.length > 24 && b.subarray(1, 4).toString() === 'PNG';

/** Starts the stand-in. `log` lists every request it got. */
export async function fakeWeb() {
  const log = [], polls = {}, products = new Map(), universes = new Map();
  let nextId = 1000, csrf = 0;
  const item = (id, f, pass) => ({ [pass ? 'gamePassId' : 'productId']: id, universeId: 7, name: f.name, description: f.description ?? '', isForSale: f.isForSale === 'true', isManagedPricingEnabled: f.isManagedPricingEnabled === 'true', priceInformation: f.price ? { defaultPriceInRobux: Number(f.price) } : null, [pass ? 'iconAssetId' : 'iconImageAssetId']: f.imageFile ? 55 : null, createdTimestamp: '2026-01-01T00:00:00Z', updatedTimestamp: '2026-01-02T00:00:00Z', ...(pass ? {} : { isImmutable: false }) });
  const operation = (id, done, more) => ({ path: `operations/${id}`, operationId: id, done, ...more });
  const created = (id) => ({ response: { '@type': 'x', assetId: String(id), displayName: 'n', assetType: 'Decal' } });

  function answer(method, host, path, query, fields, request) {
    const fail = (status, body) => ({ status, body });
    if (host === 'thumbnails.roblox.com') return { data: query.assetIds === '2' ? [{ targetId: 2, state: 'Pending' }] : [{ targetId: 1, state: 'Completed', imageUrl: 'https://tr.rbxcdn.com/thumb' }] };
    if (host === 'tr.rbxcdn.com') return { raw: Buffer.from('thumbnail bytes') };
    if (host === 'users.roblox.com') return { id: 4242 };
    if (host === 'c0.rbxcdn.com') return { raw: path === '/17' ? Buffer.from('not audio') : path === '/18' ? Buffer.alloc(3_000_001, 1) : Buffer.from(`ID3 sound ${path}`) };
    let m;
    if (path === '/toolbox-service/v2/assets:search') return query.query === 'broken' ? fail(500, 'oops') : { totalResults: 3, creatorStoreAssets: [{ asset: { id: 1, name: 'One', description: '  long \n\n text ' + 'word '.repeat(80), durationSeconds: 1.5 } }, { asset: { id: 0, name: 'bad' } }, { voting: {} }, { asset: { id: 3, name: 'Three' } }] };
    if ((m = path.match(/^\/toolbox-service\/v2\/assets\/(.+)$/))) return m[1] === '404' ? fail(404, JSON.stringify({ message: 'no such asset' })) : { asset: { id: Number(m[1]), assetTypeId: m[1] === '16' ? 3 : 10, ...(Number(m[1]) >= 900 && Number(m[1]) < 1000 ? { textureId: Number(m[1]) + 1 } : {}) } };
    if ((m = path.match(/^\/asset-delivery-api\/v1\/assetId\/(\d+)$/))) return { 13: { location: 'https://evil.example/x' }, 14: fail(403, '{}'), 15: { errors: [{ code: 1, message: 'gone' }, { message: 'really' }] } }[m[1]] ?? { location: `https://c0.rbxcdn.com/${m[1]}` };
    if ((m = path.match(/^\/universes\/v1\/places\/(\d+)\/universe$/))) return m[1] === '404' ? fail(404, 'no such place') : { universeId: m[1] === '5' ? null : 7 };
    if ((m = path.match(/^\/assets\/v1\/assets\/(\d+)\/versions$/))) return m[1] === '403' ? fail(403, '{"message":"no scope"}') : { assetVersions: query.pageToken ? undefined : [{ path: `assets/${m[1]}/versions/12`, createTime: 'c', moderationResult: { moderationState: 'MODERATION_STATE_APPROVED' } }, { path: 'odd' }], nextPageToken: query.pageToken ? '' : 'p2' };
    if (path === '/assets/v1/assets') {
      const name = JSON.parse(fields.request).displayName, width = fields.fileContent.width;
      const mode = name === LABEL ? { 3: 'refused', 4: 'crash', 5: 'stuck' }[width] ?? 'slow' : name;
      if (mode === 'refused') return fail(400, JSON.stringify({ message: 'bad image', field: 'fileContent' }));
      if (mode === 'crash') return fail(502, 'gateway');
      if (mode === 'error') return operation('e1', true, { error: { code: 3, message: 'moderated' } });
      if (mode === 'no id') return operation('n1', true, { response: {} });
      if (mode === 'no path') return { done: false };
      if (mode === 'at once') return operation('d1', true, created(900));
      return operation(mode === 'stuck' ? 'stuck' : `slow${width ?? ''}`, false);
    }
    if ((m = path.match(/^\/assets\/v1\/operations\/(.+)$/))) {
      const count = polls[m[1]] = (polls[m[1]] ?? 0) + 1;
      if (m[1] === 'stuck' && count === 1) return fail(500, 'try later');
      return count === 1 ? operation(m[1], false) : operation(m[1], true, created(910));
    }
    if (path.startsWith('/assets/user-auth/')) {
      if (request.headers['x-csrf-token'] !== 'fresh') { csrf++; return { status: 403, body: 'token', headers: { 'x-csrf-token': 'fresh' } }; }
      if (path.endsWith('/assets')) { const name = JSON.parse(fields.request).displayName; return name === 'refused' ? fail(400, 'nope') : name === 'error' ? { error: { message: 'moderated' } } : name === 'at once' ? { done: true, response: { assetId: '77' } } : { operationId: 'u 1', done: false }; }
      return { done: true, response: { assetId: 78 } };
    }
    if ((m = path.match(/^\/(developer-products|game-passes)\/v\d\/universes\/(\d+)\/(?:developer-products|game-passes)(?:\/(\d+))?(\/creator)?$/))) {
      const pass = m[1] === 'game-passes', universe = Number(m[2]), id = m[3] && Number(m[3]);
      if (universe === 403) return fail(403, JSON.stringify({ errorMessage: 'no scope' }));
      if (universe === 401) return fail(401, '');
      if (universe === 429) return fail(429, '');
      if (!products.has(universe + m[1])) products.set(universe + m[1], new Map([[1, item(1, { name: 'Sword', price: '5', isForSale: 'true' }, pass)]]));
      const all = products.get(universe + m[1]);
      if (m[4] && !id) return query.pageToken || universe !== 7 ? { [pass ? 'gamePasses' : 'developerProducts']: [...all.values()] } : { [pass ? 'gamePasses' : 'developerProducts']: [], nextPageToken: 'p2' };
      if (m[4]) return all.get(id) ?? fail(404, JSON.stringify({ errorMessage: 'not found', errorCode: 'X' }));
      if (method === 'POST') { if (universe === 500) return fail(503, 'maybe'); if (fields.name === 'Rude') return fail(400, JSON.stringify({ errorMessage: 'moderated', field: 'name', hint: 'be nice' })); const made = item(++nextId, fields, pass); all.set(nextId, made); return made; }
      const old = all.get(id); if (!old) return fail(404, '{}');
      all.set(id, { ...old, ...(fields.name ? { name: fields.name } : {}), ...(fields.price ? { priceInformation: { defaultPriceInRobux: Number(fields.price) } } : {}), ...(fields.isForSale ? { isForSale: fields.isForSale === 'true' } : {}) });
      return { status: 204, body: '' };
    }
    if ((m = path.match(/^\/cloud\/v2\/universes\/(\d+)(?:\/places\/(\d+))?$/))) {
      if (m[1] === '404') return fail(404, JSON.stringify({ message: 'none' }));
      if (method === 'PATCH' && m[2] === '9') return fail(409, JSON.stringify({ message: 'in use' }));
      if (method === 'PATCH' && m[1] === '8' && !m[2]) return fail(403, JSON.stringify({ message: 'no scope' }));
      const start = m[2] ? { path: `universes/${m[1]}/places/${m[2]}`, displayName: 'Place', description: 'D', serverSize: 20, root: true, createTime: 'c', updateTime: 'u' } : { path: `universes/${m[1]}`, displayName: 'Game', description: 'D', visibility: 'PUBLIC', user: 'users/5', ageRating: 'AGE_RATING_9_PLUS', voiceChatEnabled: false, privateServerPriceRobux: 10, desktopEnabled: true, twitterSocialLink: { title: 't', uri: 'https://x.com/a' }, ...(m[1] === '6' ? {} : { rootPlace: `universes/${m[1]}/places/70` }), createTime: 'c' };
      const now = universes.get(path) ?? start;
      if (method === 'PATCH') { const next = { ...now }; for (const f of query.updateMask.split(',')) if (f in fields) next[f] = fields[f]; else delete next[f]; if (m[1] !== '11') universes.set(path, next); return next; }
      return now;
    }
    return fail(418, `no stand-in for ${host}${path}`);
  }

  const server = http.createServer(async (request, response) => {
    const chunks = []; for await (const c of request) chunks.push(c);
    const body = Buffer.concat(chunks), url = new URL(request.url, 'http://x'), [, host, ...rest] = url.pathname.split('/');
    let fields = {};
    if (request.headers['content-type']?.startsWith('multipart/')) for (const [key, value] of await new Response(body, { headers: { 'content-type': request.headers['content-type'] } }).formData()) {
      if (typeof value === 'string') { fields[key] = value; continue; }
      const bytes = Buffer.from(await value.arrayBuffer());
      // The two servers compress a re-encoded picture differently.
      fields[key] = { name: value.name, type: value.type, ...(png(bytes) ? { width: bytes.readUInt32BE(16), height: bytes.readUInt32BE(20) } : { sha256: createHash('sha256').update(bytes).digest('hex') }) };
    } else if (body.length) fields = JSON.parse(body);
    const query = Object.fromEntries([...url.searchParams].sort());
    const path = `/${rest.map(decodeURIComponent).join('/')}`;
    const out = answer(request.method, host, path, query, fields, request);
    if (query.updateMask) query.updateMask = query.updateMask.split(',').sort().join(); // the order means nothing
    log.push({ call: `${request.method} ${host}${path}`, query, fields, key: request.headers['x-api-key'], cookie: request.headers.cookie, csrf: request.headers['x-csrf-token'] });
    const known = out && typeof out.status === 'number';
    response.writeHead(known ? out.status : 200, { 'content-type': 'application/json', ...(known ? out.headers : {}) });
    response.end(out.raw ?? (known ? out.body : JSON.stringify(out)));
  });
  await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve));
  return { url: `http://127.0.0.1:${server.address().port}`, log, close: () => { server.closeAllConnections(); server.close(); } };
}
