// What our server adds to the original's tools: several scripts in one call, screenshots with a view, and tips.
// Usage: node tests/flex.mjs <server>
import assert from 'node:assert/strict';
import { connectPeer, open } from './parity.mjs';

const PORT = Number(process.env.PARITY_PORT ?? 63600), base = `http://127.0.0.1:${PORT}`;
const { rpc, close } = open('flex', PORT, process.argv[2], []);
let checks = 0, old = false, partly = false, broken = false, camera = 'user';
const check = (actual, expected, what) => { assert.deepEqual(actual, expected, what); checks++; };
const LONG = 'y'.repeat(700), FILES = { 'game.A': Array.from({ length: 100 }, (_, i) => `a${i + 1}`), 'game.B': ['b1', LONG, 'é'.repeat(700)], 'game.Big': Array.from({ length: 400 }, () => 'z'.repeat(200)) };
const pixels = Buffer.alloc(4 * 4 * 4, 0).map((_, i) => (i * 37) % 256).toString('base64');
// A stand-in for Studio with three scripts and a camera.
const answer = (endpoint, data) => {
  if (old && ['/api/edit-scripts', '/api/camera-view'].includes(endpoint)) return { response: { error: `Unknown endpoint: ${endpoint}` } };
  switch (endpoint) {
    case '/api/get-script-source': {
      const lines = FILES[data.instancePath]; if (!lines) return { response: { error: `Instance not found: ${data.instancePath}` } };
      const from = data.startLine ?? 1, to = Math.min(data.endLine ?? lines.length, lines.length);
      return { response: { instancePath: data.instancePath, className: 'Script', lineCount: lines.length, revision: 'r1', numberedSource: lines.slice(from - 1, to).map((l, i) => `${from + i}: ${l}`).join('\n'), startLine: from, endLine: to, isPartial: data.startLine !== undefined } };
    }
    case '/api/execute-luau': return { response: { success: data.code !== 'fail .Source = 1', returnValue: data.code.includes('big') ? 'x'.repeat(11_000) : '1', output: [] } };
    case '/api/camera-view': if (data.path === 'game.Gone') return { response: { error: 'Instance not found: game.Gone' } }; camera = data.back ? 'user' : 'moved'; return { response: data.back ? { success: true } : { success: true, from: [0, 1, 2], to: [0, 0, 0] } };
    case '/api/capture-studio': seenBy.push(camera); return broken ? { response: { error: 'no picture' } } : { response: { success: true, width: 4, height: 4, encoding: 'rgba8', data: pixels, source: 'StudioCaptureService' } };
    case '/api/find-and-replace-in-scripts':
    case '/api/edit-scripts': if (partly) return { response: { scripts: [], warnings: ['w'], failed: [{}], partial: true, message: 'm' } }; // else as below
    default: return { response: { success: true, echo: data } };
  }
};
const seen = [], seenBy = [], sockets = [];
try {
  await rpc('initialize', { protocolVersion: '2025-06-18', capabilities: {}, clientInfo: { name: 'flex', version: '1' } });
  sockets.push((await connectPeer(base, 'peer:edit', 'edit', seen, undefined, {}, answer)).ws);
  const raw = async (name, args) => { seen.length = 0; return (await rpc('tools/call', { name, arguments: args })).result; };
  const call = async (name, args) => { const r = await raw(name, args); const s = r.structuredContent; return !s ? r.content[0].text : s.error === 'tool_failed' ? s.message : s; };

  // Reading several scripts: only the lines asked for, long lines cut, one bad path does not spoil the rest.
  const read = await call('get_script_source', { scripts: [{ instancePath: 'game.A', line_range: '2-3, 99-' }, { instancePath: 'game.B' }, { instancePath: 'game.No' }] });
  check(read, { scripts: [
    { path: 'game.A', lineCount: 100, revision: 'r1', source: '2: a2\n3: a3\n...\n99: a99\n100: a100' },
    { path: 'game.B', lineCount: 3, revision: 'r1', source: `1: b1\n2: ${'y'.repeat(597)}... (+103 characters)\n3: ${'é'.repeat(597)}... (+103 characters)` },
    { path: 'game.No', error: 'Instance not found: game.No' }] }, 'read');
  const big = (await call('get_script_source', { scripts: [{ instancePath: 'game.Big' }, { instancePath: 'game.A', line_range: '1' }] })).scripts;
  assert(big[0].source.length <= 60_000 && big[0].source.endsWith('z') && big[0].note && big[1].source === '' && big[1].note); checks++;
  check((await raw('get_script_source', { scripts: [{ instancePath: 'game.No' }] })).isError, true, 'nothing read');
  check((await raw('get_script_source', { instancePath: 'game.B' })).structuredContent.source.includes(LONG), true, 'one script alone is never cut');
  for (const [args, message] of [[{ scripts: [{ instancePath: 'game.A', line_range: '1-2,x' }] }, 'scripts[0].line_range must look like "10-20" or "10-20,50-60"'], [{}, "Input validation error: Invalid arguments for tool get_script_source: data must have required property 'instancePath'"]]) { check(await call('get_script_source', args), message, message); check(seen.length, 0, 'Studio is not asked'); }

  // Editing several scripts goes to Studio as one request.
  const edits = [{ old_string: 'a', new_string: 'b' }, { old_string: 'c', new_string: '', line_range: '9' }];
  await call('edit_script_lines', { scripts: [{ instancePath: 'game.A', edits, expected_revision: 'r1' }, { instancePath: 'game.B', edits: [edits[0]] }], dry_run: true });
  check(seen.map((r) => [r.endpoint, r.data]), [['/api/edit-scripts', { scripts: [{ instancePath: 'game.A', edits: [edits[0], { old_string: 'c', new_string: '', startLine: 9 }], expectedRevision: 'r1' }, { instancePath: 'game.B', edits: [edits[0]] }], dryRun: true }]], 'edit');
  await call('edit_script_lines', { scripts: [{ instancePath: 'game.A', edits: [edits[0]] }], all_or_none: true }); check(seen[0].data.allOrNone, true, 'all or none');
  partly = true; const part = await raw('edit_script_lines', { scripts: [{ instancePath: 'game.A', edits: [edits[0]] }] }); partly = false;
  check([part.isError, Object.keys(part.structuredContent)], [undefined, ['message', 'partial', 'failed', 'warnings', 'scripts']], 'what failed comes first');
  partly = true; const some = await raw('find_and_replace_in_scripts', { pattern: 'a', replacement: 'b', all_or_none: true }); partly = false;
  check([some.isError, Object.keys(some.structuredContent)[0], seen[0].data], [undefined, 'message', { pattern: 'a', replacement: 'b', allOrNone: true }], 'replacing in several scripts');
  for (const [args, message] of [[{ instancePath: 'game.A', scripts: [{ instancePath: 'game.A', edits }] }, 'edit_script_lines takes either scripts or one script with instancePath, not both'], [{ scripts: [{ instancePath: 'game.A', edits, expected_revision: '' }] }, 'edit_script_lines scripts[0] expected_revision must be a nonempty string'], [{ scripts: [{ instancePath: 'game.A', edits: [{ old_string: 'a', new_string: 'b', line_range: '1-2' }] }] }, 'edit_script_lines scripts[0].edits[0] line_range must be a single line like "42"']]) { check(await call('edit_script_lines', args), message, message); check(seen.length, 0, 'Studio is not asked'); }

  // Tips only where a tool does it better.
  const tip = async (code) => (await call('execute_luau', { code })).tip?.match(/edit_script_lines|get_script_source|capture_screenshot/)[0];
  for (const [code, tool] of [['s.Source = x', 'edit_script_lines'], ['E:UpdateSourceAsync(s, f)', 'edit_script_lines'], ['local m = Instance.new("Script") m.Source = x', undefined], ['Instance.new("Part") s.Source = x', 'edit_script_lines'], ['if s.Source == x then end', undefined], ['return s.Source --big', 'get_script_source'], ['return s.Source', undefined], ['workspace.CurrentCamera.CFrame = c', 'capture_screenshot'], ['return big', undefined], ['fail .Source = 1', undefined]]) check(await tip(code), tool, code);

  // A view: the camera moves, the picture is taken, the camera goes back. Also when the picture fails.
  const steps = () => seen.map((r) => r.endpoint.replace('/api/', '') + (r.data?.back ? ' back' : ''));
  const shown = await raw('capture_screenshot', { view: { path: 'game.A', side: 'top', junk: 1 }, format: 'png' });
  check([steps(), seen[0].data, seenBy.at(-1), camera], [['camera-view', 'capture-studio', 'camera-view back'], { path: 'game.A', side: 'top' }, 'moved', 'user'], 'view');
  check([shown.content.some((c) => c.type === 'image'), shown.structuredContent.view, /do not fit simulate_mouse_input/.test(shown.structuredContent.message)], [true, { from: [0, 1, 2], to: [0, 0, 0] }, true], 'picture');
  await call('capture_screenshot', { view: { from: [1, 2, 3], to: [0, 0, 0] }, frames: 2, interval_ms: 10, grid: true }); check(steps(), ['camera-view', 'capture-studio', 'capture-studio', 'camera-view back'], 'sequence');
  await call('capture_screenshot', {}); check([steps(), seenBy.at(-1)], [['capture-studio'], 'user'], 'without a view nothing moves');
  broken = true; const failed = await raw('capture_screenshot', { view: { path: 'game.A' } }); check([failed.isError, steps().at(-1), camera], [true, 'camera-view back', 'user'], 'failed picture'); broken = false;
  check(await call('capture_screenshot', { view: { path: 'game.Gone' } }), 'Instance not found: game.Gone', 'no such object');
  const two = seenBy.length; await Promise.all([raw('capture_screenshot', { view: { path: 'game.A' } }), raw('capture_screenshot', {}), raw('capture_screenshot', { view: { path: 'game.B' } })]); check([seenBy.slice(two).sort(), camera], [['moved', 'moved', 'user'], 'user'], 'three at once');
  for (const [view, message] of [[{}, 'view needs the path of an object, or from and to as [x, y, z]'], [{ from: [1, 2, 3] }, 'view needs the path of an object, or from and to as [x, y, z]'], [{ path: 'game.A', side: 'inside' }, 'Input validation error: Invalid arguments for tool capture_screenshot: data/view/side must be equal to one of the allowed values']]) check(await call('capture_screenshot', { view }), message, message);

  // Roblox's own UI is only in the window, so Studio is not asked for its own picture. Saving never touches a window with another name.
  await raw('capture_screenshot', { roblox_ui: true }); check(steps().includes('capture-studio'), false, 'Roblox UI');
  const NO_WINDOW = process.platform === 'win32' ? /^The place was not saved: no Roblox Studio window shows the place 'Fake'/ : /only implemented on Windows/;
  assert.match(await call('save_place', {}), NO_WINDOW); checks++; check(seen.length, 0, 'saving does not ask the plugin');

  // A Studio that still runs the older plugin.
  old = true; const RESTART = 'This Studio still runs an older plugin. Restart Studio, then try again.';
  check([await call('capture_screenshot', { view: { path: 'game.A' } }), await call('edit_script_lines', { scripts: [{ instancePath: 'game.A', edits }] })], [RESTART, RESTART], 'old plugin');
  sockets.push((await connectPeer(base, 'peer:server', 'server', seen, undefined, {}, answer)).ws); await connectPeer(base, 'peer:client', 'client-1', seen, undefined, { transportPeerId: 'peer:server' }, answer);
  check((await call('capture_screenshot', { view: { path: 'game.A' } })).startsWith('view works while the place is edited.'), true, 'playtest');
  check(await call('save_place', {}), 'Studio cannot save during a playtest. Stop the playtest, then save.', 'no saving during a playtest');
  console.log(`${checks} checks passed`);
} finally { for (const s of sockets) s?.close(); close(); }
