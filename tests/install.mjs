// install.ps1 in a temporary home folder with stand-ins for winget and cargo. Changes nothing on this PC.
// Usage: node tests/install.mjs   (after cargo build --release)
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync, copyFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const root = path.dirname(path.dirname(fileURLToPath(import.meta.url))), system = process.env.SystemRoot;
const built = readFileSync(path.join(root, 'target/release/robloxstudio-mcp.exe'));
const ENTRY = { command: 'cmd', args: ['/c', 'npx', '--compact', '--auto-install-plugin'], env: { SECRET_NAME: 'secret-value' } };
const REPAIR = `function Add-AppxPackage { throw 'no' }; function Install-PackageProvider { }; function Install-Module { cmd /c 'echo module>>"%LOG%"' }
function Repair-WinGetPackageManager { mkdir -Force "$env:LOCALAPPDATA\\Microsoft\\WindowsApps" | Out-Null; copy $env:SPARE "$env:LOCALAPPDATA\\Microsoft\\WindowsApps\\winget.cmd" }`;

async function run(name, { winget = 0, cargo, entry, settings, missing }, check) {
  const base = mkdtempSync(path.join(tmpdir(), 'rsmcp-install-')), home = path.join(base, "My Home's"), bin = path.join(base, 'bin'), log = path.join(base, 'log.txt');
  const own = path.join(home, '.robloxstudio-mcp'), exe = path.join(own, 'robloxstudio-mcp.exe'), config = path.join(home, '.claude.json');
  for (const dir of [own, bin]) mkdirSync(dir, { recursive: true });
  const standIn = (program, code, file = path.join(bin, `${program}.cmd`)) => { writeFileSync(file, `@echo ${program} %*>>"%LOG%"\r\n@exit /b ${code}\r\n`); return file; };
  const spare = standIn('winget', winget, missing ? path.join(base, 'spare.cmd') : undefined);
  if (cargo !== undefined) standIn('cargo', cargo);
  // Two folder names that differ only in case, as Claude's config can have.
  if (entry) writeFileSync(config, JSON.stringify({ projects: { 'D:/A': {}, 'd:/a': {} }, mcpServers: { robloxstudio: entry } }));
  if (settings) writeFileSync(path.join(own, '.env'), settings);
  let running;
  if (entry) { copyFileSync(path.join(system, 'System32/PING.EXE'), exe); running = spawn(exe, ['-n', '60', '127.0.0.1'], { stdio: 'ignore' }); }
  const env = { SystemRoot: system, SystemDrive: process.env.SystemDrive, TEMP: base, TMP: base, PATHEXT: '.COM;.EXE;.BAT;.CMD', PATH: [bin, `${system}\\System32`, `${system}\\System32\\WindowsPowerShell\\v1.0`].join(';'), USERPROFILE: home, LOCALAPPDATA: path.join(home, 'Local'), APPDATA: path.join(home, 'Roaming'), LOG: log, SPARE: spare };
  const script = path.join(root, 'install.ps1'), how = missing ? ['-Command', `${REPAIR}; & '${script.replaceAll("'", "''")}'`] : ['-File', script];
  const child = spawn('powershell.exe', ['-NoProfile', '-NonInteractive', '-ExecutionPolicy', 'Bypass', ...how], { env, cwd: base, stdio: ['ignore', 'pipe', 'pipe'] });
  let out = ''; for (const s of [child.stdout, child.stderr]) s.on('data', (d) => { out += d; });
  const code = await new Promise((r) => child.on('close', r));
  const calls = existsSync(log) ? readFileSync(log, 'utf8').split(/\r?\n/).filter(Boolean).map((l) => l.trim()) : [];
  try {
    check({ code, calls, exe, own, out: out.replace(/\s+/g, ' '), files: readdirSync(own).sort(), backups: readdirSync(home).filter((f) => f.includes('.before-flex-')).map((f) => readFileSync(path.join(home, f), 'utf8')), claude: () => existsSync(config) && JSON.parse(readFileSync(config, 'utf8')).mcpServers.robloxstudio, installed: () => assert.ok(readFileSync(exe).equals(built)), settings: () => readFileSync(path.join(own, '.env'), 'utf8') });
    console.log(`ok   ${name}`); return true;
  } catch (error) { console.log(`FAIL ${name}\n${error.message}\n${out}\n${calls.join('\n')}`); return false; } finally { if (running) { running.kill(); await new Promise((r) => running.on('close', r)); } rmSync(base, { recursive: true, force: true, maxRetries: 5 }); }
}

const FFMPEG = 'winget install --id Gyan.FFmpeg --exact --source winget --accept-package-agreements --accept-source-agreements --disable-interactivity';
const flex = (exe, ...more) => ({ command: exe, args: ['--auto-install-plugin', ...more] });
const example = readFileSync(path.join(root, '.env.example'), 'utf8');
const fine = await Promise.all([
  run('first install', {}, (r) => { assert.equal(r.code, 0); assert.deepEqual(r.calls, [FFMPEG]); r.installed(); assert.equal(r.settings(), example); assert.ok(!r.claude() && !/WARNING/.test(r.out) && /No AI app was found/.test(r.out)); }),
  run('update while the old server runs', { entry: ENTRY, settings: 'MINE=1', cargo: 0, winget: -1978335189 }, (r) => {
    assert.equal(r.code, 0); assert.deepEqual(r.calls, [FFMPEG, 'cargo build --release --bins']); assert.deepEqual(r.claude(), { ...flex(r.exe, '--compact'), env: ENTRY.env }); r.installed(); assert.equal(r.settings(), 'MINE=1');
    assert.ok(r.files.some((f) => f.endsWith('.old')) && r.backups[0].includes('secret-value') && !r.out.includes('secret-value'));
  }),
  run('winget is missing', { missing: true }, (r) => { assert.equal(r.code, 0); assert.deepEqual(r.calls, ['module', FFMPEG]); r.installed(); assert.ok(!/WARNING/.test(r.out)); }),
  run('FFmpeg fails', { winget: 5, entry: ENTRY }, (r) => { assert.equal(r.code, 0); assert.match(r.out, /WARNING: winget could not install FFmpeg \(code 5\)/); assert.equal(r.claude().command, r.exe); r.installed(); }),
  run('the build fails', { cargo: 1, entry: ENTRY }, (r) => { assert.notEqual(r.code, 0); assert.deepEqual(r.claude(), ENTRY); assert.ok(!r.backups.length); }),
]);
process.exit(fine.every(Boolean) ? 0 : 1);
