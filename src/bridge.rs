//! Which Studio peers are connected, how a call is routed to one, and the life of each request sent to it.

use serde_json::{Map, Value, json};
use std::collections::{HashMap, VecDeque};
use std::hash::{BuildHasher, RandomState};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::Notify;
use tokio::task::AbortHandle;

pub type Obj = Map<String, Value>;

pub const MAX_FRAME_BYTES: usize = 64 * 1024 * 1024;
pub const MAX_WAIT_MS: u64 = 300_000;
pub const DEFAULT_TIMEOUT_MS: u64 = 30_000;
const MAX_PENDING: usize = 1024;
const MAX_OUTSTANDING_PER_TRANSPORT: usize = 4;
const MAX_OPERATIONS: usize = 32_768;
const MAX_RESULTS: usize = 1024;
const OPERATION_RETENTION_MS: u64 = 5 * 60_000;
const STALE_PEER_MS: u64 = 30_000;
const REJECTION_TTL_MS: u64 = 10 * 60_000;
const MAX_REJECTIONS: usize = 32;
const MAX_ACKS: usize = 128;

pub fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

pub fn random_hex(bytes: usize) -> String {
    let mut buffer = vec![0u8; bytes];
    getrandom::fill(&mut buffer).expect("the OS random source is unavailable");
    buffer.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn uuid() -> String {
    let h = random_hex(16);
    format!("{}-{}-4{}-a{}-{}", &h[..8], &h[8..12], &h[13..16], &h[17..20], &h[20..])
}

/// Reads a message from outside. Like JavaScript, it accepts half of an emoji, which is what a text cut at the wrong
/// place ends with (`\ud83d`). Rust text cannot hold that, so it becomes U+FFFD.
pub fn parse(message: &[u8]) -> serde_json::Result<Value> {
    serde_json::from_slice(message).or_else(|error| serde_json::from_str(&without_half_characters(&String::from_utf8_lossy(message))).map_err(|_| error))
}
fn without_half_characters(json: &str) -> String {
    let unit = |at: usize| json.get(at..at + 6)?.strip_prefix("\\u").and_then(|hex| u32::from_str_radix(hex, 16).ok());
    let (mut out, mut from, mut at) = (String::with_capacity(json.len()), 0, 0);
    while let Some(next) = json[at..].find('\\') {
        at += next;
        at += match unit(at) {
            Some(0xD800..=0xDBFF) if matches!(unit(at + 6), Some(0xDC00..=0xDFFF)) => 12,
            Some(0xD800..=0xDFFF) => {
                out += &json[from..at];
                out += "\\ufffd";
                from = at + 6;
                6
            }
            Some(_) => 6,
            // The escaped character can be longer than a byte in broken JSON.
            None => 1 + json[at + 1..].chars().next().map_or(0, char::len_utf8),
        };
    }
    out + &json[from..]
}

pub fn obj(value: Value) -> Obj {
    match value {
        Value::Object(map) => map,
        _ => Obj::new(),
    }
}

#[derive(Clone, Debug)]
pub enum ToolError {
    Plain(String),
    Routing { code: &'static str, message: String, data: Value },
    Request { code: String, message: String, details: Obj },
    /// An error value Studio sent that is not one of ours; passed on unchanged.
    Raw(Value),
}

impl ToolError {
    pub fn code(&self, fallback: &str) -> String {
        match self {
            Self::Routing { code, .. } => (*code).into(),
            Self::Request { code, .. } => code.clone(),
            _ => fallback.into(),
        }
    }
    pub fn message(&self) -> String {
        match self {
            Self::Plain(m) | Self::Routing { message: m, .. } | Self::Request { message: m, .. } => m.clone(),
            Self::Raw(Value::String(m)) => m.clone(),
            Self::Raw(value) => value.to_string(),
        }
    }
}

pub fn plain<T>(message: impl Into<String>) -> Result<T, ToolError> {
    Err(ToolError::Plain(message.into()))
}

pub fn is_client(role: &str) -> bool {
    role.strip_prefix("client-").is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}
pub fn is_runtime(role: &str) -> bool {
    role == "server" || is_client(role)
}
/// edit, server, then clients in numeric order.
pub fn role_order(role: &str) -> u64 {
    match role {
        "edit" => 0,
        "server" => 1,
        _ if is_client(role) => role[7..].parse::<u64>().map_or(u64::MAX, |n| n.saturating_add(2)),
        _ => u64::MAX,
    }
}

#[derive(Clone, Debug)]
pub struct Peer {
    pub id: String,
    pub transport: String,
    pub instance: String,
    pub group: Option<String>,
    pub role: String,
    pub place_id: Value,
    pub place_name: String,
    pub place_key: Option<String>,
    pub data_model_name: String,
    pub is_running: bool,
    pub plugin_version: String,
    pub plugin_variant: String,
    pub last_activity: u64,
    pub connected_at: u64,
}

impl Peer {
    fn runtime_instance_id(&self) -> String {
        format!("{}-{}", self.instance, self.role)
    }
    pub fn json(&self, peer_id: bool, transport: bool) -> Value {
        let mut o = Obj::new();
        if peer_id {
            o.insert("peerId".into(), json!(self.id));
        }
        if transport {
            o.insert("transportPeerId".into(), json!(self.transport));
        }
        o.insert("instanceId".into(), json!(self.instance));
        if let Some(group) = &self.group {
            o.insert("multiplayerGroupId".into(), json!(group));
        }
        o.insert("role".into(), json!(self.role));
        o.insert("placeId".into(), self.place_id.clone());
        o.insert("placeName".into(), json!(self.place_name));
        if let Some(key) = &self.place_key {
            o.insert("placeKey".into(), json!(key));
        }
        o.insert("dataModelName".into(), json!(self.data_model_name));
        o.insert("isRunning".into(), json!(self.is_running));
        o.insert("pluginVersion".into(), json!(self.plugin_version));
        o.insert("pluginVariant".into(), json!(self.plugin_variant));
        o.insert("serverVersion".into(), json!(crate::VERSION));
        o.insert("lastActivity".into(), json!(self.last_activity));
        o.insert("connectedAt".into(), json!(self.connected_at));
        Value::Object(o)
    }
}

#[derive(Clone)]
pub struct Group {
    pub id: String,
    pub controller: Option<String>,
    pub instances: Vec<String>,
    created_at: u64,
}

impl Group {
    pub fn json(&self) -> Value {
        let mut o = obj(json!({ "id": self.id, "instanceIds": self.instances, "createdAt": self.created_at }));
        if let Some(controller) = &self.controller {
            o.insert("controllerInstanceId".into(), json!(controller));
        }
        Value::Object(o)
    }
}

pub struct RegisterError {
    pub code: &'static str,
    pub message: String,
    pub existing: Value,
}

struct Pending {
    endpoint: String,
    /// Serialized once at admission and spliced into the frame as is.
    data: String,
    queued: u64,
    timeout_ms: u64,
    sent_to: Option<String>,
    timer: Option<AbortHandle>,
}

struct Operation {
    /// Public status fields; response/error are added when it is read.
    status: Obj,
    target: String,
    fingerprint: Option<[u64; 2]>,
    transport: Option<String>,
    updated: u64,
    pending: Option<Pending>,
    /// What callers waiting at the time were told when the wait ended without a result.
    wait_failure: Option<ToolError>,
    result: Option<Result<Arc<Value>, ToolError>>,
    result_bytes: usize,
    changed: Arc<Notify>,
}

impl Operation {
    fn field(&self, key: &str) -> &str {
        self.status.get(key).and_then(Value::as_str).unwrap_or("")
    }
    fn settled(&self) -> bool {
        self.field("state") == "settled"
    }
    fn observations(&self) -> Obj {
        const KEYS: [&str; 5] =
            ["executionStartedAt", "executionCompletedAt", "executionOutcome", "connectionLostAt", "connectionRestoredAt"];
        KEYS.iter().filter_map(|k| Some(((*k).to_string(), self.status.get(*k)?.clone()))).collect()
    }
    fn set(&mut self, key: &str, value: impl Into<Value>) {
        self.status.insert(key.into(), value.into());
    }
}

struct Socket {
    generation: u64,
    wake: Arc<Notify>,
    acks: VecDeque<String>,
    last_seen: u64,
    close: Option<(u16, String)>,
}

pub enum Next {
    Send(String),
    Idle,
    Close(u16, String),
}

/// Per-connection delivery flags owned by the socket's writer.
#[derive(Default)]
pub struct Delivery {
    pub status_due: bool,
    pub heartbeat_due: bool,
    last_status: String,
}

#[derive(Default)]
struct Core {
    peers: Vec<Peer>,
    groups: Vec<Group>,
    rejections: Vec<Obj>,
    operations: HashMap<String, Operation>,
    /// Ids of operations holding a result, oldest first.
    results: VecDeque<String>,
    result_bytes: usize,
    pending_bytes: usize,
    pending_count: usize,
    cancellations: VecDeque<(String, String, &'static str)>,
    sockets: HashMap<String, Socket>,
    tokens: HashMap<String, String>,
    generation: u64,
}

pub struct Bridge {
    core: Mutex<Core>,
    hashers: [RandomState; 2],
}

pub enum Resolved {
    Single(Peer),
    Fanout(Vec<Peer>),
}

/// Ends the request when the caller that owns it goes away first.
struct EndOnDrop<'a>(&'a Bridge, &'a str, bool);
impl Drop for EndOnDrop<'_> {
    fn drop(&mut self) {
        if self.2 {
            self.0.lock().end_wait(self.1, "aborted", "Request aborted");
        }
    }
}

fn queued_details(id: &str, target: &str) -> Obj {
    obj(json!({ "requestId": id, "targetPeerId": target, "stage": "queued", "outcome": "not_executed", "executionOutcome": "not_executed" }))
}

pub fn valid_operation_id(id: &str) -> bool {
    !id.trim().is_empty() && id.encode_utf16().count() <= 128
}

fn handler_failed(response: &Value) -> bool {
    let Value::Object(o) = response else { return false };
    o.get("error").is_some_and(|e| !e.is_null())
        || o.get("success") == Some(&Value::Bool(false))
        || o.get("ok") == Some(&Value::Bool(false))
        || o.get("summary").and_then(|s| s.get("failed")).and_then(Value::as_f64).is_some_and(|n| n > 0.0)
}

impl Core {
    fn peer(&self, id: &str) -> Option<&Peer> {
        self.peers.iter().find(|p| p.id == id)
    }
    fn wake(&self, transport: &str) {
        if let Some(socket) = self.sockets.get(transport) {
            socket.wake.notify_one();
        }
    }
    fn group_of(&self, instance: &str) -> Option<String> {
        self.groups.iter().find(|g| g.instances.iter().any(|i| i == instance)).map(|g| g.id.clone())
    }

    // --- topology -------------------------------------------------------------------------------

    /// Instances in connection order, each with its peers.
    fn instances(&self) -> Vec<(String, Vec<&Peer>)> {
        let mut out: Vec<(String, Vec<&Peer>)> = vec![];
        for peer in &self.peers {
            match out.iter_mut().find(|(id, _)| *id == peer.instance) {
                Some((_, peers)) => peers.push(peer),
                None => out.push((peer.instance.clone(), vec![peer])),
            }
        }
        out
    }
    fn instance_json(&self, id: &str, all: &[&Peer], peers: Value) -> Value {
        let preferred = all.iter().min_by_key(|p| (role_order(&p.role), p.connected_at)).expect("an instance has peers");
        let mut o = obj(json!({ "id": id, "placeId": preferred.place_id, "placeName": preferred.place_name, "peers": peers }));
        if let Some(group) = self.group_of(id).or_else(|| preferred.group.clone()) {
            o.insert("multiplayerGroupId".into(), json!(group));
        }
        Value::Object(o)
    }
    fn by_role(mut peers: Vec<&Peer>, key: impl Fn(&Peer) -> String) -> Value {
        peers.sort_by(|a, b| role_order(&a.role).cmp(&role_order(&b.role)).then_with(|| a.id.cmp(&b.id)));
        Value::Object(peers.into_iter().map(|p| (key(p), json!(p.id))).collect())
    }
    /// `{ instances, multiplayerGroups, count }` as get_connected_instances and routing errors show it.
    fn choices(&self) -> Value {
        let instances: Vec<Value> = self
            .instances()
            .iter()
            .filter_map(|(id, peers)| {
                let grouped = self.group_of(id).is_some() || peers.iter().any(|p| p.group.is_some());
                let shown: Vec<&Peer> = peers.iter().copied().filter(|p| !grouped || !is_runtime(&p.role)).collect();
                (!shown.is_empty()).then(|| self.instance_json(id, peers, Self::by_role(shown, |p| p.role.clone())))
            })
            .collect();
        let groups: Vec<Value> = self
            .groups
            .iter()
            .map(|g| {
                let peers = self.peers.iter().filter(|p| p.group.as_ref() == Some(&g.id) && is_runtime(&p.role)).collect();
                let mut o = obj(json!({ "id": g.id, "instances": Self::by_role(peers, Peer::runtime_instance_id) }));
                if let Some(controller) = &g.controller {
                    o.insert("controllerInstanceId".into(), json!(controller));
                }
                Value::Object(o)
            })
            .collect();
        json!({ "count": instances.len() + groups.len(), "instances": instances, "multiplayerGroups": groups })
    }
    fn routing(&self, code: &'static str, message: String) -> ToolError {
        ToolError::Routing { code, message, data: self.choices() }
    }
    fn resolve_instance(&self, id: &str) -> Option<String> {
        let exact = self.peers.iter().find(|p| p.instance == id).map(|p| p.instance.clone());
        let grouped = self
            .peers
            .iter()
            .find(|p| p.group.is_some() && is_runtime(&p.role) && p.runtime_instance_id() == id)
            .map(|p| p.instance.clone());
        match (exact, grouped) {
            (Some(a), Some(b)) if a != b => None,
            (a, b) => a.or(b),
        }
    }
    fn scope(&self, instance_id: &str) -> Vec<Peer> {
        let Some(id) = self.resolve_instance(instance_id) else { return vec![] };
        let ids = match self.groups.iter().find(|g| g.instances.contains(&id)) {
            Some(group) => group.instances.clone(),
            None => vec![id],
        };
        self.peers.iter().filter(|p| ids.contains(&p.instance)).cloned().collect()
    }
    fn resolve(&self, instance_id: Option<&str>, target: Option<&str>) -> Result<Resolved, ToolError> {
        let peers = if let Some(id) = instance_id {
            let peers = self.scope(id);
            if peers.is_empty() {
                return Err(self.routing("unrecognized_instance_id", format!("instance_id \"{id}\" is not connected. Pass a connected top-level or grouped role-suffixed Instance ID.")));
            }
            peers
        } else {
            let key = |p: &Peer| p.group.as_ref().map_or_else(|| (false, p.instance.clone()), |g| (true, g.clone()));
            let Some(first) = self.peers.first().map(key) else {
                return Err(self.routing("unrecognized_instance_id", "No Studio Peer is connected.".into()));
            };
            if self.peers.iter().any(|p| key(p) != first) {
                return Err(match target.filter(|t| !t.is_empty()) {
                    Some(t) => self.routing("ambiguous_target", format!("target={t} is ambiguous because multiple Studio routing scopes are connected. Pass instance_id to choose a scope.")),
                    None => self.routing("multiple_instances_connected", "Multiple Studio routing scopes are connected. Pass instance_id to disambiguate.".into()),
                });
            }
            self.peers.clone()
        };
        let scope = || instance_id.map_or_else(|| "The connected scope".into(), |id| format!("Instance \"{id}\" scope"));
        let roles = || peers.iter().map(|p| p.role.as_str()).collect::<Vec<_>>().join(", ");
        match target.filter(|t| !t.is_empty()) {
            Some("all") => Ok(Resolved::Fanout(peers)),
            Some(role) => match peers.iter().find(|p| p.role == role) {
                Some(peer) => Ok(Resolved::Single(peer.clone())),
                None => Err(self.routing("target_role_not_present_on_instance", format!("{} has no role \"{role}\". Available roles: {}.", scope(), roles()))),
            },
            None => match peers.iter().find(|p| p.role == "edit").or(if peers.len() == 1 { peers.first() } else { None }) {
                Some(peer) => Ok(Resolved::Single(peer.clone())),
                None => Err(self.routing("target_role_required", format!("{} has multiple roles connected: {}. Pass target=<role>.", scope(), roles()))),
            },
        }
    }

    // --- registration ---------------------------------------------------------------------------

    fn detach_from_groups(&mut self, instance: &str, keep: Option<&str>) {
        for group in self.groups.iter_mut().filter(|g| Some(g.id.as_str()) != keep) {
            group.instances.retain(|i| i != instance);
            if group.controller.as_deref() == Some(instance) {
                group.controller = None;
            }
        }
        self.groups.retain(|g| !g.instances.is_empty());
    }
    fn group_conflict(&self, instance: &str, group: &str) -> Option<&Peer> {
        self.peers.iter().find(|p| {
            p.instance != instance
                && p.group.as_deref() == Some(group)
                && self.peers.iter().any(|own| own.instance == instance && own.role == p.role)
        })
    }
    fn attach_to_group(&mut self, instance: &str, group: &str) -> Result<(), String> {
        if let Some(conflict) = self.group_conflict(instance, group) {
            return Err(format!("Cannot attach Instance \"{instance}\" to Multiplayer Group \"{group}\": role \"{}\" is already owned by Peer \"{}\".", conflict.role, conflict.id));
        }
        self.detach_from_groups(instance, Some(group));
        match self.groups.iter_mut().find(|g| g.id == group) {
            Some(existing) if existing.instances.iter().any(|i| i == instance) => {}
            Some(existing) => existing.instances.push(instance.into()),
            None => self.groups.push(Group { id: group.into(), controller: None, instances: vec![instance.into()], created_at: now_ms() }),
        }
        for peer in self.peers.iter_mut().filter(|p| p.instance == instance) {
            peer.group = Some(group.into());
        }
        Ok(())
    }

    fn unregister(&mut self, peer_id: &str) -> Vec<Peer> {
        let Some(index) = self.peers.iter().position(|p| p.id == peer_id) else { return vec![] };
        let removed = self.peers.remove(index);
        let instance = removed.instance.clone();
        self.tokens.remove(peer_id);
        let mut out = vec![];
        let mut dependents = vec![];
        if removed.transport == peer_id {
            if let Some(socket) = self.sockets.get_mut(peer_id) {
                socket.close = Some((1000, "peer_unregistered".into()));
                socket.wake.notify_one();
            }
            dependents = self.peers.iter().filter(|p| p.transport == peer_id).map(|p| p.id.clone()).collect();
        }
        out.push(removed);
        let waiting: Vec<String> =
            self.operations.iter().filter(|(_, op)| op.pending.is_some() && op.target == peer_id).map(|(id, _)| id.clone()).collect();
        for id in waiting {
            self.end_wait(&id, "disconnected", &format!("Target Peer \"{peer_id}\" disconnected"));
        }
        for dependent in dependents {
            out.extend(self.unregister(&dependent));
        }
        if !self.peers.iter().any(|p| p.instance == instance) {
            self.detach_from_groups(&instance, None);
        }
        out
    }

    // --- requests -------------------------------------------------------------------------------

    fn take_pending(&mut self, id: &str) -> Option<Pending> {
        let pending = self.operations.get_mut(id)?.pending.take()?;
        if let Some(timer) = &pending.timer {
            timer.abort();
        }
        self.pending_bytes -= pending.data.len();
        self.pending_count -= 1;
        Some(pending)
    }

    /// Stops waiting for a request. Studio may still run it; nothing is rolled back.
    fn end_wait(&mut self, id: &str, state: &'static str, message: &str) {
        let Some(pending) = self.take_pending(id) else { return };
        let now = now_ms();
        let op = self.operations.get_mut(id).expect("the operation was just read");
        let stage = op.field("stage").to_string();
        let outcome = if stage == "queued" || op.field("executionOutcome") == "not_executed" { "not_executed" } else { "unknown" };
        op.set("state", state);
        op.set("outcome", outcome);
        if stage == "queued" {
            op.set("executionOutcome", "not_executed");
        }
        op.set("waiterEndedAt", now);
        op.updated = now;
        let lost = op.status.contains_key("connectionLostAt") && !op.status.contains_key("connectionRestoredAt");
        let mut details = op.observations();
        details.extend(obj(json!({ "requestId": id, "targetPeerId": op.target, "stage": stage, "outcome": outcome })));
        op.wait_failure = Some(ToolError::Request {
            code: match state {
                "timed_out" if lost => "request_connection_lost".into(),
                "timed_out" => "request_timeout".into(),
                _ => format!("request_{state}"),
            },
            message: format!("{message}: {id}; {stage}; {outcome}{}; waiter ended, execution is not cancelled or rolled back", if lost { "; connection lost" } else { "" }),
            details,
        });
        op.changed.notify_waiters();
        if let Some(transport) = pending.sent_to {
            if state != "disconnected" {
                self.cancellations.push_back((transport.clone(), id.into(), if state == "timed_out" { "timeout" } else { "aborted" }));
                self.cancellations.truncate(4096);
            }
            self.wake(&transport);
        }
    }

    fn prune(&mut self, now: u64) {
        let expired = |op: &Operation| op.pending.is_none() && now.saturating_sub(op.updated) >= OPERATION_RETENTION_MS;
        if self.operations.values().any(expired) {
            let bytes = &mut self.result_bytes;
            self.operations.retain(|_, op| {
                let keep = !expired(op);
                if !keep {
                    *bytes -= op.result_bytes;
                    op.changed.notify_waiters();
                }
                keep
            });
            let operations = &self.operations;
            self.results.retain(|id| operations.contains_key(id));
        }
        while self.operations.len() > MAX_OPERATIONS {
            let Some(oldest) = self.operations.iter().filter(|(_, o)| o.pending.is_none()).min_by_key(|(_, o)| o.updated).map(|(id, _)| id.clone()) else { break };
            if let Some(op) = self.operations.remove(&oldest) {
                self.result_bytes -= op.result_bytes;
                op.changed.notify_waiters();
            }
            self.results.retain(|id| *id != oldest);
        }
        while self.results.len() > MAX_RESULTS || self.result_bytes > MAX_FRAME_BYTES {
            let Some(id) = self.results.pop_front() else { break };
            let Some(op) = self.operations.get_mut(&id) else { continue };
            op.set("resultUnavailable", json!({ "reason": "retention_capacity", "bytes": op.result_bytes, "limitBytes": MAX_FRAME_BYTES }));
            op.result = None;
            self.result_bytes -= std::mem::take(&mut op.result_bytes);
        }
    }

    fn collision(id: &str, op: &Operation) -> ToolError {
        let mut details = op.observations();
        details.extend(obj(json!({ "requestId": id, "targetPeerId": op.target, "stage": op.field("stage"), "outcome": "unknown" })));
        ToolError::Request {
            code: "operation_id_collision".into(),
            message: format!("Request {id} already identifies a different operation; existing operation {}; not replayed", op.field("stage")),
            details,
        }
    }

    /// The original outcome of a finished operation, for an identical retry.
    fn replay(id: &str, op: &Operation) -> Result<Arc<Value>, ToolError> {
        if let Some(result) = &op.result {
            return result.clone();
        }
        let mut details = op.observations();
        details.extend(obj(json!({
            "requestId": id, "targetPeerId": op.target, "stage": op.field("stage"),
            "outcome": if op.field("executionOutcome") == "not_executed" { "not_executed" } else { "unknown" },
        })));
        Err(ToolError::Request {
            code: "operation_not_replayed".into(),
            message: format!("Request {id} already exists: {}; {}; {}; use get_request_status; not replayed", op.field("state"), op.field("stage"), op.field("outcome")),
            details,
        })
    }

    fn status(&self, id: &str) -> Option<Value> {
        let op = self.operations.get(id)?;
        let mut status = op.status.clone();
        match &op.result {
            Some(Ok(value)) => {
                status.insert("response".into(), (**value).clone());
            }
            Some(Err(error)) => {
                let value = match error {
                    ToolError::Request { code, message, details } => json!({ "code": code, "details": details, "name": "RequestFailure", "message": message }),
                    ToolError::Raw(value) => value.clone(),
                    other => json!(other.message()),
                };
                status.insert("error".into(), value);
            }
            None => {}
        }
        Some(Value::Object(status))
    }

    /// The operation, if this transport is the one it was sent through and still serves its target.
    fn owned(&mut self, transport: &str, id: &str) -> Option<&mut Operation> {
        self.prune(now_ms());
        self.peer(transport).filter(|p| p.transport == transport)?;
        let target = self.operations.get(id).filter(|op| op.transport.as_deref() == Some(transport))?.target.clone();
        self.peer(&target).filter(|p| p.transport == transport)?;
        self.operations.get_mut(id)
    }

    fn settle(&mut self, transport: &str, id: &str, mut message: Obj, bytes: usize) -> &'static str {
        let now = now_ms();
        let observed = message.get("executionOutcome").and_then(Value::as_str).map(str::to_string);
        let error = message.remove("error").filter(|e| !e.is_null());
        let response = message.remove("response").unwrap_or(Value::Null);
        let Some(op) = self.owned(transport, id) else { return "unknown" };
        if op.settled() {
            return "already_settled";
        }
        let failed = handler_failed(&response);
        let result = match (error, &observed) {
            (None, _) => Ok(Arc::new(response)),
            (Some(error), None) => Err(ToolError::Raw(error)),
            (Some(error), Some(outcome)) => {
                let mut details = op.observations();
                details.remove("executionCompletedAt");
                if outcome == "success" || outcome == "error" {
                    details.insert("executionCompletedAt".into(), op.status.get("executionCompletedAt").cloned().unwrap_or(json!(now)));
                }
                details.extend(obj(json!({
                    "requestId": id, "targetPeerId": op.target, "stage": "response_delivery", "executionOutcome": outcome,
                    "outcome": if outcome == "not_executed" { "not_executed" } else { "unknown" },
                })));
                Err(ToolError::Request {
                    code: "studio_response_error".into(),
                    message: error.as_str().unwrap_or("Studio response failed").into(),
                    details,
                })
            }
        };
        let completed = match observed.as_deref() {
            Some(o @ ("unknown" | "not_executed")) => o,
            _ if result.is_ok() && failed => "error",
            Some(o) => o,
            None if result.is_err() => if op.field("executionOutcome") == "success" { "success" } else { "error" },
            None => "success",
        }
        .to_string();
        let bad = result.is_err() || failed || completed == "error" || completed == "not_executed";
        op.set("state", "settled");
        op.set("outcome", if bad { "error" } else { "success" });
        op.set("stage", "response_delivery");
        if completed == "success" || completed == "error" {
            op.status.entry("executionCompletedAt").or_insert(json!(now));
        } else {
            op.status.remove("executionCompletedAt");
        }
        op.set("executionOutcome", completed);
        op.set("settledAt", now);
        op.updated = now;
        op.result = Some(result);
        op.result_bytes = bytes;
        op.changed.notify_waiters();
        self.result_bytes += bytes;
        self.results.push_back(id.into());
        self.take_pending(id);
        self.cancellations.retain(|(_, cancelled, _)| cancelled != id);
        self.prune(now);
        "accepted"
    }
}

impl Bridge {
    pub fn new() -> Arc<Self> {
        Arc::new(Self { core: Mutex::default(), hashers: [RandomState::new(), RandomState::new()] })
    }
    /// A bridge that only knows the peers and groups in another server's /topology, to route calls sent through it.
    pub fn copy_of(topology: &Obj) -> Arc<Self> {
        let rows = |key: &str| topology.get(key).and_then(Value::as_array).into_iter().flatten();
        let text = |row: &Value, key: &str| row[key].as_str().map(str::to_string);
        let peers = rows("peers").filter_map(|p| {
            let id = text(p, "peerId")?;
            Some(Peer {
                transport: text(p, "transportPeerId").unwrap_or_else(|| id.clone()), id, instance: text(p, "instanceId")?, group: text(p, "multiplayerGroupId"),
                role: text(p, "role")?, place_id: p["placeId"].clone(), place_name: text(p, "placeName").unwrap_or_default(), place_key: text(p, "placeKey"),
                data_model_name: text(p, "dataModelName").unwrap_or_default(), is_running: p["isRunning"] == true, plugin_version: text(p, "pluginVersion").unwrap_or_default(),
                plugin_variant: text(p, "pluginVariant").unwrap_or_default(), last_activity: p["lastActivity"].as_u64().unwrap_or(0), connected_at: p["connectedAt"].as_u64().unwrap_or(0),
            })
        });
        let groups = rows("multiplayerGroups").filter_map(|g| {
            let instances = g["instanceIds"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect();
            Some(Group { id: text(g, "id")?, controller: text(g, "controllerInstanceId"), instances, created_at: g["createdAt"].as_u64().unwrap_or(0) })
        });
        let bridge = Self::new();
        *bridge.lock() = Core { peers: peers.collect(), groups: groups.collect(), ..Core::default() };
        bridge
    }
    fn lock(&self) -> MutexGuard<'_, Core> {
        self.core.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    // --- topology -------------------------------------------------------------------------------

    pub fn peers(&self) -> Vec<Peer> {
        self.lock().peers.clone()
    }
    pub fn peer(&self, id: &str) -> Option<Peer> {
        self.lock().peer(id).cloned()
    }
    pub fn groups(&self) -> Vec<Group> {
        self.lock().groups.clone()
    }
    pub fn scope(&self, instance_id: &str) -> Vec<Peer> {
        self.lock().scope(instance_id)
    }
    pub fn choices(&self) -> Value {
        self.lock().choices()
    }
    pub fn routing(&self, code: &'static str, message: impl Into<String>) -> ToolError {
        self.lock().routing(code, message.into())
    }
    pub fn resolve(&self, instance_id: Option<&str>, target: Option<&str>) -> Result<Resolved, ToolError> {
        self.lock().resolve(instance_id, target)
    }
    pub fn resolve_instance(&self, id: &str) -> Option<String> {
        self.lock().resolve_instance(id)
    }
    pub fn pending_count(&self) -> usize {
        self.lock().pending_count
    }
    pub fn socket_count(&self) -> usize {
        self.lock().sockets.len()
    }
    /// Every instance with its full peers, for /health, /status and /topology.
    pub fn instances_json(&self, peer_id: bool, transport: bool) -> Value {
        let core = self.lock();
        core.instances()
            .iter()
            .map(|(id, peers)| core.instance_json(id, peers, peers.iter().map(|p| p.json(peer_id, transport)).collect()))
            .collect()
    }

    pub fn record_rejection(&self, mut rejection: Obj, port: u16) -> bool {
        let mut core = self.lock();
        let same = |r: &Obj| r["peerId"] == rejection["peerId"] && r["instanceId"] == rejection["instanceId"];
        let known = core.rejections.iter().any(same);
        core.rejections.retain(|r| !same(r));
        let version = rejection["pluginVersion"].as_str().unwrap_or("").to_string();
        rejection.insert("serverVersion".into(), json!(crate::VERSION));
        rejection.insert("port".into(), json!(port));
        rejection.insert("rejectedAt".into(), json!(now_ms()));
        rejection.insert("hint".into(), json!(format!("Studio plugin v{version} ≠ server v{}; restart the MCP server that owns port {port} or reinstall the matching plugin.", crate::VERSION)));
        core.rejections.push(rejection);
        if core.rejections.len() > MAX_REJECTIONS {
            core.rejections.remove(0);
        }
        !known
    }
    pub fn rejections(&self) -> Vec<Obj> {
        let mut core = self.lock();
        let now = now_ms();
        core.rejections.retain(|r| now.saturating_sub(r["rejectedAt"].as_u64().unwrap_or(0)) <= REJECTION_TTL_MS);
        core.rejections.clone()
    }

    /// Adds or refreshes a peer and returns it with its assigned role.
    pub fn register(&self, mut peer: Peer) -> Result<Peer, RegisterError> {
        let mut core = self.lock();
        let fail = |code, message: String, existing: &Peer| Err(RegisterError { code, message, existing: existing.json(true, false) });
        let prior = core.peer(&peer.id).cloned();
        if let Some(prior) = prior.as_ref().filter(|p| p.instance != peer.instance || p.transport != peer.transport) {
            return fail("peer_identity_mismatch", format!("Peer \"{}\" is already registered to Instance \"{}\" through transport Peer \"{}\".", peer.id, prior.instance, prior.transport), prior);
        }
        peer.group = peer.group.or_else(|| core.group_of(&peer.instance)).or_else(|| prior.as_ref().and_then(|p| p.group.clone()));
        if let Some((group, conflict)) = peer.group.as_ref().and_then(|g| Some((g, core.group_conflict(&peer.instance, g)?))) {
            return fail("duplicate_scope_role", format!("Multiplayer Group \"{group}\" already has a Peer registered as \"{}\".", conflict.role), conflict);
        }
        let in_scope = |p: &&Peer| {
            p.id != peer.id && if peer.group.is_some() { p.group == peer.group } else { p.instance == peer.instance && p.group.is_none() }
        };
        if peer.role == "client" {
            let taken = |role: &str| core.peers.iter().filter(in_scope).any(|p| p.role == role);
            let kept = prior.as_ref().map(|p| p.role.clone()).filter(|r| is_client(r) && !taken(r));
            let role = kept.unwrap_or_else(|| (1..).map(|n| format!("client-{n}")).find(|r| !taken(r)).expect("an ordinal is free"));
            peer.role = role;
        }
        let others = || core.peers.iter().filter(|p| p.id != peer.id);
        let alias = others()
            .find(|p| p.group.is_some() && is_runtime(&p.role) && p.runtime_instance_id() == peer.instance)
            .or_else(|| others().find(|p| peer.group.is_some() && is_runtime(&peer.role) && p.instance == peer.runtime_instance_id()));
        if let Some(alias) = alias {
            return fail("instance_id_alias_collision", format!("Instance \"{}\" would make a grouped runtime Instance ID ambiguous.", peer.instance), alias);
        }
        if let Some(existing) = core.peers.iter().filter(in_scope).find(|p| p.role == peer.role) {
            let scope = peer.group.as_ref().map_or_else(|| format!("Instance \"{}\"", peer.instance), |g| format!("Multiplayer Group \"{g}\""));
            return fail("duplicate_scope_role", format!("{scope} already has a Peer registered as \"{}\".", peer.role), existing);
        }
        peer.last_activity = now_ms();
        peer.connected_at = prior.map_or(peer.last_activity, |p| p.connected_at);
        match core.peers.iter_mut().find(|p| p.id == peer.id) {
            Some(slot) => *slot = peer.clone(),
            None => core.peers.push(peer.clone()),
        }
        core.rejections.retain(|r| r["instanceId"] != json!(peer.instance));
        if let Some(group) = &peer.group {
            // The conflict check above already passed.
            let _ = core.attach_to_group(&peer.instance, group);
        }
        core.wake(&peer.transport);
        Ok(peer)
    }
    pub fn unregister(&self, peer_id: &str) {
        self.lock().unregister(peer_id);
    }
    pub fn unregister_instance(&self, instance: &str) -> Vec<Peer> {
        let mut core = self.lock();
        let matching: Vec<Peer> = core.peers.iter().filter(|p| p.instance == instance).cloned().collect();
        let removed = matching.iter().flat_map(|p| core.unregister(&p.id)).collect();
        core.detach_from_groups(instance, None);
        for group in matching.iter().filter(|p| is_runtime(&p.role)).filter_map(|p| p.group.as_ref()) {
            if !core.peers.iter().any(|p| p.group.as_ref() == Some(group) && is_runtime(&p.role)) {
                Self::drop_group(&mut core, group);
            }
        }
        removed
    }
    fn drop_group(core: &mut Core, id: &str) -> Option<Group> {
        let index = core.groups.iter().position(|g| g.id == id)?;
        for peer in core.peers.iter_mut().filter(|p| p.group.as_deref() == Some(id)) {
            peer.group = None;
        }
        Some(core.groups.remove(index))
    }
    pub fn create_group(&self, id: &str, controller: &str) -> Result<Group, String> {
        let mut core = self.lock();
        core.attach_to_group(controller, id)?;
        let group = core.groups.iter_mut().find(|g| g.id == id).expect("the group was just attached");
        group.controller = Some(controller.into());
        Ok(group.clone())
    }
    /// `Err` while runtime peers are still connected to the group.
    pub fn remove_group(&self, id: &str) -> Result<Option<Group>, ()> {
        let mut core = self.lock();
        if core.peers.iter().any(|p| p.group.as_deref() == Some(id) && is_runtime(&p.role)) {
            return Err(());
        }
        Ok(Self::drop_group(&mut core, id))
    }
    pub fn drop_stale_peers(&self) {
        let mut core = self.lock();
        let now = now_ms();
        let stale: Vec<String> = core
            .peers
            .iter()
            .filter(|p| !core.sockets.contains_key(&p.transport) && now.saturating_sub(p.last_activity) > STALE_PEER_MS)
            .map(|p| p.id.clone())
            .collect();
        for id in stale {
            core.unregister(&id);
        }
    }

    // --- sending requests -----------------------------------------------------------------------

    fn fingerprint(&self, target: &str, endpoint: &str, body: &str, identity: Option<&Value>) -> [u64; 2] {
        let identity = identity.map(Value::to_string);
        self.hashers.each_ref().map(|h| h.hash_one((target, endpoint, identity.is_some(), identity.as_deref().unwrap_or(body))))
    }
    /// Whether this operation was already admitted. An error when the id belongs to a different one.
    pub fn joins(&self, endpoint: &str, target: &str, id: &str, identity: &Value) -> Result<bool, ToolError> {
        let mut core = self.lock();
        core.prune(now_ms());
        match core.operations.get(id) {
            None => Ok(false),
            Some(op) if op.fingerprint == Some(self.fingerprint(target, endpoint, "", Some(identity))) => Ok(true),
            Some(op) => Err(Core::collision(id, op)),
        }
    }

    /// Queues a request, or finds the identical one already admitted under `operation_id`.
    pub fn submit(
        self: &Arc<Self>, endpoint: &str, data: &Value, target: &str, timeout_ms: u64, operation_id: Option<&str>, identity: Option<&Value>,
    ) -> Result<String, ToolError> {
        let id = operation_id.map_or_else(uuid, str::to_string);
        let refuse = |code: &str, message: String, details: Obj| Err(ToolError::Request { code: code.into(), message, details });
        if !valid_operation_id(&id) {
            return refuse("invalid_operation_id", "operationId must be a nonempty string of at most 128 characters".into(), queued_details(&id, target));
        }
        let body = data.to_string();
        // Only a caller-supplied id can be retried, so only that needs a fingerprint.
        let fingerprint = operation_id.map(|_| self.fingerprint(target, endpoint, &body, identity));
        let mut core = self.lock();
        let now = now_ms();
        core.prune(now);
        if let Some(existing) = core.operations.get(&id) {
            return if existing.fingerprint == fingerprint { Ok(id) } else { Err(Core::collision(&id, existing)) };
        }
        if body.len() > MAX_FRAME_BYTES - 4096 {
            let mut details = queued_details(&id, target);
            details.extend(obj(json!({ "bytes": body.len(), "limitBytes": MAX_FRAME_BYTES, "transportStage": "server_send" })));
            return refuse("request_too_large", format!("Request {id} is {} bytes at server_send; limit {MAX_FRAME_BYTES} bytes; queued; not_executed", body.len()), details);
        }
        if core.pending_count >= MAX_PENDING || core.pending_bytes + body.len() > MAX_FRAME_BYTES {
            let bytes = core.pending_bytes + body.len();
            let mut details = queued_details(&id, target);
            details.extend(obj(json!({ "bytes": bytes, "limitBytes": MAX_FRAME_BYTES })));
            return refuse("request_capacity_exceeded", format!("Request {id} rejected at admission: pending capacity exceeded ({}/{MAX_PENDING} requests, {bytes}/{MAX_FRAME_BYTES} bytes); queued; not_executed", core.pending_count), details);
        }
        let timeout_ms = timeout_ms.max(1);
        let timer = {
            let (bridge, id) = (Arc::downgrade(self), id.clone());
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(timeout_ms)).await;
                if let Some(bridge) = bridge.upgrade() {
                    bridge.lock().end_wait(&id, "timed_out", "Request timeout");
                }
            })
            .abort_handle()
        };
        core.pending_bytes += body.len();
        core.pending_count += 1;
        core.operations.insert(id.clone(), Operation {
            status: obj(json!({ "requestId": id, "targetPeerId": target, "queuedAt": now, "stage": "queued", "state": "pending", "outcome": "pending", "executionOutcome": "unknown" })),
            target: target.into(),
            fingerprint,
            transport: None,
            updated: now,
            pending: Some(Pending { endpoint: endpoint.into(), data: body, queued: now, timeout_ms, sent_to: None, timer: Some(timer) }),
            wait_failure: None,
            result: None,
            result_bytes: 0,
            changed: Arc::new(Notify::new()),
        });
        if let Some(transport) = core.peer(target).map(|p| p.transport.clone()) {
            core.wake(&transport);
        }
        Ok(id)
    }

    /// Sends a request and waits for Studio. With `end_with_caller`, dropping this future ends the request.
    pub async fn request(
        self: &Arc<Self>, endpoint: &str, data: &Value, target: &str, timeout_ms: u64, operation_id: Option<&str>, identity: Option<&Value>, end_with_caller: bool,
    ) -> Result<Arc<Value>, ToolError> {
        let id = self.submit(endpoint, data, target, timeout_ms, operation_id, identity)?;
        let mut guard = EndOnDrop(self, &id, end_with_caller);
        let result = self.settled(&id).await;
        guard.2 = false;
        result
    }
    /// Waits for the reply to a submitted request, or for its timeout.
    pub async fn settled(&self, id: &str) -> Result<Arc<Value>, ToolError> {
        let mut waited = false;
        loop {
            let changed = match self.lock().operations.get(id) {
                None => return plain(format!("Request {id} is no longer retained")),
                Some(op) if op.pending.is_some() => op.changed.clone().notified_owned(),
                Some(op) => return match (&op.wait_failure, waited) {
                    (Some(failure), true) => Err(failure.clone()),
                    _ => Core::replay(id, op),
                },
            };
            waited = true;
            changed.await;
        }
    }

    pub fn status(&self, id: &str) -> Option<Value> {
        let mut core = self.lock();
        core.prune(now_ms());
        core.status(id)
    }
    pub fn replay(&self, id: &str) -> Result<Arc<Value>, ToolError> {
        match self.lock().operations.get(id) {
            Some(op) => Core::replay(id, op),
            None => plain(format!("Request {id} is no longer retained")),
        }
    }
    /// The status, after waiting up to `wait_ms` while Studio could still settle the operation.
    pub async fn wait_status(&self, id: &str, wait_ms: u64) -> Option<Value> {
        let settled = async {
            loop {
                let changed = match self.lock().operations.get(id) {
                    // One that ended while queued was never sent, so no late answer can come.
                    Some(op) if !op.settled() && (op.pending.is_some() || op.transport.is_some()) => op.changed.clone().notified_owned(),
                    _ => return,
                };
                changed.await;
            }
        };
        if wait_ms > 0 {
            let _ = tokio::time::timeout(Duration::from_millis(wait_ms.min(MAX_WAIT_MS)), settled).await;
        }
        self.status(id)
    }

    // --- the Studio socket ----------------------------------------------------------------------

    pub fn issue_token(&self, peer_id: &str) -> Option<String> {
        let mut core = self.lock();
        if core.tokens.len() >= 256 && !core.tokens.contains_key(peer_id) {
            return None;
        }
        Some(core.tokens.entry(peer_id.into()).or_insert_with(|| random_hex(32)).clone())
    }
    pub fn token(&self, peer_id: &str) -> Option<String> {
        self.lock().tokens.get(peer_id).cloned()
    }
    pub fn open_socket(&self, transport: &str) -> Option<(u64, Arc<Notify>)> {
        let mut core = self.lock();
        if core.sockets.len() >= 64 && !core.sockets.contains_key(transport) {
            return None;
        }
        core.generation += 1;
        let (generation, wake, now) = (core.generation, Arc::new(Notify::new()), now_ms());
        let socket = Socket { generation, wake: wake.clone(), acks: VecDeque::new(), last_seen: now, close: None };
        if let Some(replaced) = core.sockets.insert(transport.into(), socket) {
            replaced.wake.notify_one();
        }
        for op in core.operations.values_mut().filter(|op| op.transport.as_deref() == Some(transport) && !op.settled()) {
            if op.status.contains_key("connectionLostAt") && !op.status.contains_key("connectionRestoredAt") {
                op.set("connectionRestoredAt", now);
            }
        }
        Self::touch(&mut core, transport);
        Some((generation, wake))
    }
    pub fn close_socket(&self, transport: &str, generation: u64) {
        let mut core = self.lock();
        if core.sockets.get(transport).is_none_or(|s| s.generation != generation) {
            return;
        }
        core.sockets.remove(transport);
        for op in core.operations.values_mut().filter(|op| op.transport.as_deref() == Some(transport) && !op.settled()) {
            op.set("connectionLostAt", now_ms());
            op.status.remove("connectionRestoredAt");
        }
    }
    pub fn request_close(&self, transport: &str, generation: u64, code: u16, reason: &str) {
        if let Some(socket) = self.lock().sockets.get_mut(transport).filter(|s| s.generation == generation) {
            socket.close.get_or_insert((code, reason.into()));
            socket.wake.notify_one();
        }
    }
    fn touch(core: &mut Core, transport: &str) {
        let now = now_ms();
        for peer in core.peers.iter_mut().filter(|p| p.transport == transport) {
            peer.last_activity = now;
        }
    }
    pub fn pong(&self, transport: &str, generation: u64) {
        let mut core = self.lock();
        if let Some(socket) = core.sockets.get_mut(transport).filter(|s| s.generation == generation) {
            socket.last_seen = now_ms();
            Self::touch(&mut core, transport);
        }
    }
    pub fn unanswered_for(&self, transport: &str) -> u64 {
        self.lock().sockets.get(transport).map_or(0, |s| now_ms().saturating_sub(s.last_seen))
    }

    /// The next frame for this socket: acknowledgements, status, cancellations, requests, heartbeat.
    pub fn next_frame(&self, transport: &str, generation: u64, delivery: &mut Delivery) -> Next {
        let mut guard = self.lock();
        let core = &mut *guard;
        let Some(socket) = core.sockets.get_mut(transport).filter(|s| s.generation == generation) else {
            return Next::Close(1012, "transport_replaced".into());
        };
        if let Some((code, reason)) = socket.close.clone() {
            return Next::Close(code, reason);
        }
        if let Some(ack) = socket.acks.pop_front() {
            return Next::Send(ack);
        }
        if std::mem::take(&mut delivery.status_due) {
            let peer = core.peer(transport);
            let status = json!({
                "kind": "status", "knownPeer": peer.is_some(), "mcpConnected": true, "serverVersion": crate::VERSION,
                "pluginVersion": peer.map(|p| &p.plugin_version), "pluginVariant": peer.map(|p| &p.plugin_variant),
            })
            .to_string();
            if status != delivery.last_status {
                delivery.last_status.clone_from(&status);
                return Next::Send(status);
            }
        }
        if let Some(index) = core.cancellations.iter().position(|(t, _, _)| t == transport) {
            let (_, id, reason) = core.cancellations.remove(index).expect("the index was just found");
            return Next::Send(json!({ "kind": "cancel", "requestId": id, "reason": reason }).to_string());
        }
        let outstanding = core.operations.values().filter(|op| op.pending.as_ref().is_some_and(|p| p.sent_to.as_deref() == Some(transport))).count();
        if outstanding < MAX_OUTSTANDING_PER_TRANSPORT && core.pending_count > outstanding {
            let next = core
                .operations
                .iter()
                .filter_map(|(id, op)| {
                    let pending = op.pending.as_ref().filter(|p| p.sent_to.is_none())?;
                    let peer = core.peers.iter().find(|p| p.id == op.target && p.transport == transport)?;
                    Some((pending.queued, id, peer))
                })
                .min_by_key(|(queued, _, _)| *queued)
                .map(|(_, id, peer)| (id.clone(), peer.role.clone()));
            if let Some((id, role)) = next {
                let now = now_ms();
                let op = core.operations.get_mut(&id).expect("the operation was just found");
                op.transport = Some(transport.into());
                op.set("stage", "dispatched");
                op.set("dispatchedAt", now);
                op.updated = now;
                let pending = op.pending.as_mut().expect("the operation is pending");
                pending.sent_to = Some(transport.into());
                let remaining = pending.timeout_ms.saturating_sub(now.saturating_sub(pending.queued)).max(1);
                return Next::Send(format!(
                    r#"{{"kind":"request","requestId":{},"peerId":{},"target":{},"endpoint":{},"data":{},"remainingMs":{remaining}}}"#,
                    json!(id), json!(op.target), json!(role), json!(pending.endpoint), pending.data
                ));
            }
        }
        if std::mem::take(&mut delivery.heartbeat_due) {
            return Next::Send(json!({ "kind": "heartbeat", "timestamp": now_ms() }).to_string());
        }
        Next::Idle
    }

    /// Handles one text frame from Studio. `Err` is the close code and reason for a broken peer.
    pub fn receive(&self, transport: &str, generation: u64, text: &str) -> Result<(), (u16, &'static str)> {
        let Ok(value) = parse(text.as_bytes()) else { return Err((1007, "invalid_json")) };
        let mut message = obj(value);
        let kind = message.get("kind").and_then(Value::as_str).unwrap_or("").to_string();
        let mut core = self.lock();
        if core.sockets.get(transport).is_none_or(|s| s.generation != generation) {
            return Ok(());
        }
        if kind == "disconnect" {
            core.unregister(transport);
            return Ok(());
        }
        let id = message.get("requestId").and_then(Value::as_str).filter(|id| !id.is_empty() && id.len() <= 1024).map(str::to_string);
        let (Some(id), "response" | "progress") = (id, kind.as_str()) else { return Err((1008, "invalid_response")) };
        let outcome = message.get(if kind == "progress" { "outcome" } else { "executionOutcome" });
        let valid = outcome.is_none_or(|o| matches!(o.as_str(), Some("success" | "error" | "not_executed" | "unknown")));
        if !valid {
            return Ok(());
        }
        if kind == "progress" {
            let outcome = outcome.and_then(Value::as_str).map(str::to_string);
            let phase = message.get("phase").and_then(Value::as_str).unwrap_or("");
            if let Some(op) = core.owned(transport, &id).filter(|op| !op.settled() && op.field("stage") != "response_delivery") {
                let now = now_ms();
                if phase == "executing" && op.field("stage") == "dispatched" {
                    op.set("stage", "executing");
                    op.set("executionStartedAt", now);
                } else if phase == "response_delivery" {
                    op.set("stage", "response_delivery");
                    if matches!(outcome.as_deref(), Some("success" | "error")) {
                        op.set("executionCompletedAt", now);
                    }
                    op.set("executionOutcome", outcome.unwrap_or_else(|| "unknown".into()));
                }
                op.updated = now;
            }
        } else {
            // A null executionOutcome never passes the check above, so a present one is meaningful.
            message.remove("kind");
            let disposition = core.settle(transport, &id, message, text.len());
            let socket = core.sockets.get_mut(transport).expect("the socket was just checked");
            if socket.acks.len() >= MAX_ACKS {
                return Err((1013, "ack_backpressure"));
            }
            socket.acks.push_back(json!({ "kind": "ack", "requestId": id, "disposition": disposition }).to_string());
        }
        Self::touch(&mut core, transport);
        core.wake(transport);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_half_characters_like_javascript() {
        let read = |json: &str| parse(json.as_bytes()).ok().map(|v| v.to_string());
        for (json, expected) in [
            (r#"["\ud83d"]"#, "[\"\u{fffd}\"]"),
            (r#"["\ude00a","\ud83d\ud83d\ude00\n"]"#, "[\"\u{fffd}a\",\"\u{fffd}\u{1f600}\\n\"]"),
            // An escaped backslash before the letters: nothing to repair.
            (r#"["\\ud83d","\ud83d"]"#, "[\"\\\\ud83d\",\"\u{fffd}\"]"),
        ] {
            assert_eq!(read(json).as_deref(), Some(expected), "{json}");
        }
        for broken in [r#"["\ud8"#, "[\"\\", "[\"\\\u{e9}", "{", ""] {
            assert_eq!(read(broken), None);
        }
        assert_eq!(parse(b"[\"\xff\"]").unwrap(), json!(["\u{fffd}"]));
    }
}
