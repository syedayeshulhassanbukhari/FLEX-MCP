//! solo_playtest and multiplayer_playtest: start, wait until every peer runs code, and stop.

use crate::App;
use crate::bridge::{Bridge, DEFAULT_TIMEOUT_MS, Obj, Peer, ToolError, is_client, is_runtime, now_ms, obj, plain, role_order};
use crate::processes::{self, Exact, Listing};
use crate::tools::{NO_FANOUT, Reply, Target, ask_role, choice, client_roles, done, instance_only, one_peer, one_role, role_for, roles, shown, text, within_budget};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;

const STATE: &str = "/api/multiplayer-test-state";
const POLL: Duration = Duration::from_millis(250);
const READY_TIMEOUT_S: f64 = 90.0;
/// Matches the plugin: ten missed heartbeats.
const CLIENT_STALE_MS: f64 = 10_000.0;
/// How long `end` lets test windows exit on their own before it closes them.
const EXIT_GRACE_MS: u64 = 5_000;

fn number(args: &Obj, key: &str) -> Option<f64> {
    args.get(key).and_then(Value::as_f64)
}
fn ms(seconds: f64) -> u64 {
    (seconds * 1000.0) as u64
}
fn set(out: &mut Obj, fields: Value) {
    out.extend(obj(fields));
}
/// Inserts the value, or removes the key when there is none.
fn put(out: &mut Obj, key: &str, value: Option<Value>) {
    match value {
        Some(value) => drop(out.insert(key.into(), value)),
        None => drop(out.shift_remove(key)),
    }
}
/// The field unless it is missing or null.
fn or(body: &Obj, key: &str, fallback: &str) -> Value {
    body.get(key).filter(|v| !v.is_null()).cloned().unwrap_or_else(|| json!(fallback))
}
fn succeeded(body: &Obj) -> bool {
    body.get("success") == Some(&json!(true))
}

fn runtime_peers(bridge: &Bridge, instance: &str) -> Vec<Peer> {
    bridge.scope(instance).into_iter().filter(|p| is_runtime(&p.role)).collect()
}
fn runtime_roles(bridge: &Bridge, instance: &str) -> Vec<String> {
    runtime_peers(bridge, instance).into_iter().map(|p| p.role).collect()
}
fn group_of(bridge: &Bridge, instance: &str) -> Option<crate::bridge::Group> {
    bridge.groups().into_iter().find(|g| g.instances.iter().any(|i| i == instance))
}

/// How a wait for peers ended.
struct Waited {
    ok: bool,
    roles: Vec<String>,
    timed_out: bool,
}

/// Waits until `ready` accepts the connected roles.
async fn wait_roles(bridge: &Bridge, instance: &str, timeout_s: f64, ready: impl Fn(&[String]) -> bool) -> Waited {
    let deadline = now_ms() + ms(timeout_s);
    while now_ms() < deadline {
        let roles = roles(bridge, instance);
        if ready(&roles) {
            return Waited { ok: true, roles, timed_out: false };
        }
        tokio::time::sleep(POLL).await;
    }
    Waited { ok: false, roles: roles(bridge, instance), timed_out: true }
}
fn no_runtime(roles: &[String]) -> bool {
    !roles.iter().any(|r| is_runtime(r))
}

/// Why Studio refused to start a test, with its own words kept.
fn start_failure(studio_error: &str, subject: &str) -> Value {
    // Studio says this for a real test, and also when it is stuck after an earlier one.
    if studio_error.to_lowercase().contains("previous one is still in progress") {
        return json!({
            "error": "studio_test_in_progress",
            "message": format!("Studio refused to start the {subject} because it still considers a previous test in progress."),
            "studioError": studio_error,
            "recoveryHint": "If a test is still starting or running, end it first (solo_playtest stop or multiplayer_playtest end). If none is running, Studio is stuck in this state and stop/end cannot clear it: reopen the place (or restart Studio), then start the test again.",
        });
    }
    json!({ "error": "studio_start_failed", "message": format!("Studio refused to start the {subject}: {studio_error}"), "studioError": studio_error })
}

// --- readiness ------------------------------------------------------------------------------------

struct Readiness {
    ready: bool,
    targets: Value,
    not_ready: Value,
    /// Roles that left. They do not come back, so the wait ended early.
    disconnected: Vec<String>,
}

/// A connected peer can still be loading. This runs a trivial eval on each until it answers.
async fn wait_eval(bridge: &Arc<Bridge>, instance: &str, deadline: u64) -> Readiness {
    let mut pending: Vec<(String, String)> = vec![];
    for role in runtime_roles(bridge, instance) {
        if !pending.iter().any(|(r, _)| *r == role) {
            pending.push((role, "not probed".into()));
        }
    }
    let mut disconnected = vec![];
    let mut first = true;
    'probing: while !pending.is_empty() {
        for role in pending.iter().map(|(role, _)| role.clone()).collect::<Vec<_>>() {
            let present = runtime_roles(bridge, instance);
            for (gone, why) in pending.iter_mut().filter(|(r, _)| !present.contains(r)) {
                *why = "disconnected before answering an eval".into();
                disconnected.push(gone.clone());
            }
            // Every peer gets one probe of at least a second, even when it connected just before the deadline.
            let left = deadline.saturating_sub(now_ms());
            if !disconnected.is_empty() || (!first && left == 0) {
                break 'probing;
            }
            let limit = if first { left.clamp(1_000, 5_000) } else { left.min(5_000) };
            let failure = match ask_role(bridge, "/api/eval-runtime", json!({ "code": "return true" }), instance, &role, limit).await {
                Ok(reply) if reply["ok"] == true => None,
                Ok(reply) => Some(shown(reply.get("error"), "eval did not succeed")),
                Err(error) => Some(error.message()),
            };
            match failure {
                None => pending.retain(|(r, _)| *r != role),
                Some(failure) => pending.iter_mut().filter(|(r, _)| *r == role).for_each(|(_, why)| *why = failure.clone()),
            }
        }
        first = false;
        if pending.is_empty() || now_ms() >= deadline {
            break;
        }
        tokio::time::sleep(POLL).await;
    }
    // Solo peers share the edit window's instance id; grouped peers also answer to an id of their own.
    let grouped = group_of(bridge, instance).is_some();
    let mut peers = runtime_peers(bridge, instance);
    peers.retain(|p| !pending.iter().any(|(role, _)| *role == p.role));
    peers.sort_by_key(|p| role_order(&p.role));
    let targets = peers.iter().map(|p| {
        let id = if grouped { format!("{}-{}", p.instance, p.role) } else { p.instance.clone() };
        json!({ "role": p.role, "instance_id": id, "target": p.role })
    });
    Readiness {
        ready: pending.is_empty(),
        targets: targets.collect(),
        not_ready: pending.into_iter().map(|(role, error)| json!({ "role": role, "error": error })).collect(),
        disconnected,
    }
}

/// The playtest keeps running so it can be inspected; a new start is refused until it stops.
fn eval_failure(readiness: &Readiness, running: bool, stop: &str) -> Obj {
    let mut out = obj(json!({ "running": running }));
    let gone = readiness.disconnected.join(", ");
    if !gone.is_empty() {
        out.insert("disconnected".into(), json!(readiness.disconnected));
    }
    if running {
        out.insert("recoveryHint".into(), json!(if gone.is_empty() {
            format!("The playtest is still running; retry eval on the notReady peers, or {stop} the playtest before starting again.")
        } else {
            format!("The playtest is still running without {gone}; {stop} the playtest and start again to get every peer back.")
        }));
    }
    out
}

// --- solo -----------------------------------------------------------------------------------------

pub async fn solo(app: &Arc<App>, args: &Obj) -> Reply {
    const TOOL: &str = "solo_playtest";
    let bridge = app.bridge.clone();
    let instance_id = text(args, "instance_id").map(str::to_string);
    let timeout = number(args, "timeout");
    match text(args, "action") {
        Some("status") => {
            let roles = roles(&bridge, &instance_only(&bridge, instance_id.as_deref())?);
            done(json!({ "success": true, "action": "status", "running": !no_runtime(&roles), "roles": roles }))
        }
        Some("start") => {
            let mode = text(args, "mode").unwrap_or("play").to_string();
            if mode != "play" && mode != "run" {
                return plain("solo_playtest mode must be play or run (default play)");
            }
            let ready_s = number(args, "ready_timeout_s").or(timeout);
            let key = json!([instance_id, mode, ready_s]);
            within_budget(app, TOOL, "start", key, async move {
                let mut body = start_solo(&bridge, &mode, instance_id.as_deref(), ready_s.unwrap_or(READY_TIMEOUT_S)).await?;
                let started = succeeded(&body);
                if started && body.get("runtimeReady") != Some(&json!(false)) {
                    let mut out = obj(json!({ "success": true, "action": "start", "mode": mode, "message": "Playtest started; every runtime peer answered an eval." }));
                    out.extend(crate::tools::pick(&body, &["roles", "targets", "elapsedMs"]));
                    return Ok(out.into());
                }
                let message = match body.get("disconnected").and_then(Value::as_array) {
                    _ if !started => or(&body, "message", "Playtest did not start."),
                    Some(gone) => json!(format!("Playtest started, but {} disconnected before answering an eval.", gone.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", "))),
                    None => json!("Playtest did not become ready before ready_timeout_s."),
                };
                let error = or(&body, "error", "start_failed");
                set(&mut body, json!({ "success": false, "action": "start", "mode": mode, "error": error, "message": message }));
                Ok(body.into())
            })
            .await
        }
        Some("stop") => {
            within_budget(app, TOOL, "stop", json!([instance_id, timeout]), async move {
                let mut body = stop_solo(&bridge, instance_id.as_deref(), timeout.unwrap_or(15.0)).await?;
                if succeeded(&body) && body.get("runtimeStopped") != Some(&json!(false)) {
                    return Ok(json!({ "success": true, "action": "stop", "message": "Playtest stopped." }));
                }
                let (error, message) = (or(&body, "error", "stop_failed"), or(&body, "message", "Playtest did not stop."));
                set(&mut body, json!({ "success": false, "action": "stop", "error": error, "message": message }));
                Ok(body.into())
            })
            .await
        }
        _ => plain("solo_playtest requires action=start|stop|status"),
    }
}

async fn start_solo(bridge: &Arc<Bridge>, mode: &str, instance_id: Option<&str>, ready_s: f64) -> Result<Obj, ToolError> {
    let started = now_ms();
    let edit = one_peer(bridge, &Target::Role(None), instance_id, NO_FANOUT)?;
    let instance = edit.instance.as_str();
    let running = runtime_roles(bridge, instance);
    if !running.is_empty() {
        return Ok(obj(json!({
            "success": false, "error": "Playtest already running.",
            "message": "A playtest is already running for this Studio process scope. Stop the current playtest before starting another.",
            "runtimeReady": true, "timedOut": false, "roles": roles(bridge, instance), "runtimeRoles": running,
        })));
    }
    let mut body = obj(Arc::unwrap_or_clone(bridge.request("/api/start-playtest", &json!({ "mode": mode }), &edit.id, DEFAULT_TIMEOUT_MS, None, None, false).await?));
    if !succeeded(&body) {
        return Ok(body);
    }
    let required: &[&str] = if mode == "play" { &["server", "client-1"] } else { &["server"] };
    let deadline = started + ms(ready_s);
    let wait_deadline = now_ms() + ms(ready_s);
    let test_id = body.get("testId").filter(|id| id.is_string()).cloned();
    let mut wait = Waited { ok: false, roles: vec![], timed_out: true };
    while now_ms() < wait_deadline {
        let peers = bridge.scope(instance);
        // Peers of an earlier playtest can linger, so only ones that connected after this start count.
        if required.iter().all(|role| peers.iter().any(|p| p.role == *role && p.connected_at >= started)) {
            wait = Waited { ok: true, roles: peers.into_iter().map(|p| p.role).collect(), timed_out: false };
            break;
        }
        if let Some(test_id) = &test_id
            && let Some(error) = solo_start_error(bridge, &edit.id, test_id, wait_deadline).await
        {
            set(&mut body, start_failure(&error, "playtest"));
            set(&mut body, json!({ "success": false, "runtimeReady": false, "timedOut": false, "roles": roles(bridge, instance), "elapsedMs": now_ms() - started }));
            return Ok(body);
        }
        tokio::time::sleep(POLL).await;
    }
    if !wait.ok {
        wait.roles = roles(bridge, instance);
    }
    set(&mut body, json!({ "runtimeReady": false, "timedOut": wait.timed_out, "roles": wait.roles }));
    if wait.ok {
        let readiness = wait_eval(bridge, instance, deadline).await;
        // Peers can leave during that wait, so report the roles as they are now.
        set(&mut body, json!({ "runtimeReady": readiness.ready, "roles": roles(bridge, instance), "targets": readiness.targets }));
        if !readiness.ready {
            set(&mut body, json!({ "timedOut": readiness.disconnected.is_empty(), "notReady": readiness.not_ready }));
            body.extend(eval_failure(&readiness, !runtime_roles(bridge, instance).is_empty(), "stop"));
        }
    }
    set(&mut body, json!({ "elapsedMs": now_ms() - started }));
    Ok(body)
}

/// Studio's error when the edit plugin's start call for this test failed.
async fn solo_start_error(bridge: &Arc<Bridge>, edit: &str, test_id: &Value, deadline: u64) -> Option<String> {
    let limit = deadline.saturating_sub(now_ms()).clamp(1, 1_000);
    // The edit window may be too busy to answer while it starts the test.
    let state = bridge.request(STATE, &json!({}), edit, limit, None, None, false).await.ok()?;
    let solo = &state["soloSession"];
    (solo["testId"] == *test_id && solo["phase"] == "failed").then(|| solo["error"].as_str().unwrap_or("unknown error").to_string())
}

async fn stop_solo(bridge: &Arc<Bridge>, instance_id: Option<&str>, timeout_s: f64) -> Result<Obj, ToolError> {
    let instance = one_role(bridge, "edit", instance_id)?.instance;
    let mut request_error = None;
    let mut body = match ask_role(bridge, "/api/stop-playtest", json!({}), &instance, "edit", DEFAULT_TIMEOUT_MS).await {
        Ok(reply) => obj(Arc::unwrap_or_clone(reply)),
        Err(error) => {
            request_error = Some(json!(error.message()));
            obj(json!({ "success": false, "error": "Edit stop request failed.", "detail": error.message() }))
        }
    };
    let accepted = succeeded(&body);
    let wait = if accepted {
        wait_roles(bridge, &instance, timeout_s, no_runtime).await
    } else if !runtime_roles(bridge, &instance).is_empty() {
        Waited { ok: false, roles: roles(bridge, &instance), timed_out: body.get("timedOut") == Some(&json!(true)) }
    } else {
        return Ok(body);
    };
    let signalled = body.get("stopSignalAccepted") == Some(&json!(true));
    let message = match text(&body, "message").filter(|_| signalled) {
        Some(message) => message.to_string(),
        None if accepted && wait.timed_out => "Stop signal was accepted, but runtime peers did not disconnect before timeout.".into(),
        None if accepted => "Stop signal was accepted, but runtime peers are still connected.".into(),
        None => "Edit stop request failed, and runtime peers are still connected.".into(),
    };
    let left: Vec<&String> = wait.roles.iter().filter(|r| is_runtime(r)).collect();
    set(&mut body, json!({ "runtimeStopped": wait.ok, "timedOut": wait.timed_out, "roles": wait.roles }));
    if !wait.ok {
        set(&mut body, json!({
            "success": false, "error": "Playtest teardown did not complete.", "message": message, "stopSignalAccepted": accepted || signalled, "runtimeRoles": left,
            "possibleCause": "A game shutdown hook such as BindToClose may be blocking Studio teardown. No runtime hard-stop or synthetic keyboard fallback was attempted.",
        }));
        put(&mut body, "stopRequestError", request_error);
    }
    Ok(body)
}

// --- multiplayer: state ---------------------------------------------------------------------------

/// A client the server plugin still speaks for.
struct Brokered {
    id: String,
    role: Option<String>,
    present: bool,
    heartbeat_age_ms: f64,
}

/// `None` from a plugin that does not report its clients.
fn brokered(server_state: &Value) -> Option<Vec<Brokered>> {
    let clients = server_state.get("clients")?.as_array()?;
    Some(clients.iter().filter_map(|c| Some(Brokered {
        id: c["peerId"].as_str()?.into(),
        role: c["role"].as_str().map(str::to_string),
        present: c["playerPresent"] != false,
        heartbeat_age_ms: c["heartbeatAgeMs"].as_f64().unwrap_or(0.0),
    })).collect())
}

/// Forgets clients whose player has left the server, because their own goodbye can be late or lost.
/// Clients that connected after the server was asked may be missing from its answer, so they stay.
fn drop_departed(bridge: &Bridge, instance: &str, server_state: &Value, asked: u64) -> Vec<String> {
    let peers = bridge.scope(instance);
    let (Some(clients), Some(server)) = (brokered(server_state), peers.iter().find(|p| p.role == "server")) else { return vec![] };
    let gone = peers.iter().filter(|p| {
        is_client(&p.role) && p.transport == server.transport && p.instance != server.instance && p.connected_at < asked && !clients.iter().any(|c| c.present && c.id == p.id)
    });
    gone.map(|p| {
        bridge.unregister_instance(&p.instance);
        p.id.clone()
    }).collect()
}

/// After a failed leave request: whether the client's player had already left. If so, the client is forgotten.
async fn already_left(bridge: &Arc<Bridge>, scope: &str, client: &str) -> bool {
    let peers = bridge.scope(scope);
    let Some(peer) = peers.iter().find(|p| p.id == client) else { return true };
    let Some(server) = peers.iter().find(|p| p.role == "server") else { return false };
    if server.instance == peer.instance || server.transport != peer.transport {
        return false;
    }
    let Ok(state) = bridge.request(STATE, &json!({}), &server.id, 5_000, None, None, false).await else { return false };
    let left = brokered(&state).is_some_and(|clients| !clients.iter().any(|c| c.present && c.id == client));
    if left {
        bridge.unregister_instance(&peer.instance);
    }
    left
}

struct State {
    phase: String,
    group: Option<String>,
    roles: Vec<String>,
    player_count: Option<Value>,
    error: Option<String>,
    server: Value,
}

async fn read_state(bridge: &Arc<Bridge>, instance: &str) -> State {
    let mut peers = bridge.scope(instance);
    peers.sort_by(|a, b| a.role.cmp(&b.role));
    let running = peers.iter().any(|p| is_runtime(&p.role));
    let ask = async |role: &str| match peers.iter().any(|p| p.role == role) {
        true => ask_role(bridge, STATE, json!({}), instance, role, DEFAULT_TIMEOUT_MS).await.map_or(Value::Null, Arc::unwrap_or_clone),
        false => Value::Null,
    };
    let edit = ask("edit").await;
    let asked = now_ms();
    let server = ask("server").await;
    let gone = drop_departed(bridge, instance, &server, asked);
    peers.retain(|p| !gone.contains(&p.id));
    let session = &edit["session"];
    let phase = match session["phase"].as_str() {
        Some("starting") if running => "running",
        Some(phase) => phase,
        None if running => "running",
        None => "idle",
    };
    State {
        phase: phase.into(),
        group: group_of(bridge, instance).map(|g| g.id),
        roles: peers.into_iter().map(|p| p.role).collect(),
        player_count: Some(server.get("playerCount").filter(|n| !n.is_null()).cloned().unwrap_or(json!(0))).filter(Value::is_number),
        error: session["error"].as_str().map(str::to_string),
        server,
    }
}

async fn status(bridge: &Arc<Bridge>, instance_id: Option<&str>) -> Reply {
    let instance = instance_only(bridge, instance_id)?;
    let state = read_state(bridge, &instance).await;
    let mut out = obj(json!({ "success": true, "action": "status", "phase": state.phase, "roles": state.roles }));
    put(&mut out, "multiplayerGroupId", state.group.map(Value::String));
    put(&mut out, "playerCount", state.player_count);
    put(&mut out, "error", state.error.map(Value::String));
    // The player of a client whose Studio has gone stays on the server until the engine times it out.
    let silent = brokered(&state.server).unwrap_or_default().into_iter().filter(|c| c.present && c.heartbeat_age_ms > CLIENT_STALE_MS).filter_map(|c| c.role);
    let silent: Vec<String> = silent.filter(|role| state.roles.contains(role)).collect();
    if !silent.is_empty() {
        set(&mut out, json!({ "unresponsiveClients": silent, "hint": "These clients' MCP bridges sent no heartbeat for over 10 s: their Studio process may have exited or be frozen. leave_client removes them." }));
    }
    if let Listing::Windows(windows) = test_windows(bridge, &instance) {
        // A window whose plugin is loading, or never connected, has no role.
        let unanswered = windows.len().saturating_sub(state.roles.iter().filter(|r| is_runtime(r)).count());
        if !windows.is_empty() {
            set(&mut out, json!({ "testWindows": windows.len() }));
        }
        if unanswered > 0 {
            set(&mut out, json!({ "unansweredTestWindows": unanswered, "testWindowHint": "Test windows are running without a connected MCP plugin (still loading, or never connected). end closes them." }));
        }
    }
    done(out)
}

// --- multiplayer: windows -------------------------------------------------------------------------

fn test_windows(bridge: &Bridge, instance: &str) -> Listing {
    match bridge.scope(instance).iter().find(|p| p.role == "edit") {
        Some(edit) => processes::test_windows(edit),
        None => Listing::Unavailable("The edit Studio is not connected.".into()),
    }
}

/// What closing test windows did.
#[derive(Default)]
struct Cleanup {
    /// Why windows cannot be tracked here.
    untracked: Option<String>,
    found: usize,
    closed: usize,
    remaining: usize,
    /// A listing failed, so no window can be ruled out.
    unsure: bool,
    error: Option<String>,
}
impl Cleanup {
    fn fields(&self) -> Obj {
        let mut out = Obj::new();
        put(&mut out, "closedTestWindows", Some(json!(self.closed)).filter(|_| self.closed > 0));
        put(&mut out, "remainingTestWindows", Some(json!(self.remaining)).filter(|_| self.remaining > 0));
        put(&mut out, "testWindowError", self.error.clone().map(Value::String));
        out
    }
}

/// Closes every test window behind `instance`, after giving them `grace_ms` to exit on their own.
async fn close_windows(bridge: &Bridge, instance: &str, grace_ms: u64) -> Cleanup {
    let deadline = now_ms() + grace_ms;
    let mut found = 0;
    loop {
        let windows: Vec<Exact> = match test_windows(bridge, instance) {
            Listing::Windows(windows) => windows,
            Listing::Unavailable(reason) => return Cleanup { untracked: Some(reason), ..Cleanup::default() },
            Listing::Failed(error) => return Cleanup { found, unsure: true, error: Some(error), ..Cleanup::default() },
        };
        found = found.max(windows.len());
        if windows.is_empty() {
            return Cleanup { found, ..Cleanup::default() };
        }
        if now_ms() >= deadline {
            let result = processes::close(&windows).await;
            return Cleanup { found, closed: result.closed, remaining: result.remaining, error: result.error, ..Cleanup::default() };
        }
        tokio::time::sleep(POLL).await;
    }
}

/// The edit plugin's view of its multiplayer test. Empty when it cannot answer.
async fn edit_session(bridge: &Arc<Bridge>, instance: &str) -> (Option<String>, Option<String>) {
    let state = ask_role(bridge, STATE, json!({}), instance, "edit", 2_000).await;
    let field = |key: &str| state.as_ref().ok().and_then(|s| s["session"][key].as_str()).map(str::to_string);
    (field("phase"), field("testId"))
}
fn active(phase: Option<&str>) -> bool {
    matches!(phase, Some("starting" | "running"))
}

struct Ended {
    cleanup: Cleanup,
    confirmed: bool,
    phase: Option<String>,
}

/// Closes the windows of a test whose plugins are gone. Studio can open windows seconds after its start call,
/// so this goes on until Studio no longer reports that test. The windows of a different test are left alone.
async fn end_windows(bridge: &Arc<Bridge>, instance: &str, timeout_s: f64, mut grace_ms: u64, own: Option<&str>) -> Ended {
    let deadline = now_ms() + ms(timeout_s);
    let mut session = edit_session(bridge, instance).await;
    let own = own.map(str::to_string).or(session.1.clone());
    let another = |(phase, test): &(Option<String>, Option<String>)| active(phase.as_deref()) && own.is_some() && *test != own;
    let mut total = Cleanup::default();
    if another(&session) {
        return Ended { cleanup: total, confirmed: true, phase: session.0 };
    }
    loop {
        let round = close_windows(bridge, instance, grace_ms).await;
        grace_ms = 0;
        session = edit_session(bridge, instance).await;
        let over = !active(session.0.as_deref()) || another(&session);
        if round.untracked.is_some() {
            return Ended { cleanup: round, confirmed: over, phase: session.0 };
        }
        let stuck = round.unsure || round.remaining > 0;
        total = Cleanup { found: total.found + round.found, closed: total.closed + round.closed, ..round };
        if stuck || over || now_ms() >= deadline {
            return Ended { cleanup: total, confirmed: over && !stuck, phase: session.0 };
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

fn remove_group(bridge: &Bridge, group: &str) -> Result<(), ToolError> {
    bridge.remove_group(group).map(drop).map_err(|()| ToolError::Request {
        code: "multiplayer_group_in_use".into(),
        message: format!("Multiplayer Group \"{group}\" still has connected runtime peers and cannot be removed."),
        details: obj(json!({ "multiplayer_group_id": group })),
    })
}

// --- multiplayer: actions -------------------------------------------------------------------------

pub async fn multiplayer(app: &Arc<App>, args: &Obj) -> Reply {
    let action = text(args, "action").unwrap_or("").to_string();
    if action == "status" {
        return status(&app.bridge, text(args, "instance_id")).await;
    }
    if !["start", "add_players", "leave_client", "end"].contains(&action.as_str()) {
        return plain("multiplayer_playtest requires action=start|status|add_players|leave_client|end");
    }
    let key = ["instance_id", "numPlayers", "target", "testArgs", "value", "timeout", "ready_timeout_s"].iter().map(|k| args.get(*k).cloned().unwrap_or(Value::Null)).collect();
    let (bridge, args, name) = (app.bridge.clone(), args.clone(), action.clone());
    within_budget(app, "multiplayer_playtest", &action, key, async move {
        let body = match name.as_str() {
            "start" => start(&bridge, &args).await?,
            "add_players" => add_players(&bridge, &args).await?,
            "leave_client" => leave_client(&bridge, &args).await?,
            _ => brief_end(end(&bridge, args.get("value").cloned(), number(&args, "timeout"), text(&args, "instance_id")).await?),
        };
        // Every action's reply starts with these two fields.
        let mut out = obj(json!({ "success": succeeded(&body), "action": name }));
        out.extend(body.into_iter().filter(|(key, _)| key != "success"));
        Ok(out.into())
    })
    .await
}

fn player_count(args: &Obj) -> Result<usize, ToolError> {
    match number(args, "numPlayers") {
        Some(n) if n.fract() == 0.0 && (1.0..=8.0).contains(&n) => Ok(n as usize),
        _ => plain("numPlayers must be an integer from 1 to 8"),
    }
}

/// Ends the test when a start is cancelled, because then nobody else would.
struct EndOnCancel(Option<(Arc<Bridge>, String, String)>);
impl Drop for EndOnCancel {
    fn drop(&mut self) {
        if let Some((bridge, instance, request)) = self.0.take() {
            tokio::spawn(async move {
                // The start call itself may still be on its way.
                bridge.wait_status(&request, DEFAULT_TIMEOUT_MS).await;
                if let Some(test) = bridge.replay(&request).ok().and_then(|reply| Some(reply["testId"].as_str()?.to_string())) {
                    let _ = bridge.create_group(&test, &instance);
                    teardown_start(&bridge, &instance, &test).await;
                }
            });
        }
    }
}

async fn start(bridge: &Arc<Bridge>, args: &Obj) -> Result<Obj, ToolError> {
    let players = player_count(args)?;
    let edit = one_role(bridge, "edit", text(args, "instance_id"))?;
    let instance = edit.instance.as_str();
    let refuse = |error: &str, message: String| obj(json!({ "error": error, "message": message, "roles": roles(bridge, instance) }));
    if !runtime_roles(bridge, instance).is_empty() {
        return Ok(refuse("Multiplayer playtest already running.", "A Studio runtime is already connected for this process scope. End the existing playtest before starting another multiplayer playtest.".into()));
    }
    // Windows without a plugin: an earlier start, or another caller's that is still loading. They may not be ours to close.
    if let Listing::Windows(windows) = test_windows(bridge, instance)
        && !windows.is_empty()
    {
        let (phase, _) = edit_session(bridge, instance).await;
        let open = windows.len();
        let mut out = refuse("stale_test_windows", if active(phase.as_deref()) {
            format!("Studio is still starting a multiplayer test: {open} test window(s) are open and no plugin has connected yet. Wait for it, or end it with multiplayer_playtest action=\"end\".")
        } else {
            format!("{open} test window(s) of this Studio are running without a connected MCP plugin. Close them with multiplayer_playtest action=\"end\", then start again.")
        });
        out.insert("testWindows".into(), json!(open));
        put(&mut out, "editPhase", phase.map(Value::String));
        return Ok(out);
    }

    let started = now_ms();
    let request = json!({ "numPlayers": args["numPlayers"], "testArgs": args.get("testArgs").filter(|a| !a.is_null()).cloned().unwrap_or(json!({})) });
    let id = bridge.submit("/api/multiplayer-test-start", &request, &edit.id, DEFAULT_TIMEOUT_MS, None, None)?;
    let mut on_cancel = EndOnCancel(Some((bridge.clone(), instance.into(), id.clone())));
    let reply = bridge.settled(&id).await;
    if reply.is_err() {
        on_cancel.0 = None;
    }
    let mut body = obj(Arc::unwrap_or_clone(reply?));
    let test = text(&body, "testId").map(str::to_string);
    let refused = crate::tools::truthy(body.get("error")) || !succeeded(&body);
    let Some(test) = test.clone().filter(|_| !refused) else {
        on_cancel.0 = None;
        if let Some(test) = test {
            remove_group(bridge, &test)?;
        }
        let error = or(&body, "error", "Multiplayer start did not return a testId.");
        put(&mut body, "error", Some(error));
        if succeeded(&body) {
            set(&mut body, json!({ "message": "Multiplayer playtest start was requested, but MCP did not detect the required server/client peers before timeout." }));
        }
        return Ok(brief_start(body));
    };

    bridge.create_group(&test, instance).map_err(ToolError::Plain)?;
    let ready_s = number(args, "ready_timeout_s").or(number(args, "timeout")).unwrap_or(READY_TIMEOUT_S);
    let wait = wait_start(bridge, instance, players, ready_s, started).await;
    let readiness = if wait.ok { Some(wait_eval(bridge, instance, started + ms(ready_s)).await) } else { None };
    on_cancel.0 = None;

    let refused = wait.phase.as_deref() == Some("failed");
    // Peers that never all connected leave a test nobody knows about. One Studio refused opened no window.
    let teardown = if wait.ok || refused { None } else { Some(teardown_start(bridge, instance, &test).await) };
    let state = read_state(bridge, instance).await;
    let running = !runtime_roles(bridge, instance).is_empty();
    if state.phase == "failed" && !running {
        remove_group(bridge, &test)?;
    }
    set(&mut body, json!({ "multiplayerGroupId": test, "roles": wait.roles, "elapsedMs": now_ms() - started }));
    if let Some(readiness) = &readiness {
        set(&mut body, json!({ "roles": roles(bridge, instance), "targets": readiness.targets }));
    }
    if readiness.as_ref().is_some_and(|r| r.ready) {
        let mut out = obj(json!({ "success": true, "message": "Multiplayer playtest started; every runtime peer answered an eval." }));
        out.extend(crate::tools::pick(&body, &["multiplayerGroupId", "roles", "targets", "elapsedMs"]));
        put(&mut out, "playerCount", state.player_count);
        return Ok(out);
    }
    let ended = match &teardown {
        None => String::new(),
        Some(t) if t.get("teardownConfirmed") != Some(&json!(true)) => " MCP could not confirm that the attempt's test windows closed; call multiplayer_playtest action=\"end\".".into(),
        Some(t) => t.get("closedTestWindows").map_or_else(|| " MCP ended the attempt.".into(), |n| format!(" MCP ended the attempt and closed its {n} test window(s).")),
    };
    if refused {
        set(&mut body, start_failure(&shown(wait.error.as_ref(), "unknown error"), "multiplayer playtest"));
    } else if let Some(readiness) = &readiness {
        let gone = readiness.disconnected.join(", ");
        set(&mut body, json!({
            "error": "runtime_eval_not_ready", "notReady": readiness.not_ready,
            "message": if gone.is_empty() {
                "Multiplayer Studio test started, but some runtime peers did not answer an eval before ready_timeout_s.".into()
            } else {
                format!("Multiplayer Studio test started, but {gone} disconnected before answering an eval.")
            },
        }));
        body.extend(eval_failure(readiness, running, "end"));
    } else {
        set(&mut body, json!({
            "error": wait.error.unwrap_or(json!("multiplayer_start_not_detected")),
            "message": format!("Multiplayer Studio test start was requested, but MCP did not detect the required server/client peers before timeout.{ended}"),
        }));
    }
    body.extend(teardown.into_iter().flatten());
    set(&mut body, json!({ "success": false }));
    Ok(brief_start(body))
}

/// The fields of a failed start that help the caller.
fn brief_start(body: Obj) -> Obj {
    let mut out = obj(json!({ "success": false, "error": or(&body, "error", "multiplayer_start_not_detected"), "message": or(&body, "message", "Multiplayer playtest did not start.") }));
    let mut keep = |keys: &[&str], kind: fn(&Value) -> bool| out.extend(crate::tools::pick(&body, keys).into_iter().filter(|(_, v)| kind(v)));
    keep(&["multiplayerGroupId"], Value::is_string);
    if text(&body, "multiplayerGroupId").is_none() {
        keep(&["testId"], Value::is_string);
    }
    keep(&["roles"], Value::is_array);
    keep(&["notReady", "elapsedMs"], |_| true);
    keep(&["running", "teardownConfirmed"], Value::is_boolean);
    keep(&["studioError", "recoveryHint", "testWindowError", "teardownError", "editPhase"], Value::is_string);
    keep(&["closedTestWindows", "remainingTestWindows", "testWindows"], Value::is_number);
    if let Some(test) = out.shift_remove("testId") {
        out.insert("multiplayerGroupId".into(), test);
    }
    out
}

struct StartWait {
    ok: bool,
    roles: Vec<String>,
    phase: Option<String>,
    error: Option<Value>,
}

/// Waits until the server and exactly `players` clients of this test have connected.
async fn wait_start(bridge: &Arc<Bridge>, instance: &str, players: usize, timeout_s: f64, started: u64) -> StartWait {
    let deadline = now_ms() + ms(timeout_s);
    let mut phase = None;
    while now_ms() < deadline {
        let clients = client_roles(bridge, instance).len();
        if clients > players {
            let error = json!(format!("Expected {players} client(s), but Studio registered {clients}."));
            return StartWait { ok: false, roles: roles(bridge, instance), phase: None, error: Some(error) };
        }
        let mut fresh: Vec<String> = bridge.scope(instance).into_iter().filter(|p| is_runtime(&p.role) && p.connected_at >= started).map(|p| p.role).collect();
        fresh.sort();
        fresh.dedup();
        if clients == players && fresh.len() == players + 1 && fresh.iter().any(|r| r == "server") {
            return StartWait { ok: true, roles: roles(bridge, instance), phase: None, error: None };
        }
        tokio::time::sleep(POLL).await;
        let limit = deadline.saturating_sub(now_ms()).clamp(1, 1_000);
        // No answer is normal: Studio is busy while it opens the windows.
        if let Ok(state) = ask_role(bridge, STATE, json!({}), instance, "edit", limit).await {
            let session = &state["session"];
            phase = session["phase"].as_str().map(str::to_string).or(phase);
            if session["phase"] == "failed" {
                return StartWait { ok: false, roles: roles(bridge, instance), phase, error: session.get("error").filter(|e| !e.is_null()).cloned() };
            }
        }
    }
    StartWait { ok: false, roles: roles(bridge, instance), phase, error: None }
}

/// Ends a start that failed or was cancelled: through the server plugin when it connected, and by closing the windows.
async fn teardown_start(bridge: &Arc<Bridge>, instance: &str, test: &str) -> Obj {
    let ended = end(bridge, Some(json!("start_failed")), Some(30.0), Some(instance)).await.unwrap_or_else(|e| obj(json!({ "error": e.message() })));
    let mut closed = ended.get("closedTestWindows").and_then(Value::as_u64).unwrap_or(0);
    if ended.get("teardownConfirmed") == Some(&json!(true)) {
        let mut out = obj(json!({ "teardownConfirmed": true }));
        put(&mut out, "closedTestWindows", Some(json!(closed)).filter(|_| closed > 0));
        return out;
    }
    let Ended { cleanup, confirmed, .. } = end_windows(bridge, instance, 30.0, 0, Some(test)).await;
    closed += cleanup.closed as u64;
    let mut out = obj(json!({ "teardownConfirmed": cleanup.untracked.is_none() && confirmed && runtime_roles(bridge, instance).is_empty() }));
    out.extend(cleanup.fields());
    put(&mut out, "closedTestWindows", Some(json!(closed)).filter(|_| closed > 0));
    let why = ended.get("error").filter(|e| e.is_string()).cloned();
    put(&mut out, "teardownError", why.or_else(|| cleanup.untracked.map(|reason| json!(format!("Test windows cannot be closed here: {reason}")))));
    out
}

/// The instance that stands for a peer's whole test.
fn controller(bridge: &Bridge, instance: &str) -> String {
    group_of(bridge, instance).and_then(|g| g.controller).unwrap_or_else(|| instance.into())
}

async fn add_players(bridge: &Arc<Bridge>, args: &Obj) -> Result<Obj, ToolError> {
    let players = player_count(args)?;
    let timeout = number(args, "timeout");
    let server = one_role(bridge, "server", text(args, "instance_id"))?;
    let scope = controller(bridge, &server.instance);
    let wanted = client_roles(bridge, &scope).len() + players;
    let request = json!({ "numPlayers": args["numPlayers"], "timeout": timeout.map_or(json!(10), |_| args["timeout"].clone()) });
    let mut body = obj(Arc::unwrap_or_clone(bridge.request("/api/multiplayer-test-add-players", &request, &server.id, DEFAULT_TIMEOUT_MS, None, None, false).await?));
    let accepted = succeeded(&body);
    if !crate::tools::truthy(body.get("error")) {
        // The count must hold for three seconds, because clients reconnect while they join.
        let (deadline, mut since, mut ready) = (now_ms() + ms(timeout.unwrap_or(30.0)), None, false);
        while now_ms() < deadline && !ready {
            let clients = client_roles(bridge, &scope).len();
            if clients > wanted {
                break;
            }
            let exact = clients == wanted && roles(bridge, &scope).iter().any(|r| r == "server");
            since = exact.then(|| since.unwrap_or_else(now_ms));
            ready = since.is_some_and(|since| now_ms() - since >= 3_000);
            if !ready {
                tokio::time::sleep(POLL).await;
            }
        }
        body.insert("roles".into(), json!(roles(bridge, &scope)));
        if accepted && ready {
            let mut out = obj(json!({ "success": true, "message": "Players added.", "roles": body["roles"] }));
            put(&mut out, "playerCount", read_state(bridge, &scope).await.player_count);
            return Ok(out);
        }
    }
    let message = if accepted { json!("Players did not finish joining before timeout.") } else { or(&body, "message", "Players were not added.") };
    let mut out = obj(json!({ "error": or(&body, "error", "add_players_failed"), "message": message }));
    put(&mut out, "roles", body.shift_remove("roles").filter(Value::is_array));
    Ok(out)
}

async fn leave_client(bridge: &Arc<Bridge>, args: &Obj) -> Result<Obj, ToolError> {
    let instance_id = text(args, "instance_id");
    if let Some(target) = text(args, "target").filter(|t| !t.is_empty() && !is_client(t)) {
        return plain(format!("multiplayer_test_leave_client requires target=client-N (got: {target})"));
    }
    let role = role_for(bridge, &choice(args, "client-1", is_client), instance_id)?.unwrap_or_default();
    let client = one_role(bridge, &role, instance_id)?;
    let scope = controller(bridge, &client.instance);
    let reply = bridge.request("/api/multiplayer-test-leave-client", &json!({}), &client.id, DEFAULT_TIMEOUT_MS, None, None, false).await;
    // The client can disconnect while the request is on its way, and one that already left cannot answer.
    if reply.as_ref().map_or(true, |r| crate::tools::truthy(r.get("error"))) && already_left(bridge, &scope, &client.id).await {
        return Ok(obj(json!({ "success": true, "message": format!("{role} had already left (its Player is no longer in the server); removed it."), "roles": roles(bridge, &scope) })));
    }
    let mut body = obj(Arc::unwrap_or_clone(reply?));
    let mut left = false;
    if !crate::tools::truthy(body.get("error")) {
        let wait = wait_roles(bridge, &scope, number(args, "timeout").unwrap_or(30.0), |roles| !roles.contains(&role)).await;
        left = wait.ok;
        body.insert("roles".into(), json!(wait.roles));
    }
    let mut out = if succeeded(&body) && left {
        let special = ["alreadyLeft", "removedByServer"].iter().any(|k| body.get(*k) == Some(&json!(true)));
        json!({ "success": true, "message": text(&body, "message").filter(|_| special).unwrap_or("Client left.") })
    } else {
        json!({ "error": or(&body, "error", "leave_client_failed"), "message": or(&body, "message", "Client did not leave.") })
    };
    if body.get("roles").is_some_and(Value::is_array) {
        out["roles"] = body["roles"].take();
    }
    Ok(obj(out))
}

async fn end(bridge: &Arc<Bridge>, value: Option<Value>, timeout: Option<f64>, instance_id: Option<&str>) -> Result<Obj, ToolError> {
    let timeout_s = timeout.unwrap_or(30.0);
    let server = match one_role(bridge, "server", instance_id) {
        Ok(server) => server,
        Err(error) => {
            let instance = instance_only(bridge, instance_id)?;
            let group = group_of(bridge, &instance).map(|g| g.id);
            if !runtime_roles(bridge, &instance).is_empty() {
                return Err(error);
            }
            // No plugin can be asked, but a window whose plugin is still loading runs until it is closed.
            let Ended { cleanup, confirmed, phase } = end_windows(bridge, &instance, timeout_s, 0, group.as_deref()).await;
            if let Some(group) = group.as_ref().filter(|_| confirmed) {
                remove_group(bridge, group)?;
            }
            let mut out = obj(json!({ "success": true, "ended": true, "alreadyEnded": cleanup.found == 0 && confirmed, "teardownConfirmed": confirmed }));
            put(&mut out, "multiplayerGroupId", group.map(Value::String));
            out.extend(cleanup.fields());
            if !confirmed {
                put(&mut out, "editPhase", phase.map(Value::String));
                put(&mut out, "testWindowTracking", cleanup.untracked.map(Value::String));
            }
            return Ok(out);
        }
    };
    let group = group_of(bridge, &server.instance);
    let own = group.as_ref().map(|g| g.id.as_str());
    let scope = group.as_ref().and_then(|g| g.controller.clone()).unwrap_or(server.instance);
    let value = value.filter(|v| !v.is_null()).unwrap_or(json!("ended_by_mcp"));
    let mut body = obj(Arc::unwrap_or_clone(bridge.request("/api/multiplayer-test-end", &json!({ "value": value }), &server.id, DEFAULT_TIMEOUT_MS, None, None, false).await?));
    put(&mut body, "multiplayerGroupId", own.map(|id| json!(id)));
    if crate::tools::truthy(body.get("error")) {
        return Ok(body);
    }
    let edit_done = edit_finished(bridge, &scope, timeout_s).await;
    let mut wait = wait_roles(bridge, &scope, timeout_s, no_runtime).await;
    // Plugins that disconnected do not prove that the windows have exited.
    let mut ended = if wait.ok { end_windows(bridge, &scope, 10.0, EXIT_GRACE_MS, own).await } else { end_windows(bridge, &scope, 0.0, 0, own).await };
    if !wait.ok && ended.cleanup.closed > 0 {
        // Closing the windows drops their plugins; then Studio ends the test.
        wait = wait_roles(bridge, &scope, 10.0, no_runtime).await;
        if wait.ok {
            let before = ended.cleanup.closed;
            ended = end_windows(bridge, &scope, 10.0, 0, own).await;
            if ended.cleanup.untracked.is_none() {
                ended.cleanup.closed += before;
            }
        }
    }
    let confirmed = wait.ok && ended.confirmed;
    // Also forgets clients that left without a goodbye.
    read_state(bridge, &scope).await;
    let accepted = succeeded(&body);
    set(&mut body, json!({ "ended": accepted, "teardownConfirmed": confirmed, "editDone": edit_done, "roles": wait.roles }));
    body.extend(ended.cleanup.fields());
    if let Some(group) = own.filter(|_| confirmed) {
        remove_group(bridge, group)?;
    }
    Ok(body)
}

/// Whether the edit window reports its test as over before the timeout.
async fn edit_finished(bridge: &Arc<Bridge>, instance: &str, timeout_s: f64) -> bool {
    let deadline = now_ms() + ms(timeout_s);
    while now_ms() < deadline {
        if !roles(bridge, instance).iter().any(|r| r == "edit") {
            return false;
        }
        // The edit window can be busy while Studio closes the test.
        if let Ok(state) = ask_role(bridge, STATE, json!({}), instance, "edit", DEFAULT_TIMEOUT_MS).await
            && matches!(state["session"]["phase"].as_str(), Some("completed" | "failed"))
        {
            return true;
        }
        tokio::time::sleep(POLL).await;
    }
    false
}

fn brief_end(body: Obj) -> Obj {
    let yes = |key: &str| body.get(key) == Some(&json!(true));
    let count = |key: &str| body.get(key).filter(|n| n.is_number()).cloned();
    let string = |key: &str| body.get(key).filter(|s| s.is_string()).cloned();
    let mut out = Obj::new();
    if !succeeded(&body) || !yes("ended") {
        set(&mut out, json!({ "success": false, "error": or(&body, "error", "end_failed"), "message": or(&body, "message", "Multiplayer playtest did not end.") }));
        put(&mut out, "multiplayerGroupId", string("multiplayerGroupId"));
        put(&mut out, "roles", body.get("roles").filter(|r| r.is_array()).cloned());
        put(&mut out, "editDone", body.get("editDone").filter(|d| **d == false).cloned());
        return out;
    }
    let (closed, remaining, phase, confirmed) = (count("closedTestWindows"), count("remainingTestWindows"), string("editPhase"), yes("teardownConfirmed"));
    let message = match (&remaining, &closed) {
        _ if yes("alreadyEnded") => "Multiplayer playtest already ended.".into(),
        (Some(n), _) => format!("Multiplayer playtest end requested, but {n} test window(s) are still running."),
        _ if !confirmed && active(phase.as_ref().and_then(Value::as_str)) => "Studio still reports a multiplayer test in progress, but no server or client plugin answered; its windows may still be opening. Call end again, or close its Server and client windows in Studio.".into(),
        _ if !confirmed => "Multiplayer playtest end requested; teardown still in progress. Use multiplayer_playtest action=\"status\" to confirm.".into(),
        (_, Some(n)) => format!("Multiplayer playtest ended; closed {n} test window(s) that were still running."),
        _ => "Multiplayer playtest ended.".into(),
    };
    set(&mut out, json!({ "success": true, "message": message, "teardownConfirmed": confirmed }));
    put(&mut out, "multiplayerGroupId", string("multiplayerGroupId"));
    put(&mut out, "closedTestWindows", closed);
    put(&mut out, "remainingTestWindows", remaining);
    put(&mut out, "testWindowError", string("testWindowError"));
    put(&mut out, "editPhase", phase.filter(|_| !confirmed));
    put(&mut out, "testWindowTracking", string("testWindowTracking"));
    out
}
