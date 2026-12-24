// --setup, --list, --remove and --check in temporary home folders. Changes nothing on this PC.
// Usage: node tests/setup.mjs <server>
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { copyFileSync, existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, symlinkSync, utimesSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';

const built = path.resolve(process.argv[2]), system = process.env.SystemRoot;
const FLAG = '--auto-install-plugin', SECRET = 'secret-value';
const NODE = { command: 'cmd', args: ['/c', 'npx', '-y', '@chrrxs/robloxstudio-mcp@latest', FLAG, '--compact'], env: { SECRET_NAME: SECRET } };
// Every app: its name for --setup, its file, and where an entry is in it.
const JSON_APPS = {
  'claude-code': ['.claude.json', 'mcpServers'], 'claude-desktop': ['AppData/Roaming/Claude/claude_desktop_config.json', 'mcpServers'], cursor: ['.cursor/mcp.json', 'mcpServers'], vscode: ['AppData/Roaming/Code/User/mcp.json', 'servers'],
  'vscode-insiders': ['AppData/Roaming/Code - Insiders/User/mcp.json', 'servers'], antigravity: ['.gemini/antigravity/mcp_config.json', 'mcpServers'], gemini: ['.gemini/settings.json', 'mcpServers'], windsurf: ['.codeium/windsurf/mcp_config.json', 'mcpServers'],
  devin: ['AppData/Roaming/devin/mcp_config.json', 'mcpServers'], copilot: ['.copilot/mcp-config.json', 'mcpServers'], zed: ['AppData/Roaming/Zed/settings.json', 'context_servers'],
  cline: ['AppData/Roaming/Code/User/globalStorage/saoudrizwan.claude-dev/settings/cline_mcp_settings.json', 'mcpServers'], roo: ['AppData/Roaming/Code/User/globalStorage/rooveterinaryinc.roo-cline/settings/mcp_settings.json', 'mcpServers'],
  kiro: ['.kiro/settings/mcp.json', 'mcpServers'], lmstudio: ['.lmstudio/mcp.json', 'mcpServers'], qwen: ['.qwen/settings.json', 'mcpServers'], junie: ['.junie/mcp/mcp.json', 'mcpServers'], amazonq: ['.aws/amazonq/mcp.json', 'mcpServers'], kimi: ['.kimi/mcp.json', 'mcpServers'], augment: ['.augment/settings.json', 'mcpServers'],
  opencode: ['.config/opencode/opencode.json', 'mcp'],
};
const EXTRA = { 'claude-code': { type: 'stdio' }, vscode: { type: 'stdio' }, 'vscode-insiders': { type: 'stdio' }, copilot: { type: 'local', tools: ['*'] } };

let failures = 0, checks = 0;
const is = (actual, expected, what) => { assert.deepEqual(actual, expected, what); checks++; };
async function scenario(name, files, body) {
  const base = mkdtempSync(path.join(tmpdir(), 'rsmcp-setup-')), home = path.join(base, "My Home's"), own = path.join(home, '.robloxstudio-mcp'), exe = path.join(own, 'robloxstudio-mcp.exe');
  const at = (file) => path.join(home, file), put = (file, text) => { mkdirSync(path.dirname(at(file)), { recursive: true }); writeFileSync(at(file), typeof text === 'string' ? text : JSON.stringify(text, null, 2)); };
  mkdirSync(home);
  for (const [file, text] of Object.entries(files)) put(file, text);
  const env = { SystemRoot: system, SystemDrive: process.env.SystemDrive, TEMP: base, TMP: base, PATHEXT: '.COM;.EXE;.BAT;.CMD', PATH: `${system}\\System32`, USERPROFILE: home, APPDATA: at('AppData/Roaming'), LOCALAPPDATA: at('AppData/Local'), ROBLOX_STUDIO_PORT: '1' };
  const run = (args, program = built, more = {}) => new Promise((done) => {
    const child = spawn(program, args, { env: { ...env, ...more }, cwd: base, stdio: ['ignore', 'pipe', 'pipe'] });
    let out = ''; for (const s of [child.stdout, child.stderr]) s.on('data', (d) => { out += d; });
    child.on('close', (code) => { assert(!out.includes(SECRET), 'a key was printed'); done({ code, out }); });
  });
  const read = (file) => readFileSync(at(file), 'utf8'), json = (file) => JSON.parse(read(file));
  const backups = (dir = '.') => readdirSync(at(dir)).filter((f) => f.includes('.before-flex-'));
  try { await body({ home, own, exe, at, put, run, read, json, backups, env }); console.log(`ok   ${name}`); } catch (error) { failures++; console.log(`FAIL ${name}\n${error.stack}`); } finally { rmSync(base, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 }); }
}
const entry = (exe, app) => (app === 'opencode' ? { type: 'local', command: [exe, FLAG], enabled: true } : { ...EXTRA[app], command: exe, args: [FLAG] });
/** Starts what an app would start, and returns how many tools it offers. */
const tools = (command, args, env) => new Promise((done, fail) => {
  const child = spawn(command, args, { env: { ...env, ROBLOX_STUDIO_PORT: '64990' }, stdio: ['pipe', 'pipe', 'ignore'] });
  let text = ''; setTimeout(() => { child.kill(); fail(Error('no answer')); }, 15_000).unref();
  child.stdout.on('data', (d) => { text += d; const line = text.split('\n').find((l) => l.includes('"id":2')); if (line) { child.once('close', () => done(JSON.parse(line).result.tools.length)); child.stdin.end(); } });
  for (const m of [{ id: 1, method: 'initialize', params: { protocolVersion: '2025-06-18', capabilities: {}, clientInfo: { name: 'setup', version: '1' } } }, { id: 2, method: 'tools/list' }]) child.stdin.write(`${JSON.stringify({ jsonrpc: '2.0', ...m })}\n`);
});

await Promise.all([
  scenario('a PC without AI apps', {}, async ({ run, own, exe, at }) => {
    const { code, out } = await run(['--setup', '--yes']);
    is(code, 0); is(/No AI app was found/.test(out), true); is(readFileSync(exe).equals(readFileSync(built)), true); is(existsSync(path.join(own, '.env')), true); is(existsSync(at('AppData/Local/Roblox/Plugins/MCPPlugin.rbxmx')), true);
    is(existsSync(at('.claude.json')), false, 'no file for an app that is not there'); is(readFileSync(path.join(own, 'LICENSES.txt'), 'utf8').includes('MIT'), true);
    is((await run(['--version'])).out.trim(), JSON.parse(readFileSync(new URL('../npm/package.json', import.meta.url))).version, 'the npm package has the same version');
  }),

  scenario('every app, twice, and out again', { ...Object.fromEntries(Object.values(JSON_APPS).map(([file]) => [file, { mine: { a: 1 } }])), '.codex/config.toml': 'model = "x" # mine\n' }, async ({ run, exe, json, read, env, home }) => {
    const first = await run(['--setup', '--yes']); is(first.code, 0, first.out);
    for (const [app, [file, list]] of Object.entries(JSON_APPS)) is(json(file), { mine: { a: 1 }, [list]: { robloxstudio: entry(exe, app) } }, app);
    is(read('.codex/config.toml'), `model = "x" # mine\n\n[mcp_servers.robloxstudio]\ncommand = '''${exe}'''\nargs = ["${FLAG}"]\n`);
    const all = () => Object.fromEntries(readdirSync(home, { recursive: true }).filter((f) => /\.(json|toml|jsonc)(\.before-flex-\d+)?$/.test(f)).map((f) => [f, read(f)]));
    const before = all(); const again = await run(['--setup', '--yes'], exe);
    is([again.code, all()], [0, before], 'a second run changes nothing'); is(again.out.match(/already uses FLEX/g).length, 22); is(/up to date/.test(again.out), true);
    is((await run(['--list'])).out.match(/uses FLEX/g).length, 22);
    is(await tools(json('.cursor/mcp.json').mcpServers.robloxstudio.command, [FLAG], env) > 50, true, 'the entry starts the server');
    const check = await run(['--check']); is(/FLEX is set up in Claude Code, Claude Desktop, Codex/.test(check.out), true, check.out); is(/Studio plugin: Version/.test(check.out), true);
    is((await run(['--remove'])).code, 0);
    for (const [app, [file, list]] of Object.entries(JSON_APPS)) is(json(file), { mine: { a: 1 }, [list]: {} }, `${app} removed`);
    is(existsSync(path.join(home, 'AppData/Local/Roblox/Plugins/MCPPlugin.rbxmx')), false); is(existsSync(path.join(home, '.robloxstudio-mcp/.env')), true, 'keys stay');
  }),

  scenario('the original server is replaced', {
    '.claude.json': { mcpServers: { robloxstudio: NODE, board: { url: 'https://b' } }, projects: { 'D:/A': { mcpServers: { robloxstudio: NODE } }, 'd:/a': {} } },
    '.gemini/config/mcp_config.json': { mcpServers: { Roblox_Studio: { command: 'cmd.exe', args: ['/c', '%LOCALAPPDATA%\\Roblox\\mcp.bat'] }, 'robloxstudio-mcp': NODE } },
    'AppData/Roaming/Code/User/mcp.json': '\uFEFF{\r\n\t// mine\r\n\t"servers": {},\r\n\t"inputs": [],\r\n}\r\n', '.robloxstudio-mcp/.env': 'MINE_KEY=1\n', 'AppData/Local/Packages/Claude_x/LocalCache/Roaming/Claude/a.txt': '',
  }, async ({ run, exe, json, read, backups, at }) => {
    const seen = (await run(['--check'])).out; is(/\[LOOK\] Claude Code: It still starts the original/.test(seen) && /\[LOOK\] Antigravity/.test(seen), true, seen);
    const { code, out } = await run(['--setup', '--yes']); is(code, 0, out); is(/Claude Code +switched to FLEX/.test(out), true, out);
    const flex = { ...NODE, command: exe, args: [FLAG, '--compact'] };
    is(json('.claude.json'), { mcpServers: { robloxstudio: flex, board: { url: 'https://b' } }, projects: { 'D:/A': { mcpServers: { robloxstudio: flex } }, 'd:/a': {} } });
    is(JSON.parse(readFileSync(at(backups()[0]), 'utf8')).mcpServers.robloxstudio, NODE, 'the backup is the old file'); is(existsSync(at('.claude.json.lock')), false);
    is(Object.keys(json('.gemini/config/mcp_config.json').mcpServers), ['Roblox_Studio', 'robloxstudio-mcp'], "Roblox's own server stays"); is(json('.gemini/config/mcp_config.json').mcpServers['robloxstudio-mcp'], flex);
    const code_ = read('AppData/Roaming/Code/User/mcp.json'); is(code_.startsWith('\uFEFF{\r\n\t// mine\r\n\t"servers": {') && code_.endsWith('\t"inputs": [],\r\n}\r\n') && !/[^\r]\n/.test(code_), true, code_);
    is(json('AppData/Local/Packages/Claude_x/LocalCache/Roaming/Claude/claude_desktop_config.json').mcpServers.robloxstudio.command, exe, 'the Store version'); is(existsSync(at('AppData/Roaming/Claude')), false);
    is(read('.robloxstudio-mcp/.env'), 'MINE_KEY=1\n');
  }),

  scenario('files that cannot be changed stay as they are', { '.cursor/mcp.json': '{ "mcpServers": { ', '.kiro/settings/mcp.json': '[]', '.codex/config.toml': `key = ${SECRET}`, '.qwen/settings.json': '' }, async ({ run, read, json, exe, backups }) => {
    const { code, out } = await run(['--setup', '--yes']);
    is(code, 1); is(out.match(/NOT changed/g).length, 3, out); is(out.includes('"mcpServers": {') && out.includes('[mcp_servers.robloxstudio]'), true, 'shows what to paste');
    is([read('.cursor/mcp.json'), read('.kiro/settings/mcp.json'), read('.codex/config.toml')], ['{ "mcpServers": { ', '[]', `key = ${SECRET}`]); is(backups('.cursor'), []);
    is(json('.qwen/settings.json').mcpServers.robloxstudio, entry(exe), 'an empty file is fine');
    const check = await run(['--check']); is([check.code, /\[FIX\]  Cursor: Its settings file cannot be used/.test(check.out)], [1, true], check.out);
  }),

  scenario('only the named apps', { '.cursor/mcp.json': '{}', '.kiro/a': '' }, async ({ run, read, at, json, exe }) => {
    const wrong = await run(['--setup', 'curser']); is([wrong.code, /no app named "curser"/.test(wrong.out), existsSync(exe)], [1, true, false], 'nothing happens');
    is((await run(['--setup', 'Codex', 'cursor'])).code, 0); is(json('.cursor/mcp.json').mcpServers.robloxstudio, entry(exe)); is([read('.codex/config.toml').includes('robloxstudio'), existsSync(at('.kiro/settings'))], [true, false]);
    is((await run(['--remove', 'cursor'])).code, 0); is([json('.cursor/mcp.json').mcpServers, read('.codex/config.toml').includes('robloxstudio'), existsSync(at('AppData/Local/Roblox/Plugins/MCPPlugin.rbxmx'))], [{}, true, true]);
    is((await run(['--setup', 'claude'])).code, 0); is([json('.claude.json').mcpServers.robloxstudio.command, json('AppData/Roaming/Claude/claude_desktop_config.json').mcpServers.robloxstudio.command], [exe, exe]);
  }),

  scenario('an update while the old server runs, and linked files', { '.gemini/config/mcp_config.json': '{}', '.gemini/antigravity/a': '', '.robloxstudio-mcp/x.old': 'left over', 'real/mcp.json': '{}', '.cursor/a': '' }, async ({ run, exe, at, own, json }) => {
    let linked = true; try { symlinkSync(at('real/mcp.json'), at('.cursor/mcp.json')); } catch { linked = false; console.log('     (this PC does not allow links to files; not tested)'); }
    copyFileSync(path.join(system, 'System32/PING.EXE'), exe); const old = spawn(exe, ['-n', '60', '127.0.0.1'], { stdio: 'ignore' });
    try {
      is((await run(['--setup', '--yes'])).code, 0); is(readFileSync(exe).equals(readFileSync(built)), true); is(readdirSync(own).filter((f) => f.endsWith('.old')).length, 1); is(existsSync(path.join(own, 'x.old')), false);
      if (linked) { is(json('real/mcp.json').mcpServers.robloxstudio, entry(exe)); is(readdirSync(at('.cursor'), { withFileTypes: true }).find((f) => f.name === 'mcp.json').isSymbolicLink(), true, 'the link stays'); }
    } finally { old.kill(); await new Promise((r) => old.on('close', r)); }
  }),

  scenario('Claude Code holds its file', { '.claude.json': '{}' }, async ({ run, at, json, exe }) => {
    const lock = at('.claude.json.lock'); mkdirSync(lock); const renew = setInterval(() => existsSync(lock) && utimesSync(lock, new Date(), new Date()), 500);
    const waiting = run(['--setup', '--yes']); setTimeout(() => rmSync(lock, { recursive: true }), 1500); const { code } = await waiting; clearInterval(renew);
    is([code, json('.claude.json').mcpServers.robloxstudio.command], [0, exe], 'waits for it');
    writeFileSync(at('.claude.json'), '{}'); mkdirSync(lock); utimesSync(lock, new Date(Date.now() - 60_000), new Date(Date.now() - 60_000));
    is([(await run(['--setup', '--yes'])).code, existsSync(lock)], [0, false], 'a lock left by a crash');
  }),

  scenario('what the check says about the settings file', { '.robloxstudio-mcp/.env': `OPEN-CLOUD-API=${SECRET}\n${SECRET}\nROBLOX_STUDIO_FFMPEG=C:\\nowhere\\ffmpeg.exe\nBLENDER_PORT=1\n` }, async ({ run }) => {
    const { code, out } = await run(['--check'], built, { BLENDER_PORT: '2' });
    is(code, 1); for (const part of ['Rename it to ROBLOX_OPEN_CLOUD_API_KEY', 'Line 2 is not of the form', 'points to C:\\nowhere\\ffmpeg.exe', 'BLENDER_PORT is set in your AI app as well', 'Studio plugin: It is not in', 'Open Cloud key: Not set', 'FFmpeg: Not found']) is(out.includes(part), true, `${part}\n${out}`);
  }),
]);
console.log(`${checks} checks, ${failures} failed scenarios`);
process.exit(failures ? 1 : 0);
