//! capture_video: FFmpeg records the Studio viewport from the window itself, because Studio gives plugins no video file.
//! gfxcapture (FFmpeg 8) reads the window also while others cover it; gdigrab is the fallback. The viewport is
//! found with the plugin's markers in a frame from the same source, so both use the same coordinates.

use crate::App;
use crate::assets::with_media;
use crate::bridge::{Obj, ToolError, obj, plain, random_hex};
use crate::capture::{MAX_IMAGE, Studio, error_of, size_of_viewport};
use crate::images::{Image, Rect};
use crate::processes;
use crate::tools::{Reply, done, resolve_path, text, truthy, viewport};
use crate::window::{self, Markers, file_stamp, find_viewport, save_marker_frame};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use regex_lite::Regex;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::{ChildStdin, Command};
use tokio::sync::{Notify, watch};

const MAX_START_MS: u64 = 300_000;
const MAX_FRAMES: u64 = 25;
const DEFAULT_FRAMES: u64 = 9;
const SHEET_WIDTH: u32 = 1536;
const PADDING: u32 = 4;
/// A refused window or encoder shows within this time.
const START_GRACE: Duration = Duration::from_millis(750);
const SHORT: Duration = Duration::from_secs(15);
const PREFIX: &str = "studio-video-";
const KEPT: usize = 20;
/// Another server may still be writing a file younger than this.
const PRUNE_AFTER: Duration = Duration::from_secs(600);
const INSTALL: &str = "Install FFmpeg 8.0 or newer (for example `winget install Gyan.FFmpeg`) and restart the MCP server, or point ROBLOX_STUDIO_FFMPEG at ffmpeg.exe.";

/// How a recording ended: true when it was stopped, false when it reached its limit.
type Exit = Result<bool, String>;

struct Recording {
    instance: String,
    role: String,
    path: PathBuf,
    ffmpeg: Ffmpeg,
    source: &'static str,
    fps: u64,
    max_ms: u64,
    frames: u64,
    started: Instant,
    stopped: AtomicBool,
    stdin: Mutex<Option<ChildStdin>>,
    kill: Notify,
    exit: watch::Receiver<Option<Exit>>,
}

#[derive(Clone)]
struct Ffmpeg {
    program: String,
    encoder: &'static str,
    sources: Vec<&'static str>,
}

#[derive(Default)]
pub struct Videos {
    running: Mutex<Vec<Arc<Recording>>>,
    starting: Mutex<HashSet<String>>,
    ffmpeg: Mutex<Option<Ffmpeg>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|p| p.into_inner())
}

// --- FFmpeg ---------------------------------------------------------------------------------------

pub fn program() -> String {
    crate::env("ROBLOX_STUDIO_FFMPEG").or_else(from_winget).unwrap_or_else(|| "ffmpeg".into())
}
/// The FFmpeg that install.ps1 gets from winget. It comes before the PATH, which can hold an older one and only changes for programs started later.
fn from_winget() -> Option<String> {
    let packages = std::path::Path::new(&crate::env("LOCALAPPDATA")?).join("Microsoft/WinGet/Packages");
    let inside = |dir: std::path::PathBuf| std::fs::read_dir(dir).into_iter().flatten().flatten().map(|entry| entry.path());
    let ours = |path: &std::path::PathBuf| path.file_name().is_some_and(|name| name.to_string_lossy().starts_with("Gyan.FFmpeg_"));
    inside(packages).filter(ours).flat_map(inside).map(|build| build.join("bin").join("ffmpeg.exe")).filter(|exe| exe.exists()).max().map(|exe| exe.to_string_lossy().into_owned())
}

pub fn command(program: &str, args: &[String]) -> Command {
    let mut command = Command::new(program);
    command.args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped()).kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
    command
}

fn cannot_start(program: &str, error: &std::io::Error) -> String {
    if error.kind() == std::io::ErrorKind::NotFound { format!("ffmpeg was not found ({program}). {INSTALL}") } else { format!("could not start ffmpeg ({program}): {error}") }
}

struct Output {
    code: Option<u32>,
    stdout: Vec<u8>,
    stderr: String,
}

async fn run(program: &str, args: &[String], limit: Duration) -> Result<Output, String> {
    let output = command(program, args).stdout(Stdio::piped()).output();
    match tokio::time::timeout(limit, output).await {
        Err(_) => Err(format!("ffmpeg timed out after {}ms", limit.as_millis())),
        Ok(Err(error)) => Err(cannot_start(program, &error)),
        Ok(Ok(out)) => Ok(Output { code: out.status.code().map(|c| c as u32), stdout: out.stdout, stderr: String::from_utf8_lossy(&out.stderr).into_owned() }),
    }
}
fn words(line: &str) -> Vec<String> {
    line.split(' ').map(str::to_string).collect()
}

/// The first few different messages: FFmpeg names the cause first, and then everything that failed because of it.
fn summary<'a>(lines: impl Iterator<Item = &'a str>) -> String {
    let component = Regex::new(r"^(?:\[[^\]]*@\s*[0-9a-fA-Fx]+\]\s*)+").unwrap();
    let mut found: Vec<String> = vec![];
    for line in lines {
        let line = component.replace(line, "").trim().to_string();
        if !line.is_empty() && !found.contains(&line) {
            found.push(line);
        }
        if found.len() == 3 {
            break;
        }
    }
    found.join(" | ").chars().take(600).collect()
}
fn or_code(messages: String, code: Option<u32>) -> String {
    if messages.is_empty() { format!("exit code {}", code.map_or("null".into(), |c| c.to_string())) } else { messages }
}

/// Finds out once what the installed FFmpeg can do.
async fn probe(videos: &Videos) -> Result<Ffmpeg, String> {
    if let Some(known) = lock(&videos.ffmpeg).clone() {
        return Ok(known);
    }
    let program = program();
    let shows = async |args: &str| run(&program, &words(args), SHORT).await.map(|out| String::from_utf8_lossy(&out.stdout).into_owned());
    let (filter, demuxer, encoders) = tokio::try_join!(shows("-hide_banner -h filter=gfxcapture"), shows("-hide_banner -h demuxer=gdigrab"), shows("-hide_banner -encoders"))?;
    let mut sources = vec![];
    sources.extend(filter.contains("Filter gfxcapture").then_some("gfxcapture"));
    sources.extend(demuxer.contains("Demuxer gdigrab").then_some("gdigrab"));
    if sources.is_empty() {
        return Err(format!("ffmpeg ({program}) can capture neither through gfxcapture (Windows Graphics Capture) nor gdigrab. {INSTALL}"));
    }
    let has = |name: &&str| Regex::new(&format!(r"(?m)^\s*V\S*\s+{name}\s")).unwrap().is_match(&encoders);
    let Some(encoder) = ["libx264", "h264_mf", "mpeg4"].into_iter().find(has) else {
        return Err(format!("ffmpeg ({program}) has none of the libx264, h264_mf, mpeg4 video encoders. {INSTALL}"));
    };
    let found = Ffmpeg { program, encoder, sources };
    *lock(&videos.ffmpeg) = Some(found.clone());
    Ok(found)
}

fn even(n: u32) -> u32 {
    (n - n % 2).max(2)
}

/// The arguments that read the window, or `part` of a window of `size`, as frames named [v].
fn reading(source: &str, window: i64, fps: u64, format: &str, part: Option<(Rect, (u32, u32))>) -> Vec<String> {
    let part = part.map(|(rect, (width, height))| {
        let (x, y) = (rect.x.min(width.saturating_sub(2)), rect.y.min(height.saturating_sub(2)));
        // The encoders need even sides.
        (Rect { x, y, width: even(rect.width.min(width - x)), height: even(rect.height.min(height - y)) }, (width, height))
    });
    if source == "gdigrab" {
        let crop = part.map_or_else(String::new, |(r, _)| format!("crop={}:{}:{}:{},", r.width, r.height, r.x, r.y));
        let mut args = words(&format!("-f gdigrab -framerate {fps} -draw_mouse 0 -i hwnd={window} -filter_complex"));
        args.push(format!("[0:v]{crop}format={format}[v]"));
        return args;
    }
    let crop = part.map_or_else(String::new, |(r, (width, height))| {
        format!(":crop_left={}:crop_top={}:crop_right={}:crop_bottom={}", r.x, r.y, width.saturating_sub(r.x + r.width), height.saturating_sub(r.y + r.height))
    });
    let convert = if format == "bgra" { String::new() } else { format!(",format={format}") };
    vec!["-filter_complex".into(), format!("gfxcapture=hwnd={window}:capture_cursor=0:max_framerate={fps}{crop},hwdownload,format=bgra{convert}[v]")]
}

/// One frame of the whole window, as this source sees it.
async fn frame(ffmpeg: &Ffmpeg, source: &str, window: i64) -> Result<Image, String> {
    let args = [words("-hide_banner -nostats -loglevel info"), reading(source, window, 30, "rgba", None), words("-map [v] -frames:v 1 -f rawvideo -")].concat();
    let out = run(&ffmpeg.program, &args, SHORT).await?;
    let problem = Regex::new("(?i)fail|error|invalid|cannot|unable").unwrap();
    let errors = summary(out.stderr.lines().filter(|line| problem.is_match(line)));
    let size = Regex::new(r"Output #0[\s\S]*?Video:\s*rawvideo[^\n]*?,\s*(\d+)x(\d+)").unwrap().captures(&out.stderr).and_then(|c| Some((c[1].parse().ok()?, c[2].parse().ok()?)));
    let (Some((width, height)), Some(0)) = (size, out.code) else {
        return Err(format!("could not capture the Studio window with ffmpeg {source}: {}", or_code(errors, out.code)));
    };
    if out.stdout.len() != width as usize * height as usize * 4 {
        let why = if out.stdout.is_empty() && !errors.is_empty() { format!(": {errors}") } else { String::new() };
        return Err(format!("ffmpeg returned {} bytes for a {width}x{height} frame{why}", out.stdout.len()));
    }
    Ok(Image { width, height, rgba: out.stdout })
}

struct Info {
    seconds: f64,
    width: u32,
    height: u32,
}

fn read_info(stderr: &str) -> Option<Info> {
    let time = Regex::new(r"Duration:\s*(\d+):(\d+):(\d+(?:\.\d+)?)").unwrap().captures(stderr)?;
    let size = Regex::new(r"Stream #\d+:\d+[^\n]*Video:[^\n]*?,\s*(\d{2,5})x(\d{2,5})").unwrap().captures(stderr)?;
    let number = |text: &str| text.parse::<f64>().ok();
    Some(Info { seconds: number(&time[1])? * 3600.0 + number(&time[2])? * 60.0 + number(&time[3])?, width: size[1].parse().ok()?, height: size[2].parse().ok()? })
}

async fn info(program: &str, path: &Path) -> Result<Info, String> {
    let shown = path.display().to_string();
    // Without an output file FFmpeg reports a failure, but it prints what it read first.
    let out = run(program, &["-hide_banner".into(), "-i".into(), shown.clone()], SHORT).await?;
    read_info(&out.stderr).ok_or_else(|| {
        let why = summary(out.stderr.lines());
        format!("could not read video {shown}: {}", if why.is_empty() { "no video stream" } else { &why })
    })
}

// --- storyboards ----------------------------------------------------------------------------------

/// The middle of each of `frames` equal parts, which avoids the very first and last frame.
fn moments(start: f64, end: f64, frames: u64, seconds: f64) -> Vec<f64> {
    let (span, latest) = ((end - start).max(0.0), (seconds - 0.05).max(0.0));
    (0..frames).map(|i| start + (i as f64 + 0.5) * span / frames as f64).map(|t| (t.max(0.0).min(latest) * 1000.0).round() / 1000.0).collect()
}

/// Adds one JPEG with `frames` moments of the video to the reply. Without it the video itself is still useful.
async fn with_sheet(mut body: Obj, program: &str, path: &Path, info: &Info, (start, end): (f64, f64), frames: u64) -> Reply {
    if frames == 0 {
        return done(body);
    }
    let columns = (1..=frames).find(|c| c * c >= frames).unwrap_or(1) as u32;
    let rows = (frames as u32).div_ceil(columns);
    let width = even(info.width.min((SHEET_WIDTH - PADDING * (columns - 1)) / columns));
    let height = even((f64::from(info.height) * f64::from(width) / f64::from(info.width)).round() as u32);
    let times = moments(start, end, frames, info.seconds);
    let (mut args, mut graph, mut names) = (words("-hide_banner -nostats -loglevel error"), String::new(), String::new());
    for (i, time) in times.iter().enumerate() {
        args.extend(["-ss".into(), format!("{time:.3}"), "-i".into(), path.display().to_string()]);
        graph += &format!("[{i}:v]trim=end_frame=1,setpts=PTS-STARTPTS,scale={width}:{height},setsar=1[f{i}];");
        names += &format!("[f{i}]");
    }
    args.extend(["-filter_complex".into(), format!("{graph}{names}concat=n={frames}:v=1:a=0,tile={columns}x{rows}:padding={PADDING}:color=black")]);
    args.extend(words("-frames:v 1 -q:v 4 -f image2pipe -c:v mjpeg -"));
    let sheet = match run(program, &args, Duration::from_secs(60)).await {
        Ok(out) if out.code != Some(0) || out.stdout.is_empty() => Err(format!("could not build the storyboard: {}", or_code(summary(out.stderr.lines()), out.code))),
        Ok(out) if out.stdout.len() > MAX_IMAGE => Err(format!("the storyboard is {} bytes, over the inline image limit", out.stdout.len())),
        other => other.map(|out| out.stdout),
    };
    let jpeg = match sheet {
        Ok(jpeg) => jpeg,
        Err(error) => {
            body.insert("storyboard_error".into(), json!(error));
            return done(body);
        }
    };
    let across = |count: u32, side: u32| count * side + (count - 1) * PADDING;
    body.insert("storyboard".into(), json!({
        "frames": frames, "columns": columns, "rows": rows, "width": across(columns, width), "height": across(rows, height),
        "times_ms": times.iter().map(|t| (t * 1000.0).round() as u64).collect::<Vec<_>>(),
    }));
    let guide = format!("The image is a {columns}x{rows} storyboard read left to right, top to bottom; storyboard.times_ms gives each frame's time in the video. To inspect a span closely, call capture_video action=\"storyboard\" with input_path, start_ms, and end_ms instead of recording again.");
    let message = text(&body, "message").map_or(guide.clone(), |message| format!("{message} {guide}"));
    body.insert("message".into(), json!(message));
    with_media(body.into(), vec![json!({ "type": "image", "data": STANDARD.encode(jpeg), "mimeType": "image/jpeg" })])
}

// --- recording ------------------------------------------------------------------------------------

struct Location {
    source: &'static str,
    window: i64,
    rect: Rect,
    size: (u32, u32),
}

/// Finds the Studio window, and the viewport in frames as the recorder will see them.
async fn find(studio: Studio<'_>, ffmpeg: &Ffmpeg) -> Result<Location, String> {
    let window = window::grab(studio.place_name(), None).await?.identity.window;
    let prepared = studio.markers("prepare", None).await.map_err(|e| e.message())?;
    let Some(id) = text(&prepared, "captureId").filter(|id| !id.is_empty()) else {
        return Err(error_of(&prepared).unwrap_or_else(|| "the Studio plugin could not prepare viewport markers (update the plugin)".into()));
    };
    let result = match error_of(&prepared) {
        Some(error) => Err(error),
        // "finish" gives the simulated device its old scaling back, which would move the viewport during the recording.
        None if truthy(prepared.get("viewportChanged")) => Err("device emulation is not using Fit to Window scaling, so the viewport would move once markers are removed. Call set_device_simulator with scalingMode=\"FitToWindow\" (or stopSimulation=true), then record again.".into()),
        None => find_with_markers(studio, id, ffmpeg, window).await,
    };
    studio.finish_markers(id, "the viewport marker transaction expired; retry").await.and(result)
}

async fn find_with_markers(studio: Studio<'_>, id: &str, ffmpeg: &Ffmpeg, window: i64) -> Result<Location, String> {
    let shown = studio.markers("show", Some(id)).await.map_err(|e| e.message())?;
    let (None, Some(viewport)) = (error_of(&shown), size_of_viewport(&shown)) else {
        return Err(format!("could not draw viewport markers: {}", error_of(&shown).unwrap_or_else(|| "no viewport size reported".into())));
    };
    let markers = Markers::shown(&Value::Object(shown), viewport);
    let (mut found, mut unread, mut problems) = (None, false, vec![]);
    for source in &ffmpeg.sources {
        // Problems with a frame are written up after the markers are gone again.
        match frame(ffmpeg, source, window).await {
            Err(error) => problems.push((error, None)),
            Ok(image) => match tokio::task::block_in_place(|| find_viewport(&image, &markers)) {
                Ok(rect) => {
                    found = Some(Location { source, window, rect, size: (image.width, image.height) });
                    break;
                }
                Err(error) => {
                    unread = true;
                    problems.push((error, Some((*source, image))));
                }
            },
        }
    }
    let hidden = studio.markers("hide", Some(id)).await.map_err(|e| e.message())?;
    if let Some(error) = error_of(&hidden) {
        return Err(format!("could not hide viewport markers: {error}"));
    }
    found.ok_or_else(|| {
        let shown = problems.into_iter().map(|(error, frame)| match frame {
            None => error,
            Some((source, image)) => {
                let saved = save_marker_frame(&image, source).map_or_else(String::new, |file| format!("; marker frame saved to {}", file.display()));
                format!("{source} frame: {error}{saved}")
            }
        });
        let reasons = shown.collect::<Vec<_>>().join("; ");
        if !unread {
            return reasons;
        }
        format!("{reasons}. capture_screenshot reads the window another way and may still work. Keep the Studio viewport visible and uncovered; with a simulated device, try a larger Studio window, another device, or set_device_simulator stopSimulation=true, then record again.")
    })
}

struct Plan {
    fps: u64,
    max_ms: u64,
    frames: u64,
    path: Option<String>,
}

/// Keeps the newest recordings that nobody named.
fn prune(folder: &Path) {
    let mut names: Vec<PathBuf> = std::fs::read_dir(folder).into_iter().flatten().flatten().map(|f| f.path()).filter(|p| {
        p.extension().is_some_and(|e| e == "mp4") && p.file_name().is_some_and(|n| n.to_string_lossy().starts_with(PREFIX))
    }).collect();
    names.sort(); // they start with the time
    let settled = |path: &PathBuf| path.metadata().and_then(|m| m.modified()).ok().and_then(|at| at.elapsed().ok()).is_some_and(|age| age >= PRUNE_AFTER);
    let excess = names.len().saturating_sub(KEPT);
    for path in names.into_iter().filter(settled).take(excess) {
        let _ = std::fs::remove_file(path);
    }
}

fn record(ffmpeg: &Ffmpeg, studio: Studio<'_>, plan: &Plan, at: &Location, path: PathBuf) -> Result<Arc<Recording>, String> {
    let encoding = match ffmpeg.encoder {
        "libx264" => "-c:v libx264 -preset veryfast -crf 20 -pix_fmt yuv420p",
        "h264_mf" => "-c:v h264_mf -b:v 12M -pix_fmt nv12",
        _ => "-c:v mpeg4 -q:v 3 -pix_fmt yuv420p",
    };
    let mut args = [
        words("-hide_banner -nostats -loglevel error -y"),
        reading(at.source, at.window, plan.fps, "bgra", Some((at.rect, at.size))),
        // Windows delivers a frame only when something changed. A constant rate repeats the last one.
        words(&format!("-map [v] -t {:.3} -fps_mode cfr -r {} {encoding} -movflags +faststart", plan.max_ms as f64 / 1000.0, plan.fps)),
    ].concat();
    args.push(path.display().to_string());
    let mut child = command(&ffmpeg.program, &args).stdin(Stdio::piped()).spawn().map_err(|e| cannot_start(&ffmpeg.program, &e))?;
    // FFmpeg must not go on recording after this server ends.
    let leash = child.id().and_then(|id| processes::leash(id).ok());
    let (stdin, stderr) = (child.stdin.take(), child.stderr.take());
    let (ended, exit) = watch::channel(None);
    let recording = Arc::new(Recording {
        instance: studio.instance.into(), role: studio.role.into(), path, ffmpeg: ffmpeg.clone(), source: at.source, fps: plan.fps, max_ms: plan.max_ms, frames: plan.frames,
        started: Instant::now(), stopped: AtomicBool::new(false), stdin: Mutex::new(stdin), kill: Notify::new(), exit,
    });
    let own = recording.clone();
    tokio::spawn(async move {
        let _leash = leash;
        let mut messages = vec![];
        let read = async {
            if let Some(mut stderr) = stderr {
                let _ = (&mut stderr).take(64 * 1024).read_to_end(&mut messages).await;
                let _ = tokio::io::copy(&mut stderr, &mut tokio::io::sink()).await;
            }
        };
        let end = async {
            tokio::select! {
                status = child.wait() => return status.ok().and_then(|status| status.code()).map(|c| c as u32),
                () = own.kill.notified() => {}
            }
            let _ = child.kill().await;
            None
        };
        let ((), code) = tokio::join!(read, end);
        let exit = if code == Some(0) {
            Ok(own.stopped.load(Ordering::Acquire))
        } else {
            let why = summary(String::from_utf8_lossy(&messages).lines());
            Err(format!("ffmpeg exited with code {}{}{why}", code.map_or("null".into(), |c| c.to_string()), if why.is_empty() { "" } else { ": " }))
        };
        ended.send_replace(Some(exit));
    });
    Ok(recording)
}

impl Recording {
    /// Waits until FFmpeg has ended, but not longer than `limit`.
    async fn ended(&self, limit: Duration) -> Option<Exit> {
        let mut exit = self.exit.clone();
        tokio::time::timeout(limit, exit.wait_for(Option::is_some)).await.ok()?.ok().and_then(|exit| exit.clone())
    }

    async fn stop(&self) -> Exit {
        if let Some(exit) = self.exit.borrow().clone() {
            return exit;
        }
        self.stopped.store(true, Ordering::Release);
        // "q" lets FFmpeg finish the file.
        let stdin = lock(&self.stdin).take();
        if let Some(mut stdin) = stdin {
            let _ = stdin.write_all(b"q").await;
        }
        if let Some(exit) = self.ended(SHORT).await {
            return exit;
        }
        self.kill.notify_one();
        self.ended(SHORT).await.unwrap_or_else(|| Err("ffmpeg does not end".into()))
    }

    async fn finish(&self, action: &str, exit: Exit, frames: u64) -> Reply {
        let mut video = json!({ "path": self.path.display().to_string(), "fps": self.fps, "encoder": self.ffmpeg.encoder, "source": self.source });
        let mut body = obj(json!({ "action": action, "target": self.role, "video": video }));
        let read = match &exit {
            Err(error) => Err(format!("The recording failed: {error}")),
            Ok(_) => info(&self.ffmpeg.program, &self.path).await,
        };
        let info = match read {
            Ok(info) => info,
            Err(error) => {
                body.insert("error".into(), json!(error));
                return done(body);
            }
        };
        video["duration_ms"] = json!((info.seconds * 1000.0).round() as u64);
        video["width"] = json!(info.width);
        video["height"] = json!(info.height);
        if let Ok(file) = self.path.metadata() {
            video["bytes"] = json!(file.len());
        }
        body.insert("video".into(), video);
        if action == "stop" && exit == Ok(false) {
            body.insert("stopped_by".into(), json!("max_duration"));
            body.insert("message".into(), json!(format!("The recording reached its {} ms limit and stopped itself before action=\"stop\".", self.max_ms)));
        }
        with_sheet(body, &self.ffmpeg.program, &self.path, &info, (0.0, info.seconds), frames).await
    }
}

async fn start(app: &Arc<App>, instance_id: Option<&str>, plan: Plan) -> Result<Result<(Arc<Recording>, Rect), String>, ToolError> {
    if !cfg!(windows) {
        return Ok(Err("video recording is only implemented on Windows; use capture_screenshot instead".into()));
    }
    if window::disabled() {
        return Ok(Err("video recording reads the Studio window, and host window capture is disabled by ROBLOX_STUDIO_HOST_CAPTURE".into()));
    }
    let (instance, client) = viewport(&app.bridge, instance_id)?;
    let videos = &app.videos;
    let existing = lock(&videos.running).iter().find(|r| r.instance == instance).filter(|r| r.exit.borrow().is_none()).map(|r| format!(" ({})", r.path.display()));
    if existing.is_some() || !lock(&videos.starting).insert(instance.clone()) {
        return Ok(Err(format!("A capture_video recording is already running for this Studio{}. Call action=\"stop\" first.", existing.unwrap_or_default())));
    }
    let studio = Studio { app, instance: &instance, role: client.as_deref().unwrap_or("edit") };
    let started = begin(studio, plan).await;
    lock(&videos.starting).remove(&instance);
    Ok(started)
}

async fn begin(studio: Studio<'_>, plan: Plan) -> Result<(Arc<Recording>, Rect), String> {
    let videos = &studio.app.videos;
    let ffmpeg = probe(videos).await?;
    let path = plan.path.as_deref().map_or_else(|| std::env::temp_dir().join("robloxstudio-mcp").join("videos").join(format!("{PREFIX}{}-{}.mp4", file_stamp(), random_hex(3))), resolve_path);
    let folder = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(folder).map_err(|e| format!("Cannot create {}: {e}", folder.display()))?;
    if plan.path.is_none() {
        prune(folder);
    }
    let at = {
        let _turn = studio.app.captures.turn(studio.instance).await;
        find(studio, &ffmpeg).await.map_err(|e| format!("Could not locate the Studio viewport: {e}"))?
    };
    let recording = record(&ffmpeg, studio, &plan, &at, path)?;
    // An earlier recording that ended by itself makes room for this one.
    {
        let mut running = lock(&videos.running);
        running.retain(|r| r.instance != studio.instance);
        running.push(recording.clone());
    }
    match recording.ended(START_GRACE).await {
        None => Ok((recording, at.rect)),
        Some(exit) => {
            forget(videos, &recording);
            Err(exit.map_or_else(|error| format!("Could not record the Studio window: {error}"), |_| "ffmpeg stopped right after starting; nothing was recorded".into()))
        }
    }
}

fn forget(videos: &Videos, recording: &Arc<Recording>) {
    lock(&videos.running).retain(|r| !Arc::ptr_eq(r, recording));
}

/// The recording that `instance_id` names, or the only one.
fn active(app: &App, instance_id: Option<&str>) -> Result<Arc<Recording>, ToolError> {
    let running = lock(&app.videos.running);
    if let Some(id) = instance_id {
        let instance = app.bridge.resolve_instance(id).unwrap_or_else(|| id.into());
        let found = running.iter().find(|r| r.instance == instance).or_else(|| running.iter().find(|r| r.instance == id));
        return found.cloned().ok_or_else(|| ToolError::Plain(format!("No capture_video recording is active for instance_id \"{id}\". Start one with action=\"start\".")));
    }
    match running.as_slice() {
        [] => plain("No capture_video recording is active. Start one with action=\"start\"."),
        [only] => Ok(only.clone()),
        many => plain(format!("Several capture_video recordings are active ({}); pass instance_id.", many.iter().map(|r| r.instance.as_str()).collect::<Vec<_>>().join(", "))),
    }
}

// --- the tool -------------------------------------------------------------------------------------

/// A number of the caller, rounded down and moved into the limits.
fn limited(args: &Obj, key: &str, min: u64, max: u64, fallback: u64) -> Result<u64, ToolError> {
    match args.get(key) {
        None => Ok(fallback),
        Some(value) => value.as_f64().map(|n| n.floor().max(min as f64).min(max as f64) as u64).ok_or_else(|| ToolError::Plain(format!("{key} must be a number"))),
    }
}

async fn storyboard(args: &Obj) -> Reply {
    let Some(input) = text(args, "input_path").filter(|p| !p.is_empty()) else {
        return plain("input_path is required for action=\"storyboard\": a video.path from an earlier capture_video result");
    };
    let frames = limited(args, "frames", 1, MAX_FRAMES, DEFAULT_FRAMES)?;
    let (path, program) = (resolve_path(input), program());
    let info = info(&program, &path).await.map_err(ToolError::Plain)?;
    let length = (info.seconds * 1000.0).round() as u64;
    let (from, to) = (limited(args, "start_ms", 0, length, 0)?, limited(args, "end_ms", 0, length, length)?);
    if to <= from {
        return plain(format!("end_ms must be after start_ms within the {length} ms video"));
    }
    let body = obj(json!({
        "action": "storyboard", "video": { "path": path.display().to_string(), "duration_ms": length, "width": info.width, "height": info.height },
        "window_ms": { "start": from, "end": to },
    }));
    with_sheet(body, &program, &path, &info, (from as f64 / 1000.0, to as f64 / 1000.0), frames).await
}

pub async fn capture_video(app: &Arc<App>, args: &Obj) -> Reply {
    let action = match args.get("action") {
        None | Some(Value::Null) => "record",
        Some(action) => action.as_str().unwrap_or(""),
    };
    if !["record", "start", "stop", "storyboard"].contains(&action) {
        return plain("action must be one of record, start, stop, storyboard");
    }
    if action == "storyboard" {
        return storyboard(args).await;
    }
    if let Some(key) = ["input_path", "start_ms", "end_ms"].iter().find(|key| args.contains_key(**key)) {
        return plain(format!("{key} is only used with action=\"storyboard\""));
    }
    let instance_id = text(args, "instance_id");
    if action == "stop" {
        let recording = active(app, instance_id)?;
        let frames = limited(args, "frames", 0, MAX_FRAMES, recording.frames)?;
        forget(&app.videos, &recording);
        let exit = recording.stop().await;
        return recording.finish(action, exit, frames).await;
    }
    if action == "start" && args.contains_key("duration_ms") {
        return plain(format!("duration_ms is only used with action=\"record\"; action=\"start\" records until action=\"stop\" (at most {MAX_START_MS} ms)"));
    }
    let frames = limited(args, "frames", 0, MAX_FRAMES, DEFAULT_FRAMES)?;
    let fps = limited(args, "fps", 1, 60, 30)?;
    let duration = limited(args, "duration_ms", 500, 30_000, 5_000)?;
    // "record" stops on time by itself; FFmpeg's own limit is only there in case that fails.
    let max_ms = if action == "record" { duration + 10_000 } else { MAX_START_MS };
    let path = match args.get("output_path") {
        None => None,
        Some(Value::String(path)) if path.to_lowercase().ends_with(".mp4") => Some(path.clone()),
        Some(_) => return plain("output_path must be a path ending in .mp4"),
    };
    let (recording, rect) = match start(app, instance_id, Plan { fps, max_ms, frames, path }).await? {
        Ok(started) => started,
        Err(error) => return done(json!({ "action": action, "error": error })),
    };
    if action == "start" {
        return done(json!({
            "action": action, "recording": true, "target": recording.role,
            "video": { "path": recording.path.display().to_string(), "fps": fps, "width": rect.width - rect.width % 2, "height": rect.height - rect.height % 2, "encoder": recording.ffmpeg.encoder, "source": recording.source },
            "max_duration_ms": max_ms,
            "message": format!("Recording the Studio viewport. Trigger the scene now (for example with execute_luau, eval_client_runtime, or simulated input), then call capture_video action=\"stop\". It stops itself after {max_ms} ms."),
        }));
    }
    recording.ended(Duration::from_millis(duration).saturating_sub(recording.started.elapsed())).await;
    forget(&app.videos, &recording);
    let exit = recording.stop().await;
    recording.finish(action, exit, frames).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_what_ffmpeg_prints() {
        let shown = "  Duration: 00:01:05.04, start: 0.0\n  Stream #0:0[0x1](und): Video: h264 (High) (avc1 / 0x31637661), yuv420p(progressive), 640x360, 30 fps\n";
        assert!(read_info(shown).is_some_and(|i| (i.seconds - 65.04).abs() < 1e-9 && (i.width, i.height) == (640, 360)));
        assert!(read_info("a.mp4: No such file or directory").is_none());
        assert_eq!(summary("[in#0 @ 0x1f] [x @ 00ab] No window\n\nNo window\nError opening".lines()), "No window | Error opening");
        assert_eq!(moments(0.0, 9.0, 3, 9.0), [1.5, 4.5, 7.5]);
        assert_eq!(moments(8.0, 9.0, 1, 8.2), [8.15]);
    }

    #[test]
    fn crops_to_even_sides() {
        let part = Some((Rect { x: 11, y: 5, width: 641, height: 361 }, (700, 366)));
        assert!(reading("gfxcapture", 7, 30, "bgra", part)[1].contains("crop_left=11:crop_top=5:crop_right=49:crop_bottom=1,hwdownload,format=bgra[v]"));
        assert_eq!(reading("gdigrab", 7, 30, "rgba", part).last().unwrap(), "[0:v]crop=640:360:11:5,format=rgba[v]");
    }
}
