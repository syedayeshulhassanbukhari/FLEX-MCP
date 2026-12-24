//! capture_micro_profiler: Studio records, this server copies the capture out of Studio, keeps it and analyzes it.

use crate::App;
use crate::analysis::{FOCUS, Options, Window, analyze, compare};
use crate::bridge::{Bridge, Obj, Peer, ToolError, is_client, is_runtime, obj, plain, random_hex, role_order};
use crate::tools::{Reply, choice, done, one_peer, resolve_path, text};
use crate::window::file_stamp;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Time for each request beyond the recording itself.
const MARGIN_MS: u64 = 45_000;
const SERVER_CHUNK: u64 = 8 * 1024 * 1024;
/// Clients send their data through the server.
const CLIENT_CHUNK: u64 = 768 * 1024;
const MAX_CAPTURE: u64 = 160 * 1024 * 1024;
/// Captures without an output_path that stay when a new one comes.
const KEPT: usize = 9;
/// Another server may still use a younger one.
const PRUNE_AFTER: Duration = Duration::from_secs(600);
/// A file next to each saved capture names the frames it was made for.
const SIDECAR: &str = ".window.json";

fn number(args: &Obj, key: &str) -> Result<Option<f64>, ToolError> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value.as_f64().map(Some).ok_or_else(|| ToolError::Plain(format!("{key} must be a number when provided"))),
    }
}
fn optional_text<'a>(args: &'a Obj, key: &str) -> Result<Option<&'a str>, ToolError> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value.as_str().map(Some).ok_or_else(|| ToolError::Plain(format!("{key} must be a string when provided"))),
    }
}

fn options(args: &Obj) -> Result<Options, ToolError> {
    let (start, end) = (number(args, "start_frame")?, number(args, "end_frame")?);
    if matches!((start, end), (Some(start), Some(end)) if end < start) {
        return plain("end_frame must not be less than start_frame");
    }
    let limit = |key: &str, fallback: usize, min: usize, max: usize| number(args, key).map(|n| n.map_or(fallback, |n| (n.floor() as usize).clamp(min, max)));
    let filter = optional_text(args, "filter")?.filter(|f| !f.is_empty()).map(str::to_string);
    let is_on = |key: &str| args.get(key) == Some(&Value::Bool(true));
    let compares = ["summary_output_path", "baseline_path"].iter().any(|key| text(args, key).is_some_and(|p| !p.is_empty())) || args.contains_key("baseline");
    Ok(Options {
        focus: optional_text(args, "focus")?.filter(|focus| FOCUS.iter().any(|(name, _)| name == focus)).unwrap_or("all").into(),
        max_timers: limit("max_timers", 20, 1, 100)?,
        max_groups: limit("max_groups", 20, 1, 100)?,
        max_timers_per_group: limit("max_timers_per_group", 5, 0, 20)?,
        max_related: limit("max_related_timers", 3, 0, 10)?,
        min_total_us: number(args, "min_total_us")?.unwrap_or(0.0).max(0.0),
        include_idle: is_on("include_idle"),
        include_gpu: is_on("include_gpu"),
        // With a filter the question is about a few timers, not about whole frames.
        spike_frames: limit("spike_frames", if filter.is_some() { 0 } else { 3 }, 0, 10)?,
        start_frame: start.map(f64::floor),
        end_frame: end.map(f64::floor),
        filter,
        window: Window::default(),
        role: None,
        index: compares || is_on("include_comparison_index"),
    })
}

/// The analysis takes a moment, so it runs beside the other work of the server.
async fn analyzed(capture: Vec<u8>, options: Options) -> Result<Obj, ToolError> {
    let result = tokio::task::spawn_blocking(move || analyze(capture, &options)).await;
    result.map_err(|e| e.to_string()).and_then(|r| r).map_err(ToolError::Plain)
}

fn window_of(recording: &Obj) -> Window {
    let number = |key: &str| recording.get(key).and_then(Value::as_f64);
    Window {
        start: number("start_absolute_frame"), start_estimated: recording.get("start_frame_estimated") == Some(&Value::Bool(true)),
        end: number("stop_absolute_frame"), requested_ms: number("requested_duration_ms"), wall_ms: number("capture_wall_ms"),
    }
}

// --- files ----------------------------------------------------------------------------------------

fn read(path: &Path) -> Result<Vec<u8>, ToolError> {
    std::fs::read(path).map_err(|e| ToolError::Plain(match e.kind() {
        ErrorKind::NotFound => format!("ENOENT: no such file or directory, open '{}'", path.display()),
        _ => format!("Cannot read {}: {e}", path.display()),
    }))
}
fn sidecar(capture: &Path) -> PathBuf {
    let mut name = capture.as_os_str().to_os_string();
    name.push(SIDECAR);
    name.into()
}
fn recorded_window(capture: &Path) -> Option<Window> {
    let fields: Obj = serde_json::from_slice(&std::fs::read(sidecar(capture)).ok()?).ok()?;
    (fields.get("schema").and_then(Value::as_f64) == Some(1.0)).then(|| window_of(&fields))
}

fn prune(folder: &Path) {
    let is_settled = |path: &PathBuf| path.metadata().and_then(|m| m.modified()).ok().and_then(|at| at.elapsed().ok()).is_some_and(|age| age >= PRUNE_AFTER);
    let is_ours = |path: &PathBuf| path.file_name().is_some_and(|n| n.to_string_lossy().starts_with("micro-profiler-") && n.to_string_lossy().ends_with(".gprx"));
    let mut settled: Vec<PathBuf> = std::fs::read_dir(folder).into_iter().flatten().flatten().map(|f| f.path()).filter(|p| is_ours(p) && is_settled(p)).collect();
    settled.sort(); // they start with the time
    settled.truncate(settled.len().saturating_sub(KEPT));
    for path in settled {
        let _ = std::fs::remove_file(sidecar(&path));
        let _ = std::fs::remove_file(path);
    }
}

fn save(capture: &[u8], wanted: Option<&str>, role: &str, recording: &Obj) -> Result<PathBuf, String> {
    let named = wanted.filter(|p| !p.is_empty()).map(resolve_path);
    let path = named.clone().unwrap_or_else(|| {
        let role: String = role.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' }).collect();
        std::env::temp_dir().join("robloxstudio-mcp").join("micro-profiler").join(format!("micro-profiler-{}-{role}-{}-{}.gprx", file_stamp(), std::process::id(), random_hex(4)))
    });
    let written = (|| {
        let folder = path.parent().unwrap_or(Path::new("."));
        std::fs::create_dir_all(folder)?;
        if named.is_none() {
            prune(folder);
        }
        // Only a path that the caller chose may replace a file.
        let mut open = std::fs::OpenOptions::new();
        if named.is_some() { open.create(true).truncate(true) } else { open.create_new(true) };
        open.write(true).open(&path)?.write_all(capture)?;
        let mut fields = obj(json!({ "schema": 1, "target": role }));
        fields.extend(crate::tools::pick(recording, &["method", "start_absolute_frame", "start_frame_estimated", "stop_absolute_frame", "requested_duration_ms", "capture_wall_ms"]));
        if fields.get("start_frame_estimated") != Some(&Value::Bool(true)) {
            fields.shift_remove("start_frame_estimated");
        }
        std::fs::write(sidecar(&path), format!("{:#}\n", Value::Object(fields)))
    })();
    written.map_err(|e: std::io::Error| format!("Could not save the capture to {}: {e}", path.display()))?;
    Ok(path)
}

/// Writes a result to summary_output_path, and adds that path to it.
fn write_summary(args: &Obj, body: &mut Obj) -> Result<(), ToolError> {
    if let Some(path) = text(args, "summary_output_path").filter(|p| !p.is_empty()).map(resolve_path) {
        let written = path.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| std::fs::write(&path, format!("{:#}", Value::Object(body.clone()))));
        written.map_err(|e| ToolError::Plain(format!("Cannot write {}: {e}", path.display())))?;
        body.insert("summary_output_path".into(), json!(path));
    }
    Ok(())
}
/// A result without an analysis. The summary file says why there is none.
fn failure(args: &Obj, body: Value) -> Reply {
    let mut body = obj(body);
    body.retain(|_, value| !value.is_null());
    write_summary(args, &mut body)?;
    done(body)
}

fn baseline(args: &Obj) -> Result<Option<Obj>, ToolError> {
    if let Some(inline) = args.get("baseline") {
        return inline.as_object().cloned().map(Some).ok_or_else(|| ToolError::Plain("baseline must be an object when provided".into()));
    }
    let Some(path) = args.get("baseline_path") else { return Ok(None) };
    let Some(path) = path.as_str().filter(|p| !p.is_empty()).map(resolve_path) else {
        return plain("baseline_path must be a non-empty string when provided");
    };
    match serde_json::from_slice(&read(&path)?) {
        Ok(Value::Object(summary)) => Ok(Some(summary)),
        Ok(_) => plain(format!("baseline_path did not contain a JSON object: {}", path.display())),
        Err(e) => plain(format!("baseline_path is not a JSON file: {}: {e}", path.display())),
    }
}

fn finish(args: &Obj, mut summary: Obj) -> Reply {
    // Suggestions to analyze again mean the capture of this result.
    if let Some(path) = summary.get("capture").and_then(|c| c.get("path")).filter(|p| p.is_string()).cloned() {
        for advice in summary.get_mut("recommended_tools").and_then(Value::as_array_mut).into_iter().flatten() {
            if advice["tool"] == "capture_micro_profiler" && advice["arguments"]["action"] == "analyze" {
                advice["arguments"]["input_path"] = path.clone();
            }
        }
    }
    if let Some(baseline) = baseline(args)? {
        let limit = number(args, "max_comparison_rows")?.unwrap_or(20.0).trunc().clamp(1.0, 100.0) as usize;
        let compared = compare(&summary, &baseline, (text(args, "baseline_label"), text(args, "current_label")), limit);
        summary.insert("baseline_comparison".into(), compared);
    }
    write_summary(args, &mut summary)?;
    if args.get("include_comparison_index") != Some(&Value::Bool(true)) {
        summary.shift_remove("comparison_index");
    }
    done(summary)
}

// --- Studio ---------------------------------------------------------------------------------------

struct Transfer {
    id: String,
    bytes: u64,
    max_chunk: u64,
}

fn transfer_of(value: Option<&Value>) -> Option<Transfer> {
    let fields = value?.as_object()?;
    let whole = |key: &str| fields.get(key).and_then(Value::as_f64).filter(|n| *n > 0.0 && n.fract() == 0.0).map(|n| n as u64);
    Some(Transfer { id: text(fields, "transfer_id").filter(|id| !id.is_empty())?.into(), bytes: whole("total_bytes")?, max_chunk: whole("max_chunk_bytes")? })
}

async fn ask(bridge: &Arc<Bridge>, endpoint: &str, data: Value, peer: &Peer, timeout_ms: u64) -> Result<Value, ToolError> {
    bridge.request(endpoint, &data, &peer.id, timeout_ms, None, None, false).await.map(Arc::unwrap_or_clone)
}

/// Copies a capture out of Studio in parts. The error may carry what Studio said.
async fn pull(bridge: &Arc<Bridge>, transfer: &Transfer, peer: &Peer) -> Result<Vec<u8>, (String, Option<Obj>)> {
    let fail = |message: String| Err((message, None));
    if transfer.bytes > MAX_CAPTURE {
        return fail(format!("The capture is {} bytes, more than the {MAX_CAPTURE}-byte limit.", transfer.bytes));
    }
    let through_server = is_client(&peer.role);
    let size = if through_server { CLIENT_CHUNK } else { SERVER_CHUNK }.min(transfer.max_chunk);
    let mut capture = Vec::with_capacity(transfer.bytes as usize);
    while (capture.len() as u64) < transfer.bytes {
        let offset = capture.len() as u64;
        let wanted = size.min(transfer.bytes - offset);
        let started = Instant::now();
        let request = json!({ "transfer_id": transfer.id, "offset": offset, "length": wanted });
        let reply = ask(bridge, "/api/micro-profiler-read", request, peer, MARGIN_MS).await.map_err(|e| (e.message(), None))?;
        let took = started.elapsed();
        let Value::Object(fields) = reply else { return fail(format!("The plugin returned no data for capture bytes {offset}-{}.", offset + wanted)) };
        if let Some(error) = text(&fields, "error") {
            return Err((text(&fields, "message").unwrap_or(error).into(), Some(fields)));
        }
        let right_part = text(&fields, "transfer_id") == Some(transfer.id.as_str()) && fields.get("offset").and_then(Value::as_f64) == Some(offset as f64);
        let Some(data) = text(&fields, "data").filter(|_| right_part) else {
            return fail(format!("The plugin answered a different capture chunk than bytes {offset}-{}.", offset + wanted));
        };
        let chunk = STANDARD.decode(data).unwrap_or_default();
        if chunk.len() as u64 != wanted {
            return fail(format!("Capture chunk at {offset} decoded to {} bytes, expected {wanted}.", chunk.len()));
        }
        capture.extend(chunk);
        // A game's connection to its client breaks when it is busy with this all the time.
        if through_server && (capture.len() as u64) < transfer.bytes {
            tokio::time::sleep(took).await;
        }
    }
    Ok(capture)
}

async fn record(app: &Arc<App>, action: &str, mut options: Options, args: &Obj) -> Reply {
    let bridge = &app.bridge;
    let target = one_peer(bridge, &choice(args, "server", is_runtime), text(args, "instance_id"), "capture_micro_profiler profiles one runtime peer at a time. Pick target=\"server\" or a specific \"client-N\".")?;
    // MicroProfiler records the whole process. In a solo playtest that includes the server, which hands the capture
    // over directly, while a client would have to send it through the server.
    let mut process = bridge.scope(&target.instance);
    process.retain(|p| p.instance == target.instance);
    process.sort_by_key(|p| role_order(&p.role));
    let recorder = process.iter().find(|p| is_client(&target.role) && p.role == "server").cloned().unwrap_or_else(|| target.clone());
    let roles: Vec<&str> = process.iter().map(|p| p.role.as_str()).collect();
    let mut placement = obj(json!({ "target": target.role }));
    if recorder.role != target.role {
        placement.insert("recorded_by".into(), json!(recorder.role));
    }
    if roles.len() > 1 {
        placement.insert("process_roles".into(), json!(roles));
    }
    let with_placement = |body: Value| {
        let mut body = obj(body);
        body.extend(placement.clone());
        body
    };

    let mut request = json!({ "action": action, "__mcp_instance_id": target.instance, "__mcp_target_role": target.role });
    let mut timeout = MARGIN_MS;
    if action == "capture" {
        let duration = number(args, "duration_ms")?.unwrap_or(1000.0).floor().clamp(100.0, 30_000.0) as u64;
        request["duration_ms"] = json!(duration);
        timeout += duration;
    }
    let reply = ask(bridge, "/api/capture-micro-profiler", request, &recorder, timeout).await?;
    if !reply.is_object() {
        return done(reply);
    }
    let mut reply = with_placement(reply);
    let has_failed = text(&reply, "error").is_some();
    if has_failed || action == "start" {
        reply.shift_remove("transfer");
        return if has_failed { failure(args, reply.into()) } else { done(reply) };
    }
    let release = async |id: &str| {
        let _ = ask(bridge, "/api/micro-profiler-release", json!({ "transfer_id": id }), &recorder, crate::bridge::DEFAULT_TIMEOUT_MS).await;
    };
    let Some(transfer) = transfer_of(reply.get("transfer")) else {
        if let Some(id) = reply.get("transfer").and_then(|t| t.get("transfer_id")).and_then(Value::as_str) {
            release(id).await;
        }
        let body = json!({ "error": "micro_profiler_transfer_invalid", "message": "Studio finished the capture but did not stage readable capture data." });
        return failure(args, with_fields(with_placement(body), [("recording", reply.get("recording").cloned()), ("transfer", reply.get("transfer").cloned())]));
    };
    let recording = reply.get("recording").and_then(Value::as_object).cloned().unwrap_or_default();
    let capture = match pull(bridge, &transfer, &recorder).await {
        Ok(capture) => capture,
        Err((error, detail)) => {
            release(&transfer.id).await;
            let body = json!({ "error": "micro_profiler_transfer_failed", "message": format!("The capture was recorded but could not be copied from Studio: {error}") });
            return failure(args, with_fields(with_placement(body), [("recording", Some(recording.into())), ("detail", detail.map(Value::Object))]));
        }
    };

    // A capture that cannot be saved is still analyzed.
    let (path, save_error) = match save(&capture, text(args, "output_path"), &target.role, &recording) {
        Ok(path) => (Some(path), None),
        Err(error) => (None, Some(error)),
    };
    let bytes = capture.len();
    options.window = window_of(&recording);
    options.role = Some(target.role.clone());
    let mut summary = analyzed(capture, options).await?;
    summary.insert("action".into(), json!(action));
    summary.extend(placement.clone());
    let about = with_fields(
        obj(json!({ "bytes": bytes, "source": "studio" })),
        [("path", path.map(|p| json!(p))), ("save_error", save_error.map(Value::String))].into_iter()
            .chain(["method", "first_frame_wait_ms", "stream", "stopped_by"].map(|key| (key, recording.get(key).cloned()))),
    );
    summary.insert("capture".into(), about);
    if let Some(state) = reply.get("capture_state") {
        summary.insert("capture_state".into(), state.clone());
    }
    if let Some(quality) = summary.get_mut("data_quality").and_then(Value::as_object_mut) {
        let list = |value: Option<&Value>| value.and_then(Value::as_array).cloned().unwrap_or_default();
        let mut reasons = list(quality.get("partial_reasons"));
        reasons.extend((recording.get("stream").and_then(|s| s.get("size_limit_reached")) == Some(&Value::Bool(true))).then(|| json!("stream_size_limit_reached")));
        reasons.extend((text(&recording, "stopped_by") == Some("max_duration")).then(|| json!("recording_time_limit_reached")));
        quality.insert("partial".into(), json!(!reasons.is_empty()));
        quality.insert("partial_reasons".into(), reasons.into());
        let mut notes: Vec<Value> = list(recording.get("notes")).into_iter().filter(Value::is_string).collect();
        if roles.len() > 1 {
            let through = if recorder.role == target.role { String::new() } else { format!(" (it was recorded through the {} Peer)", recorder.role) };
            notes.push(json!(format!("This Studio process runs {}, and MicroProfiler records the whole process, so this capture includes the timers of every role in it{through}. Label your own work with debug.profilebegin to tell roles apart, or use multiplayer_playtest for a separate process per role.", roles.join(", "))));
        }
        if !notes.is_empty() {
            notes.extend(list(quality.get("notes")));
            quality.insert("notes".into(), notes.into());
        }
    }
    finish(args, summary)
}

fn with_fields<'a>(mut body: Obj, fields: impl IntoIterator<Item = (&'a str, Option<Value>)>) -> Value {
    body.extend(fields.into_iter().filter_map(|(key, value)| Some((key.to_string(), value?))));
    body.into()
}

pub async fn capture_micro_profiler(app: &Arc<App>, args: &Obj) -> Reply {
    let action = match args.get("action") {
        None | Some(Value::Null) => "capture",
        Some(action) => action.as_str().unwrap_or(""),
    };
    if !["capture", "start", "stop", "analyze"].contains(&action) {
        return plain("action must be one of capture, start, stop, analyze");
    }
    optional_text(args, "output_path")?;
    optional_text(args, "summary_output_path")?;
    let mut options = options(args)?;
    if action != "analyze" {
        if args.contains_key("input_path") {
            return plain("input_path is only used with action=\"analyze\"");
        }
        return record(app, action, options, args).await;
    }
    let Some(path) = text(args, "input_path").filter(|p| !p.is_empty()).map(resolve_path) else {
        return plain("input_path is required for action=\"analyze\": a capture_path from an earlier capture, or a MicroProfiler .gprx dump");
    };
    let capture = read(&path)?;
    let window = recorded_window(&path);
    let about = json!({ "path": path, "bytes": capture.len(), "source": "file", "recorded_window": window.is_some() });
    options.window = window.unwrap_or_default();
    let mut summary = analyzed(capture, options).await?;
    summary.insert("action".into(), json!(action));
    summary.insert("capture".into(), about);
    finish(args, summary)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn analyzes_and_compares_a_capture() {
        let look = |capture: &[u8]| analyze(capture.to_vec(), &options(&obj(json!({ "include_comparison_index": true }))).ok().unwrap()).unwrap();
        let summary = look(include_bytes!("../tests/captures/mixed.gprx"));
        assert_eq!(summary["counts"]["events"], 10374);
        let same = compare(&summary, &summary, (None, None), 100);
        let timers = same["timers"].as_array().unwrap();
        assert!(!timers.is_empty() && timers.iter().all(|t| t["delta_inclusive_us"] == 0 && t["current_count"] == t["baseline_count"]));
        assert_eq!(look(b"not a capture")["error"], "micro_profiler_decode_failed");
    }
}
