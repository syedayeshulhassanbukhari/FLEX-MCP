//! What the tools do. The larger ones have files of their own.

use crate::App;
use crate::bridge::{Bridge, MAX_WAIT_MS, Obj, Peer, Resolved, ToolError, is_client, is_runtime, now_ms, obj, plain, role_order, uuid, valid_operation_id};
use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use futures_util::future::join_all;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::watch;
use tokio::task::AbortHandle;

/// These use the API key, sign-in or files of the session that calls them, so they never run in another one.
const PERSONAL: [&str; 7] = ["call_service", "import_from_blender", "preview_asset", "upload_asset", "generate_model", "manage_monetization", "manage_experience"];
/// Arguments that name a local file, as [tool, argument].
const FILES: [[&str; 2]; 12] = [
    ["export_rbxm", "output_path"], ["capture_script_profiler", "output_path"], ["import_rbxm", "source"],
    ["manage_instance", "local_place_file"], ["manage_instance", "studio_executable"], ["manage_instance", "studio_working_directory"],
    ["capture_video", "output_path"], ["capture_video", "input_path"],
    ["capture_micro_profiler", "input_path"], ["capture_micro_profiler", "output_path"], ["capture_micro_profiler", "summary_output_path"], ["capture_micro_profiler", "baseline_path"],
];

/// Prepares a call for the server that owns the port. False when it must run here instead.
pub fn may_forward(app: &App, name: &str, args: &mut Obj) -> bool {
    let versions = name == "manage_instance" && text(args, "action") == Some("list_place_versions"); // needs the API key
    if PERSONAL.contains(&name) || versions || (name == "get_request_status" && text(args, "request_id").is_some_and(|id| crate::generate::knows(app, id))) {
        return false;
    }
    // The other server has its own working folder.
    for [_, key] in FILES.iter().filter(|[tool, _]| *tool == name) {
        let file = match args.get_mut(*key) {
            Some(Value::Object(source)) => source.get_mut("path"),
            file => file,
        };
        if let Some(Value::String(path)) = file.filter(|p| p.as_str() != Some("")) {
            *path = resolve_path(path).to_string_lossy().into_owned();
        }
    }
    true
}
/// Tools that stop when their caller cancels. The others always finish what they started.
const CANCELLABLE: [&str; 5] = ["grep_scripts", "get_runtime_logs", "get_request_status", "eval_server_runtime", "eval_client_runtime"];

pub enum Outcome {
    Json(Arc<Value>),
    /// JSON that reports a failure its own fields do not show.
    Failed(Value),
    /// A finished MCP result, for example from the server that owns the port.
    Mcp(Value),
}

pub type Reply = Result<Outcome, ToolError>;

pub fn done(value: impl Into<Value>) -> Reply {
    Ok(Outcome::Json(Arc::new(value.into())))
}

pub async fn run(app: &Arc<App>, name: &str, args: Obj) -> Reply {
    // Cancelling a playtest start also ends what it started; the other playtest actions always finish.
    let starts_playtest = name.ends_with("_playtest") && text(&args, "action") == Some("start");
    if CANCELLABLE.contains(&name) || starts_playtest {
        return call(app, name, args).await;
    }
    let (app, name) = (app.clone(), name.to_string());
    match tokio::spawn(async move { call(&app, &name, args).await }).await {
        Ok(reply) => reply,
        Err(error) => plain(format!("Tool task failed: {error}")),
    }
}

// --- arguments ------------------------------------------------------------------------------------

pub fn text<'a>(args: &'a Obj, key: &str) -> Option<&'a str> {
    args.get(key).and_then(Value::as_str)
}
fn required<'a>(args: &'a Obj, key: &str, message: &str) -> Result<&'a str, ToolError> {
    text(args, key).filter(|v| !v.is_empty()).ok_or_else(|| ToolError::Plain(message.into()))
}
/// The named arguments the caller passed, in this order.
pub fn pick(args: &Obj, keys: &[&str]) -> Obj {
    keys.iter().filter_map(|k| Some(((*k).to_string(), args.get(*k)?.clone()))).collect()
}
fn revision(args: &Obj, tool: &str, data: &mut Obj) -> Result<(), ToolError> {
    match text(args, "expected_revision") {
        Some("") => plain(format!("{tool} expected_revision must be a nonempty string")),
        Some(revision) => {
            data.insert("expectedRevision".into(), json!(revision));
            Ok(())
        }
        None => Ok(()),
    }
}

/// "42", "10-20", "10:20", "10-" or "-20" as start and end lines.
fn parse_lines(range: &str) -> Option<(Option<u64>, Option<u64>)> {
    let line = |part: &str| match part.trim() {
        "" => Some(None),
        digits if digits.bytes().all(|b| b.is_ascii_digit()) => digits.parse().ok().filter(|n| *n >= 1).map(Some),
        _ => None,
    };
    let (start, end) = match range.split_once(['-', ':']) {
        Some((start, end)) => (line(start)?, line(end)?),
        None => (line(range)?, line(range)?),
    };
    let ordered = !matches!((start, end), (Some(s), Some(e)) if s > e);
    (ordered && (start.is_some() || end.is_some())).then_some((start, end))
}
fn line_range(args: &Obj, tool: &str) -> Result<(Option<u64>, Option<u64>), ToolError> {
    match args.get("line_range") {
        None => Ok((None, None)),
        Some(range) => range.as_str().and_then(parse_lines).ok_or_else(|| {
            ToolError::Plain(format!("{tool} line_range must be a string like \"42\", \"10-20\", \"10-\", or \"-20\""))
        }),
    }
}

/// One edit in the plugin's shape: old_string, new_string and an optional startLine.
fn script_edit(edit: &Obj, label: &str) -> Result<Obj, ToolError> {
    let mut out = pick(edit, &["old_string", "new_string"]);
    match line_range(edit, label)? {
        (None, None) => {}
        (Some(start), Some(end)) if start == end => {
            out.insert("startLine".into(), json!(start));
        }
        _ => return plain(format!("{label} line_range must be a single line like \"42\"")),
    }
    Ok(out)
}

pub fn resolve_path(path: &str) -> PathBuf {
    std::path::absolute(path).unwrap_or_else(|_| path.into())
}
fn write_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, bytes)
}

/// Ambiguous-path warnings the plugin adds to a reply that this server rebuilds.
fn path_notice(response: &Value, out: &mut Obj) {
    if let Some(paths) = response.get("ambiguousPaths").filter(|p| p.is_array()) {
        out.insert("ambiguousPaths".into(), paths.clone());
    }
    if let Some(warning) = response.get("pathWarning").filter(|w| w.is_string()) {
        out.insert("pathWarning".into(), warning.clone());
    }
}
pub fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null | Value::Bool(false)) => false,
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Number(n)) => n.as_f64() != Some(0.0),
        _ => true,
    }
}
pub fn shown(value: Option<&Value>, fallback: &str) -> String {
    match value {
        None | Some(Value::Null) => fallback.into(),
        Some(Value::String(s)) => s.clone(),
        Some(other) => other.to_string(),
    }
}

// --- routing --------------------------------------------------------------------------------------

#[derive(Clone)]
pub enum Target {
    Role(Option<&'static str>),
    /// A role the caller may choose. An instance_id that names one accepted peer replaces the fallback.
    Choice { requested: Option<String>, fallback: String, accepts: fn(&str) -> bool },
}

pub fn choice(args: &Obj, fallback: &str, accepts: fn(&str) -> bool) -> Target {
    Target::Choice { requested: text(args, "target").filter(|t| !t.is_empty()).map(str::to_string), fallback: fallback.into(), accepts }
}

fn peer_named_by(bridge: &Bridge, instance_id: Option<&str>) -> Option<Peer> {
    let id = instance_id?;
    let mut named = bridge.scope(id).into_iter().filter(|p| is_runtime(&p.role) && (p.instance == id || format!("{}-{}", p.instance, p.role) == id));
    named.next().filter(|_| named.next().is_none())
}

pub fn role_for(bridge: &Bridge, target: &Target, instance_id: Option<&str>) -> Result<Option<String>, ToolError> {
    let (requested, fallback, accepts) = match target {
        Target::Role(role) => return Ok(role.map(str::to_string)),
        Target::Choice { requested, fallback, accepts } => (requested, fallback, accepts),
    };
    let named = peer_named_by(bridge, instance_id).filter(|p| accepts(&p.role));
    let (Some(named), Some(id)) = (named, instance_id) else { return Ok(Some(requested.as_ref().unwrap_or(fallback).clone())) };
    let Some(requested) = requested else { return Ok(Some(named.role)) };
    if *requested == named.role || ["all", "all-clients", "edit-and-clients"].contains(&requested.as_str()) {
        return Ok(Some(requested.clone()));
    }
    let roles: Vec<String> = bridge.scope(id).into_iter().map(|p| p.role).collect();
    if !roles.contains(requested) {
        return Err(bridge.routing("target_role_not_present_on_instance", format!("instance_id \"{id}\" has no {requested} Peer; connected roles: {}. A playtest client that disconnected does not return; restart the playtest to get it back.", roles.join(", "))));
    }
    let role = named.role;
    Err(bridge.routing("ambiguous_target", format!("instance_id \"{id}\" selects {role}, but target={requested}. Omit target, pass target={role}, or pass the controller Instance ID with target={requested}.")))
}

pub const NO_FANOUT: &str = "This tool does not support target=all. Pick a specific role or omit target.";

pub fn one_peer(bridge: &Bridge, target: &Target, instance_id: Option<&str>, no_fanout: &str) -> Result<Peer, ToolError> {
    match bridge.resolve(instance_id, role_for(bridge, target, instance_id)?.as_deref())? {
        Resolved::Single(peer) => Ok(peer),
        Resolved::Fanout(_) => Err(bridge.routing("target_role_not_present_on_instance", no_fanout)),
    }
}

pub fn one_role(bridge: &Bridge, role: &str, instance_id: Option<&str>) -> Result<Peer, ToolError> {
    match bridge.resolve(instance_id, Some(role))? {
        Resolved::Single(peer) => Ok(peer),
        Resolved::Fanout(_) => Err(bridge.routing("target_role_not_present_on_instance", "Pick a specific target role for this tool.")),
    }
}

/// The instance that `instance_id` names, or the only one connected.
pub fn instance_only(bridge: &Bridge, instance_id: Option<&str>) -> Result<String, ToolError> {
    match instance_id {
        Some(id) => bridge.resolve_instance(id).ok_or_else(|| {
            bridge.routing("unrecognized_instance_id", format!("instance_id \"{id}\" is not connected. Pass a connected top-level or grouped role-suffixed Instance ID."))
        }),
        None => one_peer(bridge, &Target::Role(None), None, "Multiple Studio process scopes are connected. Pass instance_id to disambiguate.").map(|p| p.instance),
    }
}

pub fn roles(bridge: &Bridge, instance: &str) -> Vec<String> {
    bridge.scope(instance).into_iter().map(|p| p.role).collect()
}
/// In numeric order.
pub fn client_roles(bridge: &Bridge, instance: &str) -> Vec<String> {
    let mut clients = roles(bridge, instance);
    clients.retain(|r| is_client(r));
    clients.sort_by_key(|r| role_order(r));
    clients
}

/// Sends to the peer that has `role` in the scope of `instance` right now.
pub async fn ask_role(bridge: &Arc<Bridge>, endpoint: &str, data: Value, instance: &str, role: &str, timeout_ms: u64) -> Result<Arc<Value>, ToolError> {
    let Some(peer) = bridge.scope(instance).into_iter().find(|p| p.role == role) else {
        return Err(bridge.routing("target_role_not_present_on_instance", format!("Routing scope for instance \"{instance}\" has no role \"{role}\".")));
    };
    bridge.request(endpoint, &data, &peer.id, timeout_ms, None, None, false).await
}

/// The instance whose viewport receives input, and its client role during a playtest.
pub fn viewport(bridge: &Bridge, instance_id: Option<&str>) -> Result<(String, Option<String>), ToolError> {
    let (peers, default) = match bridge.resolve(instance_id, None) {
        Ok(Resolved::Single(peer)) => (bridge.scope(&peer.instance), Some(peer.instance)),
        Ok(Resolved::Fanout(_)) => return Err(bridge.routing("target_role_not_present_on_instance", "A single runtime target is required.")),
        // Without an edit peer there is no default role, but a client viewport is still valid.
        Err(ToolError::Routing { code: "target_role_required", .. }) => (instance_id.map_or_else(|| bridge.peers(), |id| bridge.scope(id)), None),
        Err(error) => return Err(error),
    };
    let named = peer_named_by(bridge, instance_id).filter(|p| is_client(&p.role));
    let client = named.or_else(|| peers.iter().filter(|p| is_client(&p.role)).min_by(|a, b| (&a.role, &a.id).cmp(&(&b.role, &b.id))).cloned());
    match (client, default) {
        (Some(client), _) => Ok((client.instance, Some(client.role))),
        (None, Some(instance)) => Ok((instance, None)),
        (None, None) => {
            let roles: Vec<&str> = peers.iter().map(|p| p.role.as_str()).collect();
            Err(bridge.routing("target_role_not_present_on_instance", format!("No edit or client viewport is connected in this scope. Connected roles: {}.", roles.join(", "))))
        }
    }
}

// --- calls ----------------------------------------------------------------------------------------

async fn call(app: &Arc<App>, name: &str, args: Obj) -> Reply {
    let bridge = &app.bridge;
    let args = &args;
    let instance_id = text(args, "instance_id");
    let operation_id = text(args, "operation_id");
    let send = async |endpoint: &str, data: Obj, target: Target, instance_id: Option<&str>| {
        let peer = one_peer(bridge, &target, instance_id, NO_FANOUT)?;
        bridge.request(endpoint, &Value::Object(data), &peer.id, crate::bridge::DEFAULT_TIMEOUT_MS, operation_id, None, false).await
    };
    let default = Target::Role(None);
    let pass = async |endpoint: &str, data: Obj| send(endpoint, data, default.clone(), instance_id).await.map(Outcome::Json);
    let path_required = || required(args, "instancePath", &format!("Instance path is required for {name}"));

    match name {
        "get_connected_instances" => connected_instances(bridge),
        "get_request_status" => request_status(app, args).await,
        "capture_screenshot" => crate::capture::screenshot(app, args).await,
        "capture_micro_profiler" => crate::profiler::capture_micro_profiler(app, args).await,
        "capture_video" => crate::video::capture_video(app, args).await,
        "manage_instance" => crate::launches::manage_instance(app, args).await,
        "save_place" => crate::save::save_place(app, args).await,
        "capture_device_matrix" => crate::capture::device_matrix(app, args).await,
        "get_place_info" => pass("/api/place-info", Obj::new()).await,
        "search_objects" => {
            let mut data = pick(args, &["query"]);
            data.insert("searchType".into(), args.get("searchType").cloned().unwrap_or(json!("name")));
            data.extend(pick(args, &["propertyName", "path", "className", "maxResults"]));
            pass("/api/search-objects", data).await
        }
        "get_instance_properties" => {
            path_required()?;
            pass("/api/instance-properties", pick(args, &["instancePath", "excludeSource"])).await
        }
        "get_attributes" => {
            path_required()?;
            pass("/api/get-attributes", pick(args, &["instancePath"])).await
        }
        "get_project_structure" => pass("/api/project-structure", pick(args, &["path", "maxDepth", "scriptsOnly"])).await,
        "set_properties" => {
            required(args, "instancePath", "instancePath and properties are required for set_properties")?;
            if args.get("dryRun") == Some(&json!(true)) && args.get("atomic") != Some(&json!(true)) {
                return plain("set_properties dryRun requires atomic: true");
            }
            pass("/api/set-properties", pick(args, &["instancePath", "properties", "atomic", "dryRun"])).await
        }
        "get_script_source" if args.contains_key("scripts") => read_scripts(bridge, args).await,
        "get_script_source" => {
            let (start, end) = line_range(args, name)?;
            let path = path_required()?;
            let mut data = pick(args, &["instancePath"]);
            data.extend(start.map(|n| ("startLine".into(), json!(n))));
            data.extend(end.map(|n| ("endLine".into(), json!(n))));
            script_source(path, &*send("/api/get-script-source", data, default, instance_id).await?)
        }
        "set_script_source" => {
            required(args, "instancePath", "Instance path and source code string are required for set_script_source")?;
            let mut data = pick(args, &["instancePath", "source"]);
            revision(args, name, &mut data)?;
            pass("/api/set-script-source", data).await
        }
        "edit_script_lines" if args.contains_key("scripts") => {
            done(failures_first(obj(Arc::unwrap_or_clone(current(send("/api/edit-scripts", edit_scripts(args)?, default, instance_id).await?)?))))
        }
        "edit_script_lines" => pass("/api/edit-script-lines", edit_lines(args)?).await,
        "insert_script_lines" => {
            required(args, "instancePath", "Instance path and newContent are required for insert_script_lines")?;
            let mut data = pick(args, &["instancePath"]);
            data.insert("afterLine".into(), args.get("afterLine").cloned().unwrap_or(json!(0)));
            data.extend(pick(args, &["newContent"]));
            revision(args, name, &mut data)?;
            pass("/api/insert-script-lines", data).await
        }
        "delete_script_lines" => {
            let (Some(start), Some(end)) = line_range(args, name)? else {
                return plain("delete_script_lines requires line_range as \"start-end\" or a single line like \"42\"");
            };
            required(args, "instancePath", "Instance path, startLine, and endLine are required for delete_script_lines")?;
            let mut data = pick(args, &["instancePath"]);
            data.insert("startLine".into(), json!(start));
            data.insert("endLine".into(), json!(end));
            revision(args, name, &mut data)?;
            pass("/api/delete-script-lines", data).await
        }
        "selection" => match text(args, "action") {
            Some("get") => send("/api/get-selection", Obj::new(), Target::Role(Some("edit")), instance_id).await.map(Outcome::Json),
            Some("set") => {
                let mut data = pick(args, &["paths"]);
                if data.is_empty() {
                    return plain("selection action=set requires a paths array; empty clears");
                }
                data.insert("mode".into(), args.get("mode").cloned().unwrap_or(json!("set")));
                send("/api/set-selection", data, Target::Role(Some("edit")), instance_id).await.map(Outcome::Json)
            }
            _ => {
                let (instance, client) = viewport(bridge, instance_id)?;
                let target = Target::Choice { requested: client, fallback: "edit".into(), accepts: |_| false };
                send("/api/focus-viewport", pick(args, &["path", "from", "padding", "angleY"]), target, Some(&instance)).await.map(Outcome::Json)
            }
        },
        "execute_luau" => {
            let code = required(args, "code", "Code is required for execute_luau")?;
            let mut reply = send("/api/execute-luau", pick(args, &["code"]), choice(args, "edit", |_| true), instance_id).await?;
            if let Some(tip) = tip(code, &reply) {
                Arc::make_mut(&mut reply)["tip"] = json!(tip);
            }
            Ok(Outcome::Json(reply))
        }
        "eval_server_runtime" | "eval_client_runtime" => eval_runtime(app, name, args).await,
        "grep_scripts" => {
            let pattern = required(args, "pattern", "Pattern is required for grep_scripts")?;
            if pattern.len() > 4096 {
                return plain("Pattern must not exceed 4096 UTF-8 bytes");
            }
            let data = pick(args, &["pattern", "caseSensitive", "usePattern", "contextLines", "maxResults", "maxResultsPerScript", "filesOnly", "path", "classFilter"]);
            let peer = one_peer(bridge, &default, instance_id, NO_FANOUT)?;
            bridge.request("/api/grep-scripts", &Value::Object(data), &peer.id, 120_000, None, None, true).await.map(Outcome::Json)
        }
        "find_and_replace_in_scripts" => {
            required(args, "pattern", "pattern is required for find_and_replace_in_scripts")?;
            let mut data = pick(args, &["pattern", "replacement", "caseSensitive", "usePattern", "path", "classFilter", "dryRun", "maxReplacements"]);
            if let Some(revisions) = args.get("expected_revisions") {
                if revisions.as_object().is_none_or(|r| r.iter().any(|(path, rev)| path.is_empty() || rev.as_str().is_none_or(str::is_empty))) {
                    return plain("find_and_replace_in_scripts expected_revisions must map script paths to nonempty revision strings");
                }
                data.insert("expectedRevisions".into(), revisions.clone());
            }
            if args.get("all_or_none") == Some(&json!(true)) {
                data.insert("allOrNone".into(), json!(true));
            }
            let reply = send("/api/find-and-replace-in-scripts", data, default, instance_id).await?;
            if reply.get("partial").is_none() {
                return Ok(Outcome::Json(reply));
            }
            done(failures_first(obj(Arc::unwrap_or_clone(reply))))
        }
        "get_runtime_logs" => runtime_logs(bridge, args).await,
        "breakpoints" => {
            let mut data = args.clone();
            data.shift_remove("target");
            data.shift_remove("instance_id");
            let peer = one_peer(bridge, &choice(args, "edit", is_runtime), instance_id, NO_FANOUT)?;
            data.insert("__mcp_target_role".into(), json!(peer.role));
            with_role(bridge, "/api/breakpoints", data, &peer).await.map(Outcome::Json)
        }
        "simulate_mouse_input" | "simulate_keyboard_input" => {
            let mouse = name == "simulate_mouse_input";
            if mouse && text(args, "action") == Some("scroll") && !truthy(args.get("wheel")) {
                return plain("wheel must be a non-zero number when action is scroll");
            }
            if !mouse && !truthy(args.get("keyCode")) && !args.contains_key("text") {
                return plain("keyCode or text is required for simulate_keyboard_input");
            }
            let (instance, client) = viewport(bridge, instance_id)?;
            let role = role_for(bridge, &choice(args, client.as_deref().unwrap_or("edit"), is_client), instance_id)?;
            let target = Target::Choice { requested: role, fallback: String::new(), accepts: |_| false };
            let (endpoint, keys): (_, &[&str]) = if mouse {
                ("/api/simulate-mouse-input", &["action", "x", "y", "button", "wheel"])
            } else {
                ("/api/simulate-keyboard-input", &["keyCode", "action", "duration", "text"])
            };
            send(endpoint, pick(args, keys), target, Some(&instance)).await.map(Outcome::Json)
        }
        "get_memory_breakdown" => read_peers(bridge, "/api/get-memory-breakdown", pick(args, &["tags"]), args).await,
        "get_scene_analysis" => read_peers(bridge, "/api/get-scene-analysis", pick(args, &["mode", "topN", "raw"]), args).await,
        "export_rbxm" => {
            let count = args["instance_paths"].as_array().map_or(0, Vec::len);
            if count == 0 {
                return plain("instance_paths must be a non-empty array for export_rbxm");
            }
            let output = resolve_path(required(args, "output_path", "output_path is required for export_rbxm")?);
            let response = send("/api/export-rbxm", pick(args, &["instance_paths"]), choice(args, "edit", |r| r == "server"), instance_id).await?;
            let mut out = Obj::new();
            let encoded = response.get("base64").and_then(Value::as_str).filter(|b| !b.is_empty());
            if truthy(response.get("error")) {
                out.insert("error".into(), response["error"].clone());
            } else if let Some(encoded) = encoded {
                let written = STANDARD.decode(encoded).map_err(std::io::Error::other).and_then(|bytes| write_file(&output, &bytes).map(|()| bytes.len()));
                match written {
                    Ok(bytes) => {
                        out.insert("bytes_written".into(), json!(bytes));
                        out.insert("instance_count".into(), response.get("instance_count").cloned().unwrap_or(json!(count)));
                        out.insert("output_path".into(), json!(output));
                    }
                    Err(error) => {
                        out.insert("error".into(), json!(format!("failed to write {}: {error}", output.display())));
                    }
                }
            } else {
                out.insert("error".into(), json!("plugin returned no base64 payload"));
            }
            path_notice(&response, &mut out);
            done(out)
        }
        "capture_script_profiler" => {
            let output = text(args, "output_path").filter(|p| !p.is_empty()).map(resolve_path);
            let mut data = pick(args, &["duration_ms", "frequency", "max_functions", "min_total_us", "filter", "include_native", "include_plugin"]);
            if output.is_some() {
                data.insert("__mcp_include_raw_json".into(), json!(true));
            }
            let peer = one_peer(bridge, &choice(args, "server", is_runtime), instance_id, "capture_script_profiler profiles one runtime peer at a time. Pick target=\"server\" or a specific \"client-N\".")?;
            data.insert("__mcp_instance_id".into(), json!(peer.instance));
            data.insert("__mcp_target_role".into(), json!(peer.role));
            let mut body = Arc::unwrap_or_clone(with_role(bridge, "/api/capture-script-profiler", data, &peer).await?);
            if let Some(body) = body.as_object_mut()
                && let Some(Value::String(raw)) = body.get("raw_json").cloned()
            {
                body.shift_remove("raw_json");
                if let Some(output) = output {
                    write_file(&output, raw.as_bytes()).map_err(|e| ToolError::Plain(format!("failed to write {}: {e}", output.display())))?;
                    body.insert("output_path".into(), json!(output));
                }
            }
            done(body)
        }
        "get_roblox_docs" => crate::docs::tool(args).await,
        "get_roblox_skills" => crate::skills::tool(args).await,
        "solo_playtest" => crate::playtest::solo(app, args).await,
        "multiplayer_playtest" => crate::playtest::multiplayer(app, args).await,
        "set_network_profile" => crate::simulation::set_network_profile(bridge, args).await,
        "get_simulation_state" => crate::simulation::simulation_state(bridge, args).await,
        "reset_simulation_state" => crate::simulation::reset_simulation_state(bridge, args).await,
        "get_device_simulator_state" => crate::simulation::device_simulator_state(bridge, args).await,
        "set_device_simulator" => crate::simulation::set_device_simulator(bridge, args).await,
        "insert_asset" => {
            if !truthy(args.get("assetId")) {
                return plain("Asset ID is required for insert_asset");
            }
            let mut data = pick(args, &["assetId"]);
            data.insert("parentPath".into(), json!(text(args, "parentPath").filter(|p| !p.is_empty()).unwrap_or("game.Workspace")));
            data.extend(pick(args, &["position"]));
            pass("/api/insert-asset", data).await
        }
        "import_rbxm" => {
            let parent = required(args, "parent_path", "parent_path is required for import_rbxm")?;
            if operation_id.is_some_and(|id| !valid_operation_id(id)) {
                return plain("operation_id must be a nonblank string of at most 128 characters.");
            }
            let (bytes, label) = match crate::rbxm::read(&args["source"], parent).await {
                Ok(input) => input,
                Err(error) => return done(json!({ "error": error })),
            };
            let data = obj(json!({ "base64": STANDARD.encode(bytes), "parent_path": parent, "source_label": label }));
            send("/api/import-rbxm", data, choice(args, "edit", |r| r == "server"), instance_id).await.map(Outcome::Json)
        }
        "search_assets" => crate::assets::search(args).await,
        "get_asset_details" => crate::assets::details(args).await,
        "get_asset_thumbnail" => crate::assets::thumbnail(args).await,
        "preview_asset" => crate::assets::preview(app, args).await,
        "upload_asset" => crate::assets::upload(app, args).await,
        "import_from_blender" => crate::blender::import(app, args).await,
        "call_service" => crate::services::call(args).await,
        "generate_model" => crate::generate::tool(app, args).await,
        "manage_monetization" => crate::monetization::tool(app, args).await,
        "manage_experience" => crate::experience::tool(app, args).await,
        _ => plain(format!("Unknown tool: {name}")),
    }
}

/// Sends to one peer and adds its role to the reply as `target`.
async fn with_role(bridge: &Arc<Bridge>, endpoint: &str, data: Obj, peer: &Peer) -> Result<Arc<Value>, ToolError> {
    let response = bridge.request(endpoint, &Value::Object(data), &peer.id, crate::bridge::DEFAULT_TIMEOUT_MS, None, None, false).await?;
    if !response.is_object() {
        return Ok(response);
    }
    let mut body = Arc::unwrap_or_clone(response);
    body["target"] = json!(peer.role);
    Ok(Arc::new(body))
}

fn script_source(path: &str, response: &Value) -> Reply {
    let mut out = Obj::new();
    if truthy(response.get("error")) {
        out.insert("error".into(), response["error"].clone());
        path_notice(response, &mut out);
        return done(out);
    }
    out.insert("path".into(), json!(text(response.as_object().unwrap_or(&Obj::new()), "instancePath").filter(|p| !p.is_empty()).unwrap_or(path)));
    let mut copy = |key: &str, when: bool| {
        if let Some(value) = response.get(key).filter(|_| when) {
            out.insert(key.into(), value.clone());
        }
    };
    let truncated = truthy(response.get("truncated"));
    let range = (truncated || truthy(response.get("isPartial"))) && response.get("startLine").is_some() && response.get("endLine").is_some();
    copy("className", true);
    copy("lineCount", true);
    copy("revision", response["revision"].is_string());
    copy("startLine", range);
    copy("endLine", range);
    copy("enabled", response["enabled"] == false);
    copy("truncated", truncated);
    copy("note", response["note"].as_str().is_some_and(|n| !n.is_empty()));
    path_notice(response, &mut out);
    let source = if truthy(response.get("numberedSource")) { "numberedSource" } else { "source" };
    out.extend(response.get(source).map(|s| ("source".into(), s.clone())));
    done(out)
}

/// A call to an endpoint that the original plugin does not have.
pub fn current(reply: Arc<Value>) -> Result<Arc<Value>, ToolError> {
    if reply["error"].as_str().is_some_and(|e| e.starts_with("Unknown endpoint")) {
        return plain("This Studio still runs an older plugin. Restart Studio, then try again.");
    }
    Ok(reply)
}

/// Names the tool that does in one call what this code did by hand. Without it, agents keep writing such code.
fn tip(code: &str, reply: &Value) -> Option<&'static str> {
    let has = |parts: &[&str]| parts.iter().any(|part| code.contains(part));
    let long = || reply["returnValue"].as_str().map_or(0, str::len) + reply["output"].to_string().len() > 10_000;
    let finds = |pattern: &str| regex_lite::Regex::new(pattern).is_ok_and(|p| p.is_match(code));
    if reply["success"] != true {
        None
    } else if finds(r"UpdateSourceAsync|\.Source\s*=[^=]") && !finds(r#"Instance\.new\(\s*["'](Module|Local)?Script"#) {
        Some("To change scripts, use edit_script_lines with scripts: several scripts in one call, with a syntax check.")
    } else if has(&[".Source", "GetEditorSource"]) && long() {
        Some("To read scripts, use get_script_source with scripts: only the lines you need of several scripts in one call, with long lines cut.")
    } else if has(&["CurrentCamera"]) && code.len() < 800 {
        Some("For a picture, use capture_screenshot with view: it shows an object or place in one call and puts the user's camera back.")
    } else {
        None
    }
}

const LONG_LINE: usize = 600;
const LONG_ANSWER: usize = 60_000;

/// get_script_source with `scripts`: parts of several scripts, short enough to read.
async fn read_scripts(bridge: &Arc<Bridge>, args: &Obj) -> Reply {
    let mut wanted = vec![];
    for (index, entry) in args["scripts"].as_array().into_iter().flatten().enumerate() {
        let entry = entry.as_object().cloned().unwrap_or_default();
        let ranges = match text(&entry, "line_range") {
            None => Some(vec![(None, None)]),
            Some(ranges) => ranges.split(',').map(parse_lines).collect(),
        };
        let Some(ranges) = ranges else { return plain(format!("scripts[{index}].line_range must look like \"10-20\" or \"10-20,50-60\"")) };
        wanted.push((text(&entry, "instancePath").unwrap_or("").to_string(), ranges));
    }
    let peer = one_peer(bridge, &Target::Role(None), text(args, "instance_id"), NO_FANOUT)?;
    let mut scripts = join_all(wanted.iter().map(|(path, ranges)| read_ranges(bridge, &peer.id, path, ranges))).await;
    let mut left = LONG_ANSWER;
    for script in &mut scripts {
        let Some(source) = text(script, "source") else { continue };
        if source.len() <= left {
            left -= source.len();
            continue;
        }
        let whole_lines = source[..source.floor_char_boundary(left)].rfind('\n').unwrap_or(0);
        let kept = source[..whole_lines].to_string();
        script.insert("source".into(), json!(kept));
        script.insert("note".into(), json!("Cut, because this answer got too long. Read the rest with another call."));
        left = 0;
    }
    if scripts.iter().all(|s| s.contains_key("error")) {
        return done(json!({ "error": "None of these scripts could be read.", "scripts": scripts }));
    }
    done(json!({ "scripts": scripts }))
}
async fn read_ranges(bridge: &Arc<Bridge>, peer: &str, path: &str, ranges: &[(Option<u64>, Option<u64>)]) -> Obj {
    let (mut out, mut parts) = (Obj::new(), vec![]);
    for (start, end) in ranges {
        let mut data = json!({ "instancePath": path });
        for (key, line) in [("startLine", start), ("endLine", end)] {
            if let Some(line) = line {
                data[key] = json!(line);
            }
        }
        let part = bridge.request("/api/get-script-source", &data, peer, crate::bridge::DEFAULT_TIMEOUT_MS, None, None, false).await;
        let part = match part.and_then(|reply| script_source(path, &reply)) {
            Ok(Outcome::Json(part)) => obj(Arc::unwrap_or_clone(part)),
            Ok(_) => Obj::new(),
            Err(error) => obj(json!({ "error": error.message() })),
        };
        if part.contains_key("error") {
            return obj(json!({ "path": path, "error": part["error"] }));
        }
        parts.push(text(&part, "source").unwrap_or("").lines().map(short_line).collect::<Vec<_>>().join("\n"));
        if out.is_empty() {
            out = pick(&part, &["path", "lineCount", "revision", "enabled", "note", "pathWarning"]);
        }
    }
    out.insert("source".into(), json!(parts.join("\n...\n")));
    out
}
fn short_line(line: &str) -> String {
    match line.char_indices().nth(LONG_LINE) {
        Some((at, _)) => format!("{}... (+{} characters)", &line[..at], line[at..].chars().count()),
        None => line.into(),
    }
}

/// What was not saved comes first in the reply, so that it is not missed.
fn failures_first(reply: Obj) -> Obj {
    let mut out = pick(&reply, &["error", "message", "partial", "failed", "warnings"]);
    out.extend(reply);
    out
}

/// edit_script_lines with `scripts`. The plugin checks all of them before it writes the first one, and marks those that fail.
fn edit_scripts(args: &Obj) -> Result<Obj, ToolError> {
    if ["instancePath", "old_string", "new_string", "line_range", "edits", "expected_revision"].iter().any(|k| args.contains_key(*k)) {
        return plain("edit_script_lines takes either scripts or one script with instancePath, not both");
    }
    let mut scripts = vec![];
    for (index, entry) in args["scripts"].as_array().into_iter().flatten().enumerate() {
        let (label, entry) = (format!("edit_script_lines scripts[{index}]"), entry.as_object().cloned().unwrap_or_default());
        let edits = entry.get("edits").and_then(Value::as_array).into_iter().flatten().enumerate().map(|(i, e)| script_edit(e.as_object().unwrap_or(&Obj::new()), &format!("{label}.edits[{i}]")).map(Value::Object)).collect::<Result<Vec<_>, _>>()?;
        let mut script = pick(&entry, &["instancePath"]);
        script.insert("edits".into(), json!(edits));
        revision(&entry, &label, &mut script)?;
        scripts.push(script);
    }
    let mut data = obj(json!({ "scripts": scripts, "dryRun": args.get("dry_run") == Some(&json!(true)) }));
    if args.get("all_or_none") == Some(&json!(true)) {
        data.insert("allOrNone".into(), json!(true));
    }
    Ok(data)
}

fn edit_lines(args: &Obj) -> Result<Obj, ToolError> {
    const TOOL: &str = "edit_script_lines";
    let edits = match args.get("edits").and_then(Value::as_array) {
        None => {
            if text(args, "old_string").is_none() || text(args, "new_string").is_none() {
                return plain(format!("Instance path, old_string, and new_string are required for {TOOL}"));
            }
            vec![script_edit(args, TOOL)?]
        }
        Some(_) if ["old_string", "new_string", "line_range"].iter().any(|k| args.contains_key(*k)) => {
            return plain(format!("{TOOL} takes either edits or old_string/new_string/line_range, not both"));
        }
        Some(edits) if edits.is_empty() => return plain(format!("{TOOL} edits must be a nonempty array")),
        Some(edits) => edits.iter().enumerate().map(|(i, e)| script_edit(e.as_object().unwrap_or(&Obj::new()), &format!("{TOOL} edits[{i}]"))).collect::<Result<_, _>>()?,
    };
    required(args, "instancePath", &format!("Instance path and old_string/new_string or edits are required for {TOOL}"))?;
    let mut data = pick(args, &["instancePath"]);
    let dry_run = args.get("dry_run") == Some(&json!(true));
    if edits.len() == 1 && !args.contains_key("expected_revision") && !dry_run {
        // The oldest shape, which a plugin that predates `edits` also understands.
        data.extend(edits.into_iter().flatten());
        return Ok(data);
    }
    data.insert("edits".into(), edits.into_iter().map(Value::Object).collect());
    revision(args, TOOL, &mut data)?;
    if dry_run {
        data.insert("dryRun".into(), json!(true));
    }
    Ok(data)
}

/// One peer answers as is. Several are keyed by role, with a summary of which ones failed.
async fn read_peers(bridge: &Arc<Bridge>, endpoint: &str, data: Obj, args: &Obj) -> Reply {
    let instance_id = text(args, "instance_id");
    let role = role_for(bridge, &choice(args, "all", |_| true), instance_id)?;
    let data = Value::Object(data);
    let ask = |id: String| {
        let data = &data;
        async move { bridge.request(endpoint, data, &id, crate::bridge::DEFAULT_TIMEOUT_MS, None, None, false).await }
    };
    let peers = match bridge.resolve(instance_id, role.as_deref())? {
        Resolved::Single(peer) => return ask(peer.id).await.map(Outcome::Json),
        Resolved::Fanout(peers) => peers,
    };
    let replies = join_all(peers.iter().map(|p| ask(p.id.clone()))).await;
    let mut by_role = Obj::new();
    let mut failures = vec![];
    for (peer, reply) in peers.iter().zip(replies) {
        let value = match reply {
            Ok(value) => {
                if let Some(error) = value.get("error").and_then(Value::as_str) {
                    failures.push(format!("{}: {}", peer.role, bounded(error)));
                }
                Arc::unwrap_or_clone(value)
            }
            Err(error) => {
                let code = error.code("request_failed");
                failures.push(format!("{}: {code}", peer.role));
                json!({ "error": code, "message": bounded(&error.message()) })
            }
        };
        by_role.insert(peer.role.clone(), value);
    }
    let mut out = Obj::new();
    if failures.len() == peers.len() {
        out.insert("error".into(), json!("all_peers_failed"));
        out.insert("message".into(), json!(bounded(&format!("Every Peer failed: {}", failures.join("; ")))));
    } else if !failures.is_empty() {
        out.insert("partial".into(), json!(true));
    }
    out.insert("summary".into(), json!({ "requested": peers.len(), "succeeded": peers.len() - failures.len(), "failed": failures.len() }));
    out.extend(by_role);
    done(out)
}

pub fn bounded(message: &str) -> String {
    message.chars().take(500).collect()
}

fn connected_instances(bridge: &Bridge) -> Reply {
    let mut choices = obj(bridge.choices());
    choices.shift_remove("count");
    let rejected: Vec<Value> = bridge
        .rejections()
        .into_iter()
        .map(|r| {
            let mut out = pick(&r, &["instanceId", "role", "placeName", "pluginVersion", "pluginVariant", "serverVersion"]);
            out.insert("rejectedAt".into(), json!(iso_time(r["rejectedAt"].as_u64().unwrap_or(0))));
            out.extend(pick(&r, &["hint"]));
            Value::Object(out)
        })
        .collect();
    if !rejected.is_empty() {
        choices.insert("rejectedInstances".into(), Value::Array(rejected));
    }
    done(choices)
}

/// Milliseconds since 1970 as 2026-12-23T17:05:09.123Z.
pub fn iso_time(ms: u64) -> String {
    let (days, ms_of_day) = ((ms / 86_400_000) as i64, ms % 86_400_000);
    // Civil date from a day count, with years that start in March.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let (day, month) = (doy - (153 * mp + 2) / 5 + 1, if mp < 10 { mp + 3 } else { mp - 9 });
    let year = yoe + era * 400 + i64::from(month <= 2);
    let (h, m, s) = (ms_of_day / 3_600_000, ms_of_day / 60_000 % 60, ms_of_day / 1000 % 60);
    format!("{year:04}-{month:02}-{day:02}T{h:02}:{m:02}:{s:02}.{:03}Z", ms % 1000)
}

// --- status and long calls ------------------------------------------------------------------------

/// A long call that may outlive its caller's patience; get_request_status collects it.
pub struct Job {
    pub id: String,
    key: Value,
    tool: String,
    action: String,
    started: u64,
    outcome: watch::Receiver<Option<(u64, Result<Value, ToolError>)>>,
}

impl Job {
    async fn wait(&self, ms: u64) -> Option<(u64, Result<Value, ToolError>)> {
        let mut outcome = self.outcome.clone();
        let _ = tokio::time::timeout(Duration::from_millis(ms), outcome.wait_for(Option::is_some)).await;
        outcome.borrow().clone()
    }
    fn pending(&self, budget: u64) -> Obj {
        obj(json!({
            "requestId": self.id, "state": "pending", "outcome": "pending", "tool": self.tool, "action": self.action,
            "elapsedMs": now_ms().saturating_sub(self.started),
            "next": format!("Still running. Call get_request_status with request_id=\"{}\" and wait_ms up to {} to collect the result. Do not repeat the {} call.", self.id, budget.min(MAX_WAIT_MS), self.tool),
        }))
    }
}

/// Ends the job when its caller cancels before the budget runs out.
struct EndJobOnDrop<'a>(&'a App, &'a str, Option<AbortHandle>);
impl Drop for EndJobOnDrop<'_> {
    fn drop(&mut self) {
        if let Some(handle) = &self.2 {
            handle.abort();
            self.0.jobs().retain(|job| job.id != self.1);
        }
    }
}

/// Runs `work`, or joins the same call if it still runs. Answers "pending" when the budget ends first.
pub async fn within_budget(app: &Arc<App>, tool: &str, action: &str, key: Value, work: impl Future<Output = Result<Value, ToolError>> + Send + 'static) -> Reply {
    let (job, handle) = {
        let mut jobs = app.jobs();
        let expired = |job: &Job| job.outcome.borrow().as_ref().is_some_and(|(at, _)| now_ms().saturating_sub(*at) > 5 * 60_000);
        jobs.retain(|job| !expired(job));
        match jobs.iter().find(|job| job.tool == tool && job.action == action && job.key == key && job.outcome.borrow().is_none()) {
            Some(running) => (running.clone(), None),
            None => {
                let (tx, outcome) = watch::channel(None);
                let job = Arc::new(Job { id: format!("{tool}-{}", uuid()), key, tool: tool.into(), action: action.into(), started: now_ms(), outcome });
                jobs.push(job.clone());
                let task = tokio::spawn(async move {
                    let result = work.await;
                    let _ = tx.send(Some((now_ms(), result)));
                });
                (job, Some(task.abort_handle()))
            }
        }
    };
    let joined = handle.is_none();
    let mut guard = EndJobOnDrop(app, &job.id, handle);
    let outcome = job.wait(app.budget_ms).await;
    guard.2 = None;
    match outcome {
        None => {
            let mut pending = job.pending(app.budget_ms);
            if joined {
                pending.insert("joinedRunningCall".into(), json!(true));
            }
            done(pending)
        }
        Some((_, result)) => {
            if !joined {
                app.jobs().retain(|other| other.id != job.id);
            }
            done(result?)
        }
    }
}

pub fn unretained(id: &str) -> Obj {
    obj(json!({
        "requestId": id, "state": "unknown", "outcome": "unknown",
        "message": "No retained operation record. It may have expired, been evicted, or belonged to an earlier server session. Do not infer that the mutation was not executed.",
    }))
}

async fn request_status(app: &Arc<App>, args: &Obj) -> Reply {
    let id = text(args, "request_id").filter(|id| valid_operation_id(id)).ok_or_else(|| ToolError::Plain("request_id must contain between 1 and 128 characters".into()))?;
    let asked = args.get("wait_ms").and_then(Value::as_f64).unwrap_or(0.0) as u64;
    let wait_ms = asked.min(app.budget_ms);
    let job = app.jobs().iter().find(|job| job.id == id).cloned();
    let capped = |mut status: Obj| {
        if asked > wait_ms {
            status.insert("waitCappedMs".into(), json!(wait_ms));
        }
        done(status)
    };
    if let Some(job) = job {
        let Some((settled, result)) = job.wait(wait_ms).await else { return capped(job.pending(app.budget_ms)) };
        let status = obj(json!({ "requestId": job.id, "state": "settled", "tool": job.tool, "action": job.action, "elapsedMs": settled.saturating_sub(job.started) }));
        return Ok(match result {
            Err(error) => {
                let mut body = crate::mcp::error_body(&error);
                body.extend(status);
                body.insert("outcome".into(), json!("error"));
                Outcome::Failed(Value::Object(body))
            }
            Ok(result) => {
                let failed = crate::mcp::reports_failure(&result);
                let mut body = status;
                body.insert("outcome".into(), json!("result"));
                body.insert("result".into(), result);
                if failed { Outcome::Failed(Value::Object(body)) } else { Outcome::Json(Arc::new(Value::Object(body))) }
            }
        });
    }
    if crate::generate::knows(app, id) {
        return capped(crate::generate::status(app, id, wait_ms).await?);
    }
    capped(app.bridge.wait_status(id, wait_ms).await.map_or_else(|| unretained(id), obj))
}

// --- eval -----------------------------------------------------------------------------------------

const EVAL: &str = "/api/eval-runtime";

async fn eval_runtime(app: &Arc<App>, tool: &str, args: &Obj) -> Reply {
    let bridge = &app.bridge;
    let instance_id = text(args, "instance_id");
    let operation_id = text(args, "operation_id");
    let code = text(args, "code").filter(|c| !c.is_empty());
    let condition = text(args, "wait_until");
    if code.is_none() && condition.is_none() {
        return plain(format!("{tool} requires code or wait_until"));
    }
    let target = if tool == "eval_server_runtime" {
        Target::Role(Some("server"))
    } else {
        if let Some(other) = text(args, "target").filter(|t| !t.is_empty() && !t.starts_with("client-")) {
            return plain(format!("{tool} requires target=client-N (got: {other})"));
        }
        choice(args, "client-1", is_client)
    };
    let seconds = args.get("timeout_s").and_then(Value::as_f64);
    let requested_ms = seconds.map(|s| (s * 1000.0).ceil() as u64);
    if let Some(condition) = condition {
        if condition.trim().is_empty() {
            return plain(format!("{tool} wait_until must be a non-empty Luau expression or code block"));
        }
        let wait = Wait {
            app: app.clone(),
            target,
            instance_id: instance_id.map(str::to_string),
            code: code.map(str::to_string),
            operation_id: operation_id.map(str::to_string),
            condition: condition.into(),
            timeout_s: seconds.unwrap_or(20.0),
            timeout_ms: requested_ms.unwrap_or(20_000),
            poll_ms: args.get("poll_ms").and_then(Value::as_f64).map_or(250, |n| n as u64),
        };
        let key = json!([instance_id, args.get("target"), code, condition, wait.timeout_ms, wait.poll_ms, operation_id]);
        return within_budget(app, tool, "wait_until", key, wait.run()).await;
    }

    let data = json!({ "code": code });
    let peer = one_peer(bridge, &target, instance_id, NO_FANOUT)?;
    let Some(long_ms) = requested_ms.filter(|ms| *ms > app.budget_ms) else {
        return bridge.request(EVAL, &data, &peer.id, requested_ms.unwrap_or(crate::bridge::DEFAULT_TIMEOUT_MS), operation_id, None, false).await.map(Outcome::Json);
    };
    // Only the wait ends at the budget; the eval keeps running in Studio.
    let id = bridge.submit(EVAL, &data, &peer.id, long_ms, operation_id, None)?;
    let Some(status) = bridge.wait_status(&id, app.budget_ms).await else { return done(unretained(&id)) };
    if status["state"] != "pending" {
        return bridge.replay(&id).map(Outcome::Json);
    }
    let mut status = obj(status);
    status.insert("tool".into(), json!(tool));
    status.insert("action".into(), json!("code"));
    status.insert("next".into(), json!(format!("Call get_request_status with request_id=\"{id}\" and wait_ms up to {} to collect the response. Do not repeat the eval.", app.budget_ms)));
    done(status)
}

struct Wait {
    app: Arc<App>,
    target: Target,
    instance_id: Option<String>,
    code: Option<String>,
    operation_id: Option<String>,
    condition: String,
    timeout_s: f64,
    timeout_ms: u64,
    poll_ms: u64,
}

const MAX_PROBES: u64 = 120;
const WAIT_YIELD_ERROR: &str = "wait_until must not yield";

/// Runs the condition in a coroutine and answers "T" or "F" followed by the value as text.
/// The condition stays on line 1 so Luau error lines match the caller's text.
fn wait_probe(condition: &str, block: bool) -> String {
    let body = if block { condition.to_string() } else { format!("return ({condition}\n)") };
    format!(
        r#"local __mcp_thread = coroutine.create(function() {body}
end)
local __mcp_ok, __mcp_value = coroutine.resume(__mcp_thread)
if coroutine.status(__mcp_thread) ~= "dead" then
	task.cancel(__mcp_thread)
	error("{WAIT_YIELD_ERROR}: it called something that waits, such as WaitForChild, task.wait, or a remote call. Use FindFirstChild or read the state directly.", 0)
end
if not __mcp_ok then
	error(__mcp_value, 0)
end
local __mcp_shown
if type(__mcp_value) == "table" then
	local ok, encoded = pcall(function() return game:GetService("HttpService"):JSONEncode(__mcp_value) end)
	__mcp_shown = if ok then encoded else tostring(__mcp_value)
else
	__mcp_shown = tostring(__mcp_value)
end
return (if __mcp_value then "T" else "F") .. __mcp_shown"#
    )
}

fn has_word(text: &str, word: &str) -> bool {
    let edge = |c: Option<char>| c.is_none_or(|c| !c.is_ascii_alphanumeric() && c != '_');
    text.match_indices(word).any(|(at, _)| edge(text[..at].chars().next_back()) && edge(text[at + word.len()..].chars().next()))
}

/// Whether the probe failed to load, as opposed to failing while it ran.
fn load_failure(response: &Value) -> bool {
    if response["ok"] == true || response.get("output").is_some() {
        return false;
    }
    let error = response["error"].as_str().unwrap_or("");
    if response["bridge"] == "ok" && response["ok"] == false {
        return !error.starts_with("ModuleScript Source set failed") && !error.starts_with("Eval bridge returned invalid result");
    }
    // Replies without the plugin's eval shape: look for Luau's `<chunk>:<line>: <parse error>`.
    const PARSE: [&str; 8] = ["Expected", "Incomplete statement", "Malformed", "Unfinished", "Cannot use '...' outside of a vararg function", "String literal contains malformed escape sequence", "Attribute name is missing", "Requested module experienced an error while loading"];
    error.contains(PARSE[7])
        || error.match_indices(": ").any(|(at, _)| {
            let line = error[..at].trim_end_matches(|c: char| c.is_ascii_digit());
            line.len() < at && line.ends_with(':') && PARSE[..7].iter().any(|p| error[at + 2..].starts_with(p))
        })
}

impl Wait {
    /// Sends one eval. `None` when the wait's time is already up.
    async fn send(&self, code: &str, limit_ms: u64, deadline: u64, role: &mut Option<String>, probe: bool) -> Result<Option<Arc<Value>>, ToolError> {
        let bridge = &self.app.bridge;
        let peer = one_peer(bridge, &self.target, self.instance_id.as_deref(), NO_FANOUT)?;
        let remaining = deadline.saturating_sub(now_ms());
        if remaining == 0 {
            return Ok(None);
        }
        *role = Some(peer.role);
        // Only the caller's own code carries the operation id; probes repeat.
        let operation_id = self.operation_id.as_deref().filter(|_| !probe);
        bridge.request(EVAL, &json!({ "code": code }), &peer.id, limit_ms.min(remaining), operation_id, None, probe).await.map(Some)
    }

    async fn run(self) -> Result<Value, ToolError> {
        let started = now_ms();
        let deadline = started + self.timeout_ms;
        let finish = |mut body: Obj, satisfied: bool, polls: u64, value: Option<String>, error: Option<String>| {
            body.insert("satisfied".into(), json!(satisfied));
            body.extend(value.map(|v| ("value".into(), json!(v))));
            body.insert("polls".into(), json!(polls));
            body.extend(error.map(|e| ("error".into(), json!(e))));
            body.insert("elapsed_ms".into(), json!(now_ms().saturating_sub(started)));
            Ok(Value::Object(body))
        };
        let mut role = None;
        let mut base = Obj::new();
        if let Some(code) = &self.code {
            let Some(response) = self.send(code, self.timeout_ms, deadline, &mut role, false).await? else {
                return finish(base, false, 0, None, Some("timeout_s expired before code could be sent.".into()));
            };
            if response["ok"] != true {
                let error = format!("code failed, so wait_until was not polled: {}", shown(response.get("error"), "unknown error"));
                return finish(obj(Arc::unwrap_or_clone(response)), false, 0, None, Some(error));
            }
            base.extend(response.get("result").map(|r| ("code_result".into(), r.clone())));
            base.extend(response.get("output").map(|o| ("code_output".into(), o.clone())));
        }
        let interval = self.poll_ms.max(self.timeout_ms.div_ceil(MAX_PROBES));
        let mut block = false;
        let mut probe = wait_probe(&self.condition, block);
        let (mut polls, mut value, mut last_error) = (0, None, None);
        while now_ms() < deadline {
            polls += 1;
            match self.send(&probe, 10_000, deadline, &mut role, true).await {
                Ok(None) => {
                    polls -= 1;
                    break;
                }
                Ok(Some(response)) => {
                    let reply = response["result"].as_str().filter(|r| response["ok"] == true && r.starts_with(['T', 'F']));
                    if let Some(reply) = reply {
                        value = Some(reply[1..].to_string());
                        last_error = None;
                        if reply.starts_with('T') {
                            return finish(base, true, polls, value, None);
                        }
                    } else {
                        let error = shown(response.get("error"), &format!("unexpected eval reply: {response}"));
                        if error == "eval_*_runtime requires a running playtest." {
                            return finish(base, false, polls, None, Some(format!("The playtest stopped while waiting: {error}")));
                        }
                        if load_failure(&response) {
                            // Text that only loads as a block is one, so use that form from here on.
                            if !block && has_word(&self.condition, "return") {
                                block = true;
                                probe = wait_probe(&self.condition, block);
                                continue;
                            }
                            return finish(base, false, polls, None, Some(format!("wait_until does not compile: {error}")));
                        }
                        if error.contains(WAIT_YIELD_ERROR) {
                            return finish(base, false, polls, value, Some(error));
                        }
                        last_error = Some(error);
                    }
                }
                // A peer that was reached before and is gone now left during the wait.
                Err(error @ ToolError::Routing { .. }) => {
                    let Some(role) = role else { return Err(error) };
                    return finish(base, false, polls, value, Some(format!("The {role} peer is gone, so wait_until cannot finish: {}", error.message())));
                }
                Err(error) => last_error = Some(error.message()),
            }
            if polls >= MAX_PROBES || now_ms() + interval >= deadline {
                break;
            }
            tokio::time::sleep(Duration::from_millis(interval)).await;
        }
        base.extend(last_error.map(|e| ("lastError".into(), json!(e))));
        finish(base, false, polls, value, Some(format!("wait_until timed out after {}s: the condition never became truthy.", self.timeout_s)))
    }
}

// --- runtime logs ---------------------------------------------------------------------------------

/// Decodes `{ version: 1, instanceId, peers: { peerId: nextSince } }`.
fn decode_cursor(cursor: Option<&str>, instance: &str) -> Result<Obj, ToolError> {
    let Some(cursor) = cursor else { return Ok(Obj::new()) };
    let invalid = || ToolError::Plain(format!("get_runtime_logs received an invalid cursor for Instance \"{instance}\"."));
    let bytes = URL_SAFE_NO_PAD.decode(cursor.trim_end_matches('=')).map_err(|_| invalid())?;
    let Ok(Value::Object(payload)) = serde_json::from_slice(&bytes) else { return Err(invalid()) };
    match payload.get("peers") {
        Some(Value::Object(peers)) if payload.get("version") == Some(&json!(1)) && payload.get("instanceId") == Some(&json!(instance)) => {
            if peers.values().any(|since| since.as_u64().is_none()) { Err(invalid()) } else { Ok(peers.clone()) }
        }
        _ => plain(format!("get_runtime_logs cursor does not belong to Instance \"{instance}\".")),
    }
}

async fn instance_logs(bridge: &Arc<Bridge>, instance: &str, cursor: Option<&str>, args: &Obj) -> Result<Obj, ToolError> {
    let mut peers: Vec<Peer> = bridge.peers().into_iter().filter(|p| p.instance == instance).collect();
    peers.sort_by(|a, b| (role_order(&a.role), &a.id).cmp(&(role_order(&b.role), &b.id)));
    let prior = decode_cursor(cursor, instance)?;
    let reads = join_all(peers.iter().map(|peer| {
        let mut data = pick(args, &["tail", "filter"]);
        data.extend(prior.get(&peer.id).map(|since| ("since".into(), since.clone())));
        async move { bridge.request("/api/get-runtime-logs", &Value::Object(data), &peer.id, 5_000, None, None, true).await }
    }))
    .await;

    let mut next = std::collections::BTreeMap::new();
    let (mut entries, mut dropped, mut errors) = (vec![], 0.0, vec![]);
    for (peer, read) in peers.iter().zip(reads) {
        next.extend(prior.get(&peer.id).map(|since| (peer.id.clone(), since.clone())));
        let failure = match &read {
            Err(error) => Some(error.message()),
            Ok(response) => match (response["error"].as_str(), response["message"].as_str().filter(|m| !m.is_empty())) {
                (Some(error), Some(message)) => Some(format!("{error}: {message}")),
                (Some(error), None) => Some(error.into()),
                (None, _) if response["entries"].is_array() && response["totalDropped"].is_number() && response["nextSince"].is_number() => None,
                (None, _) => Some("Studio returned an invalid runtime log response.".into()),
            },
        };
        if let Some(error) = failure {
            errors.push(json!({ "peerId": peer.id, "role": peer.role, "error": error }));
            continue;
        }
        let mut response = obj(Arc::unwrap_or_clone(read?));
        dropped += response["totalDropped"].as_f64().unwrap_or(0.0);
        next.insert(peer.id.clone(), response["nextSince"].take());
        if let Value::Array(rows) = response["entries"].take() {
            entries.extend(rows);
        }
    }
    let payload = json!({ "version": 1, "instanceId": instance, "peers": next });
    let mut out = obj(json!({ "instanceId": instance }));
    if peers.is_empty() || errors.len() == peers.len() {
        out.insert("error".into(), json!(if peers.is_empty() { "No connected Peer exists for this Instance." } else { "Every connected Peer failed to read its runtime log buffer." }));
        out.insert("nextCursor".into(), json!(URL_SAFE_NO_PAD.encode(payload.to_string())));
        out.insert("peerErrors".into(), Value::Array(errors));
        return Ok(out);
    }
    // A stable sort keeps each peer's order for equal timestamps.
    let time = |entry: &Value| entry.get("ts").and_then(Value::as_f64).unwrap_or(0.0);
    entries.sort_by(|a, b| time(a).total_cmp(&time(b)));
    if let Some(tail) = args.get("tail").and_then(Value::as_f64) {
        entries.drain(..entries.len().saturating_sub(tail as usize));
    }
    for entry in entries.iter_mut().filter_map(Value::as_object_mut) {
        entry.shift_remove("seq");
    }
    out.insert("entries".into(), Value::Array(entries));
    out.insert("totalDropped".into(), if dropped.fract() == 0.0 { json!(dropped as i64) } else { json!(dropped) });
    out.insert("nextCursor".into(), json!(URL_SAFE_NO_PAD.encode(payload.to_string())));
    if !errors.is_empty() {
        out.insert("peerErrors".into(), Value::Array(errors));
    }
    Ok(out)
}

async fn runtime_logs(bridge: &Arc<Bridge>, args: &Obj) -> Reply {
    let (instance_id, group_id) = (text(args, "instance_id"), text(args, "multiplayer_group_id"));
    let cursors = args.get("cursor_by_instance");
    if instance_id.is_some() && group_id.is_some() {
        return plain("get_runtime_logs accepts only one of instance_id or multiplayer_group_id.");
    }
    if args.contains_key("cursor") && cursors.is_some() {
        return plain("get_runtime_logs accepts only one of cursor or cursor_by_instance.");
    }
    if args.get("tail").and_then(Value::as_f64).is_some_and(|t| t < 0.0 || t.fract() != 0.0) {
        return plain("get_runtime_logs tail must be a non-negative integer.");
    }
    let unknown = |message: String| Err(bridge.routing("unrecognized_instance_id", message));
    let mut groups = bridge.groups();
    let (group, instance) = if let Some(id) = group_id {
        match groups.iter().position(|g| g.id == id) {
            Some(at) => (Some(groups.swap_remove(at)), None),
            None => return unknown(format!("multiplayer_group_id \"{id}\" is not connected.")),
        }
    } else if let Some(id) = instance_id {
        match bridge.resolve_instance(id) {
            Some(instance) => (None, Some(instance)),
            None => return unknown(format!("instance_id \"{id}\" is not connected. Pass a connected top-level or grouped role-suffixed Instance ID.")),
        }
    } else {
        let mut alone: Vec<String> = bridge.peers().into_iter().map(|p| p.instance).filter(|i| !groups.iter().any(|g| g.instances.contains(i))).collect();
        alone.sort();
        alone.dedup();
        match (groups.len(), alone.len()) {
            (0, 0) => return unknown("No Studio plugin is connected.".into()),
            (1, 0) => (groups.pop(), None),
            (0, 1) => (None, alone.pop()),
            _ => return Err(bridge.routing("multiple_instances_connected", "Multiple Studio process scopes are connected. Pass instance_id or multiplayer_group_id.")),
        }
    };
    if let Some(group) = group {
        if args.contains_key("cursor") {
            return plain("Use cursor_by_instance when reading a multiplayer group.");
        }
        let connected = bridge.peers();
        let ids: Vec<&String> = group.instances.iter().filter(|i| connected.iter().any(|p| p.instance == **i)).collect();
        let reads = join_all(ids.iter().map(|id| instance_logs(bridge, id, cursors.and_then(|c| c.get(id.as_str())).and_then(Value::as_str), args))).await;
        let instances = reads.into_iter().collect::<Result<Vec<_>, _>>()?;
        let next: Obj = instances.iter().map(|i| (i["instanceId"].as_str().unwrap_or("").to_string(), i["nextCursor"].clone())).collect();
        return done(json!({ "multiplayerGroupId": group.id, "instances": instances, "nextCursorByInstance": next }));
    }
    if cursors.is_some() {
        return plain("Use cursor when reading one Instance.");
    }
    let instance = instance.unwrap_or_default();
    let result = instance_logs(bridge, &instance, text(args, "cursor"), args).await?;
    match result.get("error").and_then(Value::as_str) {
        Some(error) => plain(format!("get_runtime_logs failed for Instance \"{instance}\": {error}")),
        None => done(result),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_ranges() {
        assert_eq!(parse_lines(" 42 "), Some((Some(42), Some(42))));
        assert_eq!(parse_lines("10:20"), Some((Some(10), Some(20))));
        assert_eq!(parse_lines("10-"), Some((Some(10), None)));
        assert_eq!(parse_lines("-20"), Some((None, Some(20))));
        for bad in ["", "-", "0", "0-3", "5-2", "1-2-3", "x", "+4"] {
            assert_eq!(parse_lines(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn dates() {
        assert_eq!(iso_time(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(iso_time(951_782_400_123), "2000-02-29T00:00:00.123Z");
        assert_eq!(iso_time(1_798_028_158_901), "2026-12-23T12:15:58.901Z");
    }

    #[test]
    fn probe_failures() {
        assert!(has_word("if x then return y end", "return") && !has_word("returned", "return"));
        assert!(load_failure(&json!({ "ok": false, "bridge": "ok", "error": "anything" })));
        assert!(load_failure(&json!({ "error": "Script:12: Expected 'end'" })));
        assert!(!load_failure(&json!({ "error": "Script:12: attempt to index nil" })));
        assert!(!load_failure(&json!({ "ok": false, "bridge": "ok", "output": [], "error": "x:1: Expected" })));
    }
}
