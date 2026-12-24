// import_from_blender with a real Blender: without a window, with factory settings, a scene made here and its own port.
// Roblox's upload is a stand-in, and so is Studio. Never touches an open Blender or a .blend file.
// Usage: node tests/blender.mjs <debug build of the Rust server> <blender.exe>
// Needs both MCP add-ons in Blender's user folder: "MCP" by Blender Lab as an extension and "MCP for Blender".
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { existsSync, mkdtempSync, readFileSync, readdirSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:http';
import { connect } from 'node:net';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { connectPeer, open } from './parity.mjs';

const [rustExe, blender] = process.argv.slice(2), dir = mkdtempSync(path.join(tmpdir(), 'rsmcp-blender-'));
const odd = 'Pet "é"\' \\ """';
// A textured cube with a modifier and a child, a heavy mesh, a hidden one, an empty, and one with an awkward name.
const SCENE = `
import bpy
bpy.ops.wm.read_homefile(use_empty=True)
def add(name, kind, **more):
    getattr(bpy.ops.mesh, kind)(**more); o = bpy.context.object; o.name = name; return o
pet = add("Pet", "primitive_cube_add", size=2); pet.scale = (1, 2, 3); pet.modifiers.new("s", "SUBSURF").levels = 1
image = bpy.data.images.new("fur", 8, 8); image.pack(); m = bpy.data.materials.new("m"); m.use_nodes = True
node = m.node_tree.nodes.new("ShaderNodeTexImage"); node.image = image
m.node_tree.links.new(node.outputs[0], next(n for n in m.node_tree.nodes if n.type == "BSDF_PRINCIPLED").inputs["Base Color"]); pet.data.materials.append(m)
add("Eye", "primitive_cube_add", size=0.1).parent = pet
add("Heavy", "primitive_uv_sphere_add", segments=200, ring_count=100, location=(9, 0, 0))
add("Hidden", "primitive_cube_add").hide_set(True)
add(${JSON.stringify(odd)}, "primitive_cube_add")
bpy.ops.object.empty_add(); bpy.context.object.name = "Empty"
bpy.ops.object.select_all(action="DESELECT")
`;
// Without a window Blender runs no timers, so the second add-on refuses to start: here it is told there is a window, and its queue is emptied by hand.
const OTHER = (port) => `
import importlib.util, os, time, types, bpy
s = importlib.util.spec_from_file_location("blender_mcp", os.path.join(os.environ["APPDATA"], "Blender Foundation", "Blender", "5.3", "scripts", "addons", "blender_mcp.py"))
m = importlib.util.module_from_spec(s); s.loader.exec_module(m)
m._register_edit_capture_handlers = lambda: None
m.bpy = types.SimpleNamespace(app=types.SimpleNamespace(background=False, timers=bpy.app.timers))
server = m.BlenderMCPServer(port=${port}); server.start(); m.bpy = bpy
while True: server._drain_command_queue(); time.sleep(0.02)
`;

/** Runs Python in Blender in the add-on's own words. */
const inBlender = (port, lab, code) => new Promise((resolve, reject) => {
  const s = connect(port, '127.0.0.1'); let text = '';
  s.on('error', reject); s.on('data', (d) => { text += d; try { const a = JSON.parse(text.replace(/\0$/, '')); s.end(); resolve(a.stdout ?? a.result?.result ?? a.message); } catch { /* not complete yet */ } });
  s.write(lab ? `${JSON.stringify({ type: 'execute', code, strict_json: true })}\0` : JSON.stringify({ type: 'execute_code', params: { code } }));
});
const glb = (file) => { const data = readFileSync(file); assert.equal(data.toString('latin1', 0, 4), 'glTF'); return JSON.parse(data.toString('utf8', 20, 20 + data.readUInt32LE(12))); };

async function run(name, lab, port) {
  const blenderPort = port + 5, own = mkdtempSync(path.join(dir, `${name}-`)), log = [];
  const child = spawn(blender, ['--background', '--factory-startup', '--online-mode', ...(lab ? ['--addons', 'bl_ext.user_default.mcp', '--command', 'blender_mcp', '--port', `${blenderPort}`] : ['--python-expr', OTHER(blenderPort)])], { stdio: ['ignore', 'pipe', 'pipe'] });
  let out = ''; for (const s of [child.stdout, child.stderr]) s.on('data', (d) => { out += d; });
  const web = createServer((req, res) => { const parts = []; req.on('data', (d) => parts.push(d)); req.on('end', () => { log.push({ url: req.url, key: req.headers['x-api-key'], body: Buffer.concat(parts) }); res.end(JSON.stringify({ path: 'operations/1', done: true, response: { assetId: '777' } })); }); });
  await new Promise((r) => web.listen(0, '127.0.0.1', r));
  // The key comes from the settings file.
  const settings = path.join(own, '.env'); writeFileSync(settings, `ROBLOX_OPEN_CLOUD_API_KEY="key-file"\nROBLOX_CREATOR_GROUP_ID=5 # ours\nBLENDER_PORT=${blenderPort}\n`);
  const servers = [], start = async (at, more) => {
    const s = open(name, at, rustExe, [], { TEMP: own, TMP: own, ROBLOX_STUDIO_TEST_WEB: `http://127.0.0.1:${web.address().port}`, ...more }); servers.push(s);
    await s.rpc('initialize', { protocolVersion: '2025-06-18', capabilities: {}, clientInfo: { name: 'blender', version: '1' } });
    s.child.stdin.write('{"jsonrpc":"2.0","method":"notifications/initialized"}\n');
    return async (args = {}) => { const { result } = await s.rpc('tools/call', { name: 'import_from_blender', arguments: args }); return result.structuredContent ?? { text: result.content[0].text }; };
  };
  let peer;
  try {
    const keyed = await start(port, { ROBLOX_STUDIO_ENV_FILE: settings }), keyless = await start(port + 1, { BLENDER_PORT: `${blenderPort}` }), alone = await start(port + 2, { BLENDER_PORT: '1' });
    for (const end = Date.now() + 60000; ;) { try { await inBlender(blenderPort, lab, 'print(1)'); break; } catch (e) { if (Date.now() > end) throw new Error(`Blender did not start: ${e}\n${out}`); await new Promise((r) => setTimeout(r, 300)); } }
    await inBlender(blenderPort, lab, SCENE);

    assert.match((await alone()).message, /does not answer on port 1\b/);
    assert.match((await keyless()).message, /Nothing is selected/);
    assert.match((await keyless({ object_names: ['Nope', 'Pet'] })).message, /open in Blender: Nope$/);
    assert.match((await keyless({ object_names: ['Empty'] })).message, /no visible mesh/);
    assert.match((await keyless({ object_names: ['Hidden'] })).message, /no visible mesh/);
    const awkward = await keyless({ object_names: [odd] }); assert.ok(awkward.success && glb(awkward.file).nodes[0].name === odd, JSON.stringify(awkward));

    // The selection is exported with its modifier and texture, and stays as it was, also from edit mode.
    await inBlender(blenderPort, lab, 'import bpy\nbpy.data.objects["Pet"].select_set(True)\nbpy.context.view_layer.objects.active = bpy.data.objects["Pet"]\nbpy.ops.object.mode_set(mode="EDIT")');
    const saved = await keyless({ name: 'My: pet' });
    assert.deepEqual([saved.uploaded, path.basename(saved.file), saved.blender.triangles], [false, 'My_ pet.glb', { Pet: 48 }]); assert.match(saved.message, /no Open Cloud key/);
    const { x, y, z } = saved.blender.size; assert.ok(x < y && z < y && x < z, JSON.stringify(saved.blender.size)); // 1 wide, 3 high, 2 deep
    const model = glb(saved.file); assert.deepEqual([model.meshes.length, model.images.length, model.animations], [1, 1, undefined]);
    assert.match(await inBlender(blenderPort, lab, 'import bpy\nprint([o.name for o in bpy.context.view_layer.objects if o.select_get()], bpy.context.view_layer.objects.active.name)'), /\['Pet'\] Pet/);
    assert.equal(log.length, 0);

    assert.match((await keyed({ object_names: ['Pet'] })).message, /No Studio Peer is connected/); assert.equal(log.length, 0);
    const seen = []; let reply = { success: true, instances: [{ path: 'game.Workspace.Pet' }] };
    peer = await connectPeer(`http://127.0.0.1:${port}`, 'peer:edit', 'edit', seen, undefined, {}, () => ({ response: reply }));
    const heavy = await keyed({ object_names: ['Heavy'] }); assert.ok(!heavy.success && /at most 20000 triangles.*"Heavy"/.test(heavy.error)); assert.equal(log.length, 0);
    const done = await keyed({ object_names: ['Pet'], position: { x: 1, y: 2, z: 3 } });
    assert.deepEqual([done.success, done.assetId, done.inserted, Object.keys(done.blender.triangles).sort()], [true, '777', reply, ['Eye', 'Pet']]);
    assert.deepEqual([seen[0].endpoint, seen[0].data], ['/api/insert-asset', { assetId: 777, parentPath: 'game.Workspace', position: { x: 1, y: 2, z: 3 } }]);
    assert.ok(log.length === 1 && log[0].key === 'key-file' && log[0].body.includes('model/gltf-binary') && log[0].body.includes(readFileSync(done.file)) && /"groupId":"?5/.test(log[0].body.toString('latin1')));
    reply = { error: 'not trusted' };
    const kept = await keyed({ object_names: ['Pet'], parentPath: 'game.X' }); assert.ok(!kept.success && kept.assetId === '777' && /asset 777.*not trusted.*insert_asset/.test(kept.error), JSON.stringify(kept));
    console.log(`ok   ${name}: ${readdirSync(path.join(own, 'robloxstudio-mcp', 'blender')).length} files`);
    return true;
  } catch (error) { console.log(`FAIL ${name}\n${error.stack}\n${out.slice(-1500)}`); return false; } finally { peer?.ws?.close(); for (const s of servers) s.close(); web.close(); child.kill(); }
}

assert.ok(existsSync(blender), 'pass the path of blender.exe');
const port = Number(process.env.PARITY_PORT ?? 61600);
const fine = await Promise.all([run('Blender Lab', true, port), run('MCP for Blender', false, port + 10)]);
process.exit(fine.every(Boolean) ? 0 : 1);
