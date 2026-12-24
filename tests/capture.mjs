// Screenshots, frame sequences, the device matrix, videos and MicroProfiler captures against the original Node server and the Rust server.
// Pictures "from the window" are taken of an off-screen stand-in window, never of a real Studio.
// Usage: node tests/capture.mjs <node-server-index.js> <rust-exe> [scenario filter]
// Needs `cargo build --release --bins --examples`. Videos come from a stand-in for FFmpeg. With TEST_FFMPEG=<ffmpeg.exe>
// one more scenario, "real ffmpeg", records the stand-in window.
import { spawn } from 'node:child_process';
import { createHash } from 'node:crypto';
import { copyFileSync, existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, statSync, utimesSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { isDeepStrictEqual } from 'node:util';
import { crc32, deflateSync, inflateSync } from 'node:zlib';
import { compare, connectPeer, normal, open } from './parity.mjs';

const ok = (more = {}) => ({ response: { success: true, ...more } });
const dir = mkdtempSync(path.join(tmpdir(), 'rsmcp-capture-'));

// --- pictures -------------------------------------------------------------------------------------

function pixels(width, height, color = (x, y) => [x * 7, y * 5, x + y]) {
  const data = Buffer.alloc(width * height * 4, 255);
  for (let i = 0; i < width * height; i++) data.set(color(i % width, Math.floor(i / width)).map((v) => v & 255), i * 4);
  return data;
}
function png(width, height, rgba) {
  const chunk = (type, data) => { const body = Buffer.concat([Buffer.from(type), data]); const out = Buffer.alloc(body.length + 8); out.writeUInt32BE(data.length); body.copy(out, 4); out.writeUInt32BE(crc32(body), body.length + 4); return out; };
  const head = Buffer.alloc(13); head.writeUInt32BE(width); head.writeUInt32BE(height, 4); head.set([8, 6], 8);
  const rows = Buffer.alloc((width * 4 + 1) * height);
  for (let y = 0; y < height; y++) rgba.copy(rows, y * (width * 4 + 1) + 1, y * width * 4, (y + 1) * width * 4);
  return Buffer.concat([Buffer.from('\x89PNG\r\n\x1a\n', 'latin1'), chunk('IHDR', head), chunk('IDAT', deflateSync(rows)), chunk('IEND', Buffer.alloc(0))]);
}
/** The size and a fingerprint of the pixels of a PNG; two files with the same picture can differ in bytes. */
function readPng(file) {
  const width = file.readUInt32BE(16), height = file.readUInt32BE(20), size = { 2: 3, 6: 4 }[file[25]], parts = [];
  for (let at = 8; at < file.length; at += file.readUInt32BE(at) + 12) if (file.toString('latin1', at + 4, at + 8) === 'IDAT') parts.push(file.subarray(at + 8, at + 8 + file.readUInt32BE(at)));
  const raw = inflateSync(Buffer.concat(parts)), line = width * size, out = Buffer.alloc(line * height);
  for (let y = 0; y < height; y++) for (let x = 0; x < line; x++) {
    const a = x >= size ? out[y * line + x - size] : 0, b = y ? out[(y - 1) * line + x] : 0, c = y && x >= size ? out[(y - 1) * line + x - size] : 0;
    const p = a + b - c, [pa, pb, pc] = [Math.abs(p - a), Math.abs(p - b), Math.abs(p - c)];
    out[y * line + x] = raw[y * (line + 1) + 1 + x] + [0, a, b, (a + b) >> 1, pa <= pb && pa <= pc ? a : pb <= pc ? b : c][raw[y * (line + 1)]];
  }
  const rgb = size === 3 ? out : out.filter((_, i) => i % 4 !== 3);
  return { width, height, pixels: createHash('sha256').update(rgb).digest('hex').slice(0, 16) };
}
/** Size and color sampling. The two encoders write different bytes for the same picture and quality. */
function readJpeg(file) {
  for (let at = 2; at < file.length; at += 2 + file.readUInt16BE(at + 2)) {
    if (file[at + 1] >= 0xc0 && file[at + 1] <= 0xc2) return { width: file.readUInt16BE(at + 7), height: file.readUInt16BE(at + 5), sampling: [file[at + 11], file[at + 14], file[at + 17]] };
  }
  throw new Error('not a JPEG');
}
const read = (item) => { const file = Buffer.from(item.data, 'base64'); if (file.toString('latin1', 0, 9) === 'sheet-jpg') return item; return { ...item, data: file[0] === 0x89 ? readPng(file) : readJpeg(file) }; };

const raw = (width, height, more = {}, color) => ok({ encoding: 'rgba8', source: 'StudioCaptureService', width, height, data: pixels(width, height, color).toString('base64'), ...more });
const either = (width, height, more = {}, color) => (data) => data.encoding === 'png' ? ok({ encoding: 'png', source: 'StudioCaptureService', width, height, data: png(width, height, pixels(width, height, color)).toString('base64'), ...more }) : raw(width, height, more, color);
const black = () => [0, 0, 0];
let seed = 1; const noise = () => [0, 0, 0].map(() => (seed = (seed * 48271) % 2147483647) >> 7);

// --- the stand-in window --------------------------------------------------------------------------

/** Answers /api/capture-markers and draws the markers in the window. `view` is the viewport's place in it. */
const markers = (view, more = {}) => async (data, role, studio) => {
  studio.actions.push(data.action);
  const own = typeof more[data.action] === 'function' ? more[data.action](studio) : more[data.action];
  const [x, y, w, h] = view, [right, bottom, midX, midY] = [x + w - 12, y + h - 12, x + Math.round(w / 2) - 6, y + Math.round(h / 2) - 6];
  const size = more.size ?? [w, h];
  if (data.action === 'show' && !more.invisible) await studio.draw(more.edges ? [[x, midY], [right, midY], [midX, y], [midX, bottom]] : [[x, y], [right, y], [x, bottom], [right, bottom]]);
  if (data.action === 'hide') await studio.draw([]);
  if (own !== undefined) return own;
  return ok({ captureId: 'cap-1', viewportWidth: size[0], viewportHeight: size[1], markerSize: 12, ...(more.edges ? { markerLayout: 'edges' } : {}) });
};
// With some display scalings the original reads only the top left part of a window, so the places compared stay there.
const view = [40, 50, 640, 360];
/** The true pixels of the stand-in window (900x600) at a place in it. */
const truth = ([x, y, w, h]) => readPng(png(w, h, pixels(w, h, (px, py) => [Math.floor(Math.floor((x + px) / 10) * 2550 / 900), Math.floor(Math.floor((y + py) / 10) * 2550 / 600), 90])));
const corner = [256, 233, 640, 360];
const blank = { 'capture-studio': either(640, 360, {}, black) };

// --- scenarios ------------------------------------------------------------------------------------

const shot = (args = {}) => ['capture_screenshot', args];
const matrix = (args) => ['capture_device_matrix', args];
const phone = { deviceId: 'iphone_x', orientation: 'LandscapeRight', scalingMode: 'FitToWindow' };
const state = (more = {}) => ok({ isSimulating: false, activeDeviceId: 'default', devices: [{ DeviceId: 'ipad' }, { DeviceId: 'mine', IsCustom: true }], ...more });
const simulator = { 'execute-luau': (data) => ok({ returnValue: JSON.stringify({ applied: /stopSimulation/.test(data.code) ? 'stop' : 'settings' }) }), 'get-device-simulator-state': () => state() };

const video = (args = {}) => ['capture_video', args];
const pause = (ms) => () => new Promise((done) => setTimeout(done, ms));
/** A scenario with the stand-in FFmpeg. `mode` names what goes wrong. */
const film = (mode, calls, more = {}) => ({ window: '900x600', film: true, env: { FAKE_FFMPEG: mode, ...more.env }, rules: { 'capture-markers': (d, r, s) => markers(view, s.reply ?? more.markers)(d, r, s) }, calls, ...(more.playing ? { playing: true } : {}) });
const short = { duration_ms: 500 };

const profile = (args = {}) => ['capture_micro_profiler', args];
const analyze = (file, more = {}) => profile({ action: 'analyze', input_path: file.includes('/') ? file : `<captures>/${file}.gprx`, ...more });
const captures = path.join(import.meta.dirname, 'captures');
const sample = (name) => readFileSync(path.join(captures, `${name}.gprx`));
const put = (name, data) => (s) => writeFileSync(path.join(s.dir, name), data);
/** Every option that changes an analysis, one at a time. */
const VARIANTS = [{}, ...['script', 'physics', 'render', 'network', 'jobs', 'nope'].map((focus) => ({ focus })), { filter: 'e' }, { filter: 'zzz' }, { filter: 'RENDER', spike_frames: 2 }, { max_timers: 1, max_groups: 2 }, { max_timers: 1000, max_groups: 100, max_timers_per_group: 20, max_related_timers: 10 },
  { max_timers_per_group: 0, max_related_timers: 0 }, { min_total_us: 500 }, { include_idle: true }, { include_gpu: true }, { include_gpu: true, focus: 'render', include_idle: true }, { spike_frames: 10 }, { spike_frames: 0 }, { start_frame: 3 }, { end_frame: 4.7 }, { start_frame: 2, end_frame: 5 }, { start_frame: 14, end_frame: 40 }, { start_frame: 9000 }, { include_comparison_index: true, max_timers: 2 }];
/** Studio records `name` and serves it in parts. `more` replaces an answer. */
const recorder = (name, more = {}, recording = {}) => {
  const data = sample(name), transfer = { transfer_id: 't1', total_bytes: data.length, max_chunk_bytes: 300000 };
  const known = { method: 'stream', first_frame_wait_ms: 12, stream: { bytes: 5 }, stopped_by: 'duration', requested_duration_ms: 1000, capture_wall_ms: 1003.456, ...recording };
  const read = (d) => ({ transfer_id: d.transfer_id, offset: d.offset, data: data.subarray(d.offset, d.offset + d.length).toString('base64') });
  return { 'capture-micro-profiler': (d) => ({ ok: true, action: d.action, capture_state: 'idle', ...(d.action === 'start' ? { transfer: 'none' } : { recording: known, transfer }) }), 'micro-profiler-read': read, 'micro-profiler-release': ok(), ...more, read, transfer };
};
const live = (rules, calls, more = {}) => ({ files: true, playing: true, rules, calls, ...more });
const damaged = (data, seed) => { const out = Buffer.from(data); let n = seed; for (let i = 0; i < 40; i++) { n = (n * 48271) % 2147483647; out[n % out.length] ^= 1 << (n >> 8) % 8; } return out; };
/** The frames that a saved capture was made for, as the file next to it says. */
const framed = (name, fields) => [put(`${name}.gprx.window.json`, typeof fields === 'string' ? fields : JSON.stringify({ schema: 1, ...fields })), analyze(`<dir>/${name}.gprx`)];

const SCENARIOS = {
  ...Object.fromEntries(readdirSync(captures).filter((f) => f.endsWith('.gprx')).map((f) => f.slice(0, -5)).map((name) => [`profile ${name}`, { files: true, calls: VARIANTS.map((v) => analyze(name, v)) }])),
  'profile arguments': { files: true, calls: [profile({ action: 'analyze' }), profile({ action: 'analyze', input_path: '' }), profile({ action: 'jump' }), analyze('<dir>/none.gprx'), analyze('mixed', { start_frame: 5, end_frame: 4 }), analyze('mixed', { output_path: 5 }), analyze('mixed', { summary_output_path: 5 }), analyze('mixed', { focus: 5 }), analyze('mixed', { max_timers: 'x' }), profile({ input_path: 'x' }), profile(), profile({ instance_id: 'nope' }), analyze('mixed', { baseline: 5 }), analyze('mixed', { baseline: [] }), analyze('mixed', { baseline_path: '' }), analyze('mixed', { baseline_path: '<dir>/none.json' }), put('list.json', '[]'), analyze('mixed', { baseline_path: '<dir>/list.json' }), put('bad.json', '{'), analyze('mixed', { baseline_path: '<dir>/bad.json' })] },
  'profile damaged': { files: true, calls: [...[['empty', Buffer.alloc(0)], ['garbage', Buffer.from('not a capture at all, just some text')], ['zeros', Buffer.alloc(5000)], ['half', sample('recorded').subarray(0, 600000)], ['cut', sample('mixed').subarray(0, -9)], ['headless', sample('mixed').subarray(16)], ['longer', Buffer.concat([sample('mixed'), Buffer.alloc(99, 7)])], ...Array.from({ length: 23 }, (_, i) => [`flipped-${i}`, damaged(sample(['mixed', 'segments', 'unfocused'][i % 3]), 100 + i * 7)])].flatMap(([name, data]) => [put(`${name}.gprx`, data), analyze(`<dir>/${name}.gprx`)]) ] },
  // The original keeps one LibMP for all captures, so what a damaged file misses can come from the capture before. This one shows that when it is not alone.
  'profile alone': { files: true, calls: [put('a.gprx', damaged(sample('unfocused'), 261)), analyze('<dir>/a.gprx')] },
  'profile windows': { files: true, calls: [put('w.gprx', sample('mixed')), put('s.gprx', sample('segments')), analyze('<dir>/w.gprx'), ...[{}, { start_absolute_frame: 1 }, { stop_absolute_frame: 5 }, { start_absolute_frame: 3, stop_absolute_frame: 9, requested_duration_ms: 100, capture_wall_ms: 100.4567 }, { start_absolute_frame: 100000, capture_wall_ms: 5000 }, { start_absolute_frame: 0, start_frame_estimated: true, stop_absolute_frame: 1e6, capture_wall_ms: 9000 }, { stop_absolute_frame: 1e6 }, { capture_wall_ms: 60000 }, { schema: 2, stop_absolute_frame: 2 }, '{', '[]'].flatMap((f) => [...framed('w', f), ...framed('s', f)])] },
  'profile baselines': { files: true, calls: [analyze('mixed', { summary_output_path: '<dir>/my folder/one.json' }), analyze('segments', { summary_output_path: '<dir>/two.json', include_comparison_index: true }), analyze('mixed', { baseline_path: '<dir>/two.json' }), analyze('segments', { baseline_path: '<dir>/my folder/one.json', baseline_label: 'old', current_label: 'new', max_comparison_rows: 3 }), analyze('mixed', { baseline_path: '<dir>/my folder/one.json', summary_output_path: '<dir>/three.json' }), analyze('no-frames', { baseline_path: '<dir>/my folder/one.json', summary_output_path: '<dir>/four.json' }), analyze('mixed', { baseline_path: '<dir>/four.json', max_comparison_rows: 0 }), analyze('mixed', { baseline: {} }), analyze('mixed', { include_gpu: true, max_comparison_rows: 1000, baseline_path: '<dir>/two.json' }),
    analyze('mixed', { baseline: { schema_version: 1, duration_ms: 500, top_groups: [{ group: 'Render', total_us: 100, count: 5 }, { group: '' }, 5], top_timers: [{ name: 'Present', group: 'Render', timer_id: 7, inclusive_us: 9, exclusive_us: 3, count: 2 }, { timer_id: 'n', group: 'X::Y', inclusive_us: 1.005 }], top_threads: [{ thread_id: 9, inclusive_us: 4 }], top_call_edges: [{ inclusive_us: 8 }, { parent: 4, child: { group: 'a', name: 'b' }, inclusive_us: 8 }] }, max_comparison_rows: 100 }), analyze('no-frames', { baseline: { top_groups: [{ group: 'A' }] } })] },
  'profile live': live(recorder('recorded'), [profile(), profile({ duration_ms: 5 }), profile({ action: 'start' }), profile({ action: 'stop', output_path: '<dir>/my folder/x.gprx', summary_output_path: '<dir>/x.json' }), analyze('<dir>/my folder/x.gprx'), profile({ target: 'client-1', focus: 'jobs' }), profile({ target: 'client-4' }), profile({ target: 'all' }), profile({ target: 'edit' }), profile({ instance_id: 'instance:abc-client-1', duration_ms: 400.9 }), profile({ output_path: '<dir>' })]),
  'profile live windows': live(recorder('mixed', {}, { start_absolute_frame: 3, stop_absolute_frame: 1e6, stopped_by: 'max_duration', stream: { size_limit_reached: true }, notes: ['a note', 5] }), [profile(), profile({ target: 'client-1', filter: 'a' })]),
  'profile live client': live(recorder('mixed', {}, { start_absolute_frame: 2, start_frame_estimated: true }), [profile({ target: 'client-1' }), profile({ target: 'server' })], { apart: true }),
  'profile live without data': live(recorder('no-frames'), [profile({ summary_output_path: '<dir>/n.json' })]),
  'profile live keeps ten': { ...live(recorder('mixed'), [(s) => { const folder = path.join(s.dir, 'robloxstudio-mcp', 'micro-profiler'); mkdirSync(folder, { recursive: true }); for (let i = 10; i < 25; i++) for (const end of ['', '.window.json']) { const file = path.join(folder, `micro-profiler-2020-${i}.gprx${end}`); writeFileSync(file, ''); if (i !== 11) utimesSync(file, 1e9, 1e9); } writeFileSync(path.join(folder, 'mine.gprx'), ''); utimesSync(path.join(folder, 'mine.gprx'), 1e9, 1e9); }, profile()]) },
  // The original hides such a reply behind an error about its own output schema.
  'profile live answers text': { ...live({ 'capture-micro-profiler': { response: 'hello' } }, [profile()]), rustOnly: (reply) => reply.content[0].text === '"hello"' },
  ...Object.fromEntries(Object.entries({
    'refused': { 'capture-micro-profiler': { error: 'micro_profiler_busy', message: 'busy', transfer: { transfer_id: 'x' } } },
    'without a transfer': { 'capture-micro-profiler': { ok: true, recording: { method: 'x' } } },
    'with a bad transfer': { 'capture-micro-profiler': { ok: true, recording: 5, transfer: { transfer_id: 't9', total_bytes: 0, max_chunk_bytes: 5 } } },
    'too large': { 'capture-micro-profiler': { ok: true, transfer: { transfer_id: 't9', total_bytes: 2e8, max_chunk_bytes: 5 } } },
    'loses its data': { 'micro-profiler-read': (d) => d.offset ? { error: 'gone', message: 'expired', at: d.offset } : recorder('mixed').read(d) },
    'loses its data silently': { 'micro-profiler-read': { error: 'gone' } },
    'reads crash': { 'micro-profiler-read': () => ({ response: undefined, error: 'crashed', executionOutcome: 'error' }) },
    'mixes parts up': { 'micro-profiler-read': (d) => recorder('mixed').read({ ...d, offset: 1 }) },
    'reads too little': { 'micro-profiler-read': (d) => ({ ...recorder('mixed').read(d), data: 'AAAA' }) },
    'reads nothing': { 'micro-profiler-read': { response: 'none' } },
  }).map(([name, more]) => [`profile live ${name}`, live(recorder('mixed', more), [profile({ summary_output_path: '<dir>/f.json' }), profile({ target: 'client-1' }), profile({ action: 'start' })])])),
  'video': film('', [video({ duration_ms: 900 }), video({ action: 'record', duration_ms: 1, fps: 200.7, frames: 0, output_path: '<dir>/my folder/A.MP4' }), video({ ...short, frames: 1 }), video({ ...short, frames: 99 }), video({ ...short, output_path: 'a.avi' }), video({ ...short, input_path: 'x' }), video({ start_ms: 1 }), video({ action: 'nope' }),
    video({ ...short, instance_id: 'nope' }), video({ action: 'storyboard', input_path: '<dir>/my folder/A.MP4' }), video({ action: 'storyboard', input_path: '<dir>/my folder/A.MP4', start_ms: 1000, end_ms: 4000, frames: 5 }), video({ action: 'storyboard', input_path: '<dir>/my folder/A.MP4', start_ms: 9000 }),
    video({ action: 'storyboard', input_path: '<dir>/my folder/A.MP4', start_ms: 4000, end_ms: 4000 }), video({ action: 'storyboard', input_path: '<dir>/none.mp4' }), video({ action: 'storyboard' }), video({ action: 'storyboard', input_path: '' })]),
  'video start and stop': film('', [video({ action: 'stop' }), video({ action: 'stop', instance_id: 'x' }), video({ action: 'start', duration_ms: 900 }), video({ action: 'start', frames: 4, fps: 15 }), video({ action: 'start' }), video({ duration_ms: 500 }), video({ action: 'stop' }), video({ action: 'stop' }),
    video({ action: 'start', output_path: '<dir>/b.mp4' }), video({ action: 'stop', frames: 0, instance_id: 'instance:abc' })]),
  'video reaches its limit': film('limit', [video({ action: 'start' }), pause(1500), video({ action: 'stop' }), video({ action: 'start' }), pause(1500), video({ action: 'start', frames: 2 }), video({ action: 'stop' })]),
  'video keeps twenty': { ...film('', [(s) => { const videos = path.join(s.dir, 'robloxstudio-mcp', 'videos'); mkdirSync(videos, { recursive: true }); for (let i = 10; i < 35; i++) { const file = path.join(videos, `studio-video-2020-${i}.mp4`); writeFileSync(file, ''); if (i !== 11) utimesSync(file, 1e9, 1e9); } writeFileSync(path.join(videos, 'mine.mp4'), ''); }, video(short)]) },
  'video dies': film('dies', [video(short), video({ action: 'start' }), video({ action: 'stop' })]),
  'video ends at once': film('ends', [video(short)]),
  'video breaks': film('breaks', [video(short), video({ action: 'start' }), video({ action: 'stop' })]),
  'video hangs': film('hangs', [video(short)]),
  'video without a source': film('no-gfx no-gdi', [video(short)]),
  'video without an encoder': film('no-libx264 no-h264_mf no-mpeg4', [video(short)]),
  'video with gdigrab': film('no-gfx no-libx264', [video(short)]),
  'video with mpeg4': film('no-gdi no-libx264 no-h264_mf', [video(short)]),
  'video falls back': film('gfx-fails', [video(short)]),
  'video falls back from a blind source': film('gfx-blind', [video(short)]),
  'video sees no markers': film('no-markers', [video(short)]),
  'video sees no markers in one source': film('no-markers gfx-fails', [video(short)]),
  'video gets no frame': film('no-frame', [video(short)]),
  'video gets an empty frame': film('empty-frame', [video(short)]),
  'video gets half a frame': film('half-frame', [video(short)]),
  'video without a storyboard': film('no-sheet', [video(short)]),
  'video with a large storyboard': film('big-sheet', [video(short)]),
  'video of an odd viewport': film('', [video({ action: 'start' }), video({ action: 'stop' })], { env: { FAKE_VIEW: '11,7,641,361' }, markers: { size: [641, 361] } }),
  'video of a client': film('', [video(short), video({ ...short, instance_id: 'instance:abc-client-1' })], { playing: true }),
  'video refused by Studio': film('', ['prepare', 'show', 'hide', 'finish'].flatMap((action) => [(s) => { s.reply = { [action]: { response: { error: `${action} failed` } } }; }, video(short)])),
  'video of a changing viewport': film('', [video(short)], { markers: { prepare: ok({ captureId: 'c', viewportWidth: 640, viewportHeight: 360, viewportChanged: true }) } }),
  'video from an old plugin': film('', [video(short)], { markers: { prepare: ok({}) } }),
  'video expired': film('', [video(short)], { markers: { finish: ok({ stale: true }) } }),
  'video without ffmpeg': film('', [video(short), video({ action: 'storyboard', input_path: '<dir>/a.mp4' })], { env: { ROBLOX_STUDIO_FFMPEG: 'C:/no/ffmpeg.exe' } }),
  'video without a window': { ...film('', [video(short)]), window: undefined },
  'video with window capture off': film('', [video(short)], { env: { ROBLOX_STUDIO_HOST_CAPTURE: 'off' } }),
  ...(process.env.TEST_FFMPEG ? { 'real ffmpeg': { look: { FAKE_PLAIN: '1' }, ...film('', [video({ duration_ms: 2000 }), video({ action: 'start', frames: 4 }), pause(1000), video({ action: 'stop' })], { env: { ROBLOX_STUDIO_FFMPEG: process.env.TEST_FFMPEG } }) } } : {}),
  'edit window': { rules: { 'capture-studio': either(320, 200) }, calls: [shot(), shot({ quality: 50 }), shot({ quality: 900 }), shot({ quality: 0.5 }), shot({ format: 'png' }), shot({ frames: 3, interval_ms: 60 }), shot({ frames: 2, interval_ms: 60, format: 'png' }), shot({ frames: 1, grid: true }),
    shot({ frames: 3, interval_ms: 20, grid: true }), shot({ frames: 11, interval_ms: 1, grid: true, format: 'png' }), shot({ frames: 0 }), shot({ frames: 17 }), shot({ frames: 1.5 }), shot({ interval_ms: 5001 }), shot({ frames: 16, interval_ms: 5000 }), shot({ instance_id: 'nope' })] },
  'large sheet': { rules: { 'capture-studio': raw(1501, 803) }, calls: [shot({ frames: 5, interval_ms: 1, grid: true, format: 'png' }), shot({ frames: 2, interval_ms: 1, grid: true, format: 'png' })] },
  'sent smaller': { rules: { 'capture-studio': either(320, 200, { nativeWidth: 1000, nativeHeight: 625 }) }, calls: [shot(), shot({ format: 'png' })] },
  'device screen': { rules: { 'capture-studio': either(320, 200, { screenWidth: 500, screenHeight: 230 }) }, calls: [shot({ format: 'png' }), shot()] },
  'device screen sent smaller': { rules: { 'capture-studio': raw(320, 200, { nativeWidth: 640, nativeHeight: 400, screenWidth: 900, screenHeight: 414 }) }, calls: [shot({ format: 'png' })] },
  'too large for png': { rules: { 'capture-studio': raw(1600, 1100, {}, noise) }, calls: [shot({ format: 'png' })] },
  'old plugin': { rules: { 'capture-studio': { error: 'Unknown endpoint: /api/capture-studio' }, 'capture-screenshot': raw(200, 100, { source: undefined }) }, calls: [shot({ format: 'png' }), shot({ frames: 2, interval_ms: 1 })] },
  'feature off': { rules: { 'capture-studio': ok({ unavailable: 'the flag is off' }), 'capture-screenshot': { error: 'capture denied' }, 'capture-markers': { error: 'no viewport' } }, calls: [shot(), shot({ frames: 2, interval_ms: 1 })] },
  'client': { playing: true, rules: { 'capture-studio': raw(100, 50) }, calls: [shot({ format: 'png' }), shot({ instance_id: 'instance:abc-client-1', format: 'png' })] },
  'client with an old plugin': { playing: true, rules: { 'capture-studio': { error: 'Unsupported client broker endpoint: /api/capture-studio' }, 'capture-begin': ok({ contentId: 'rbxtemp://1', screenWidth: 150, screenHeight: 60 }), 'capture-read': raw(100, 50, { source: undefined }) }, calls: [shot({ format: 'png' })] },
  'client capture fails': { playing: true, rules: { 'capture-studio': ok({ unavailable: 'off' }), 'capture-begin': (d, r, s) => (s.begun = (s.begun ?? 0) + 1) > 1 ? { error: 'begin failed' } : ok(), 'capture-markers': { error: 'none' } }, calls: [shot(), shot()] },
  'window': { window: '900x600', rules: { ...blank, 'capture-markers': markers(view) }, calls: [shot({ format: 'png' }), shot({ format: 'png' }), shot({ frames: 2, interval_ms: 1, format: 'png' })] },
  'window with edge markers': { window: '900x600', rules: { 'capture-studio': { error: 'capture stuck' }, 'capture-markers': markers(view, { edges: true }) }, calls: [shot({ format: 'png' }), shot()] },
  'window at another scale': { window: '900x600', rules: { ...blank, 'capture-markers': markers(view, { size: [512, 288] }) }, calls: [shot({ format: 'png' })] },
  'window without room': { window: '900x600', rules: { ...blank, 'capture-markers': markers(view, { size: [500, 500] }) }, calls: [shot({ format: 'png' })] },
  'window without markers': { window: '900x600', rules: { ...blank, 'capture-markers': markers(view, { invisible: true }) }, calls: [shot({ format: 'png' })] },
  'window refuses': { window: '900x600', rules: { ...blank, 'capture-markers': (d, r, s) => markers(view, s.reply)(d, r, s) }, calls: ['prepare', 'query', 'show', 'hide', 'finish'].flatMap((action) => [(s) => { s.reply = { [action]: { response: { error: `${action} failed` } } }; }, shot({ format: 'png' })]) },
  'window expired': { window: '900x600', rules: { ...blank, 'capture-markers': markers(view, { finish: ok({ stale: true }) }) }, calls: [shot({ format: 'png' })] },
  'window moved viewport': { window: '900x600', rules: { ...blank, 'capture-markers': (d, r, s) => markers(s.view ?? view, { prepare: ok({ captureId: 'c', viewportWidth: 640, viewportHeight: 360, viewportChanged: s.view !== undefined }) })(d, r, s) }, calls: [shot({ format: 'png' }), (s) => { s.view = [60, 70, 640, 360]; }, shot({ format: 'png' })] },
  'window corner': { rustOnly: (reply) => isDeepStrictEqual(reply.content[1].data, truth(corner)), window: '900x600', rules: { ...blank, 'capture-markers': markers(corner) }, calls: [shot({ format: 'png' })] },
  'no window': { rules: { ...blank, 'capture-markers': markers(view) }, calls: [shot({ format: 'png' })] },
  'window capture off': { env: { ROBLOX_STUDIO_HOST_CAPTURE: 'off' }, window: '900x600', rules: { ...blank, 'capture-markers': markers(view) }, calls: [shot({ format: 'png' })] },
  'matrix': { rules: { ...simulator, 'capture-studio': either(320, 200) }, calls: [matrix({ entries: [phone, { label: 'small', resolution: { width: 300, height: 200 }, pixelDensity: 2 }], settleSeconds: 0, format: 'png' }), matrix({ entries: [phone], settleSeconds: 0.05, restoreAfter: false }), matrix({ entries: [] }), matrix({}), matrix({ entries: Array(7).fill(phone) }), matrix({ entries: [5] }), matrix({ entries: [{ label: 5 }] }),
    matrix({ entries: [{ deviceId: ' ' }] }), matrix({ entries: [{ resolution: { width: 1.5, height: 2 } }] }), matrix({ entries: [phone], target: 'server' }), matrix({ entries: [phone], target: 'client-1' })] },
  'matrix restores a device': { rules: { ...simulator, 'get-device-simulator-state': () => state({ isSimulating: true, activeDeviceId: 'ipad', orientation: 'Portrait', resolution: { width: 10, height: 20 }, pixelDensity: 2, scalingMode: 'FitToWindow' }), 'capture-studio': raw(320, 200) }, calls: [matrix({ entries: [phone], settleSeconds: 0 })] },
  'matrix cannot restore': { rules: { ...simulator, 'get-device-simulator-state': () => state({ isSimulating: true, activeDeviceId: 'mine' }), 'capture-studio': raw(320, 200) }, calls: [matrix({ entries: [phone], settleSeconds: 0 }), matrix({ entries: [phone], settleSeconds: 0, restoreAfter: false })] },
  'matrix fails': { rules: { ...simulator, 'execute-luau': (data) => /iphone/.test(data.code) ? ok({ returnValue: '{}' }) : { response: { success: false, error: 'no such device' } }, 'capture-studio': { error: 'stuck' }, 'capture-markers': { error: 'none' } }, calls: [matrix({ entries: [phone, { deviceId: 'x' }], settleSeconds: 0 })] },
};

/** What FFmpeg was asked, without the questions about its abilities, which may come in any order. */
const ran = (log) => readFileSync(log, 'utf8').split('\n').filter((line) => line && !/ -h | -encoders/.test(line)).map((line) => line.replace(/^\d+ /, ''));
const kept = (own) => { const videos = path.join(own, 'robloxstudio-mcp', 'videos'); return existsSync(videos) ? readdirSync(videos) : []; };

/** All files a scenario has left: the text of small ones, a fingerprint of the others. */
const written = (own) => Object.fromEntries(readdirSync(own, { recursive: true }).sort().filter((name) => !/__PSScriptPolicyTest/.test(name)).map((name) => path.join(own, name)).filter((file) => statSync(file).isFile()).map((file) => { const data = readFileSync(file); return [path.relative(own, file), /json$/.test(file) ? data.toString() : createHash('sha256').update(data).digest('hex').slice(0, 16)]; }).sort(([a], [b]) => (a.length - b.length) || 0));

async function play(label, port, cmd, args, scenario) {
  const own = mkdtempSync(path.join(dir, `${label}-`)), log = path.join(own, 'ffmpeg.log');
  const env = scenario.files ? { TEMP: own, TMP: own } : scenario.film ? { TEMP: own, TMP: own, ROBLOX_STUDIO_FFMPEG: fakeFfmpeg, FAKE_LOG: log, ...scenario.env } : scenario.env;
  const { child, rpc, close, stderr } = open(label, port, cmd, args, env);
  // Each server gets its own window, because a title that names two windows is refused.
  const place = `Capture test ${label} ${port}`;
  const window = scenario.window && spawn(fakeStudio, [], { env: { ...process.env, FAKE_TITLE: `${place} - Roblox Studio`, FAKE_SIZE: scenario.window, ...scenario.look }, stdio: ['pipe', 'pipe', 'inherit'] });
  const studio = { dir: own, actions: [], draw: (places) => new Promise((done) => { if (!window) return done(); window.stdout.once('data', done); window.stdin.write(`${places.map((p) => p.join(',')).join(' ')}\n`); }) };
  const seen = [], sockets = [], results = {};
  const answer = async (endpoint, data, role) => {
    const rule = scenario.rules?.[endpoint.replace('/api/', '')];
    const reply = typeof rule === 'function' ? await rule(data, role, studio) : rule;
    return reply === undefined ? { response: { success: false, error: `no rule for ${endpoint}` } } : reply.response ? reply : { response: reply };
  };
  try {
    await rpc('initialize', { protocolVersion: '2025-06-18', capabilities: {}, clientInfo: { name: 'capture', version: '1' } });
    child.stdin.write(`${JSON.stringify({ jsonrpc: '2.0', method: 'notifications/initialized' })}\n`);
    if (window) await studio.draw([]);
    const base = `http://127.0.0.1:${port}`, names = { placeName: place, dataModelName: place };
    sockets.push((await connectPeer(base, 'peer:edit', 'edit', seen, '3.7.0', names, answer)).ws);
    const group = scenario.apart ? { multiplayerGroupId: 'test-1' } : {};
    if (scenario.playing) for (const [id, role, more] of [['peer:server', 'server', scenario.apart ? { ...group, instanceId: 'instance:s' } : {}], ['peer:c1', 'client', { transportPeerId: 'peer:server', ...group, ...(scenario.apart ? { instanceId: 'instance:c' } : {}) }]]) sockets.push((await connectPeer(base, id, role, seen, '3.7.0', { ...names, ...more }, answer)).ws);
    for (const [index, step] of scenario.calls.entries()) {
      if (typeof step === 'function') { await step(studio); continue; }
      seen.length = studio.actions.length = 0;
      if (scenario.film) writeFileSync(log, '');
      const { result, error } = await rpc('tools/call', { name: step[0], arguments: JSON.parse(JSON.stringify(step[1]).replaceAll('<dir>', own.replaceAll('\\', '/')).replaceAll('<captures>', captures.replaceAll('\\', '/'))) });
      if (result) result.content = result.content.map((item) => item.type === 'image' ? read(item) : item);
      results[`${index} ${step[0]} ${JSON.stringify(step[1])}`] = { reply: result ?? { rpcError: error }, asked: seen.map(({ endpoint, target, data }) => ({ endpoint, target, data })), ...(scenario.film ? { ffmpeg: ran(log), videos: kept(own) } : {}), ...(scenario.files ? { files: written(own) } : {}) };
    }
    const text = JSON.stringify(normal(results)).replaceAll(place, '<place>').replace(/viewport-markers-[^ "\\]+png/g, '<frame>').replace(/("atMs":)\d+/g, '$10')
      // Known differences: the original sees less of a window on a scaled screen, and its PNG encoder packs slightly tighter.
      .replace(/\(\d+x\d+ frame;/g, '(<size> frame;').replace(/\d+\.\d ?MB/g, '<n> MB')
      .replace(process.env.TEST_FFMPEG ? /"(duration_ms|bytes)":\d+|"times_ms":\[[\d,]+\]/g : /$^/, '"$1":0')
      .replaceAll(JSON.stringify(own).slice(1, -1), '<dir>').replaceAll(JSON.stringify(JSON.stringify(own).slice(1, -1)).slice(1, -1), '<dir>').replace(/studio-video-2\d{3}-\d\d-\d\dT[-\dZ]+-[a-z\d]{4,6}\.mp4/g, '<new>.mp4').replace(/micro-profiler-2\d{3}-\d\d-\d\dT[-\dZ]+-([\w-]+?)-\d+-[a-f\d]{8}\.gprx/g, '<new $1>.gprx').replace(/(Expected property name|baseline_path is not a JSON file|memory access out of bounds|LibMP could not read the capture)[^"]*|(?<=Could not save the capture to <dir>: )[^"]*/g, '<reason>').replace(/hwnd=\d+/g, 'hwnd=<window>');
    return JSON.parse(text);
  } catch (error) {
    return { ...normal(results), failed: `${error.message}\n${stderr()}` };
  } finally { for (const s of sockets) s?.close(); close(); window?.kill(); }
}

const [nodeServer, rustExe, filter] = process.argv.slice(2);
const names = Object.keys(SCENARIOS).filter((n) => !filter || n.includes(filter));
const all = [{}, {}];
const fakeFfmpeg = path.resolve(path.dirname(rustExe), '..', 'release', 'examples', 'fake_ffmpeg.exe');
const fakeStudio = path.join(dir, 'RobloxStudioBeta.exe');
copyFileSync(path.join(path.dirname(rustExe), '..', 'release', 'examples', 'fake_studio.exe'), fakeStudio);
let next = 0;
await Promise.all(Array.from({ length: 4 }, async () => {
  while (next < names.length) {
    const index = next++, name = names[index], port = Number(process.env.PARITY_PORT ?? 60900) + index * 2;
    const { rustOnly } = SCENARIOS[name];
    const runs = await Promise.all([rustOnly ? {} : play('node', port, process.execPath, [nodeServer], SCENARIOS[name]), play('rust', port + 1, rustExe, [], SCENARIOS[name])]);
    if (rustOnly) for (const [key, { reply }] of Object.entries(runs[1])) { runs[0][key] = 'as expected'; if (reply && rustOnly(reply)) runs[1][key] = 'as expected'; }
    runs.forEach((run, i) => { for (const [key, value] of Object.entries(run)) all[i][`${name}: ${key}`] = value; });
  }
}));
if (process.env.PARITY_OUT) writeFileSync(process.env.PARITY_OUT, JSON.stringify(all, null, 1));
process.exitCode = compare(...all) ? 0 : 1;
