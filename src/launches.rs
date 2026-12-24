//! manage_instance: starts, watches and closes Studio windows. Every launch is one JSON file in a folder that all
//! servers on this computer share, the original included, so any of them can find and close it.

use crate::App;
use crate::bridge::{Obj, Peer, ToolError, now_ms, obj, plain, uuid};
use crate::processes::{self, Exact, Leash, Process};
use crate::tools::{Reply, done, iso_time, text};
use regex_lite::Regex;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::time::{Duration, SystemTime};

const LOCK_TIMEOUT_MS: u64 = 15_000;
const LOCK_STALE: Duration = Duration::from_secs(10);
const DAY_MS: u64 = 24 * 60 * 60 * 1000;
/// One missing process list entry proves nothing. Two, this far apart, do.
const EXIT_GRACE_MS: u64 = 5_000;
const WATCH_EVERY: Duration = Duration::from_secs(5);
const COMPLETE_WITHIN_MS: u64 = 3 * 60_000;
const NOT_CONNECTED: &str = "Studio launched, but the MCP plugin did not connect before timeout.";
const BASEPLATE: &[u8] = include_bytes!("../assets/Baseplate.rbxl");

/// A launch that its caller has not completed yet.
struct Gate {
    /// Until the caller authorizes it, Studio exists but has not run.
    suspended: Option<Leash>,
    expires_at: u64,
}

#[derive(Default)]
pub struct Launches {
    turn: tokio::sync::Mutex<()>,
    gates: Mutex<HashMap<String, Gate>>,
    watching: AtomicBool,
}

impl Launches {
    fn gates(&self) -> MutexGuard<'_, HashMap<String, Gate>> {
        self.gates.lock().unwrap_or_else(|p| p.into_inner())
    }
}

// --- the shared register --------------------------------------------------------------------------

fn folder() -> PathBuf {
    if let Some(dir) = crate::env("ROBLOXSTUDIO_MCP_MANAGED_INSTANCE_REGISTRY_DIR") {
        return dir.into();
    }
    let base = |name: &str, rest: &str| std::env::var_os(name).map(|dir| PathBuf::from(dir).join(rest));
    let base = if cfg!(windows) { base("LOCALAPPDATA", "") } else if cfg!(target_os = "macos") { base("HOME", "Library/Application Support") } else { base("HOME", ".local/state") };
    base.unwrap_or_default().join("robloxstudio-mcp").join("managed-instances").join("v1")
}

fn number(record: &Obj, key: &str) -> Option<u64> {
    record.get(key).and_then(Value::as_u64)
}
fn put(record: &mut Obj, key: &str, value: impl Into<Value>) {
    record.insert(key.into(), value.into());
}
fn is_open(record: &Obj) -> bool {
    !record.contains_key("closedAt")
}
fn is_record(value: &Value) -> bool {
    value["version"] == 1 && ["recordId", "source", "exe", "bootId"].iter().all(|k| value[*k].is_string()) && value["args"].is_array() && value["launchedAt"].is_number()
}
fn exact(record: &Obj) -> Option<Exact> {
    Some(Exact { id: process_id(record)? as u32, started: text(record, "nativeProcessStartedAt")?.parse().ok()? })
}
fn process_id(record: &Obj) -> Option<u64> {
    number(record, "nativeProcessId").or_else(|| number(record, "spawnPid"))
}

fn files(dir: &Path) -> Vec<(PathBuf, Option<Value>)> {
    let names = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|f| f.path()).filter(|p| p.extension().is_some_and(|e| e == "json"));
    names.filter_map(|path| std::fs::read(&path).ok().map(|bytes| (path, serde_json::from_slice(&bytes).ok()))).collect()
}
/// Every launch on record. Files are replaced in one step, so reading them needs no lock.
fn records() -> Vec<Obj> {
    files(&folder()).into_iter().filter_map(|(_, value)| value.filter(is_record)).map(obj).collect()
}
/// The newest record that has this value, an open one first.
fn find(records: &[Obj], key: &str, value: &str) -> Option<Obj> {
    records.iter().filter(|r| text(r, key) == Some(value)).max_by_key(|r| (is_open(r), number(r, "launchedAt"))).cloned()
}

/// The exact process of an open launch that `instance` belongs to. `None` when no server here started it.
pub fn edit_process(instance: &str) -> Option<Result<Exact, &'static str>> {
    let record = find(&records(), "instanceId", instance).filter(is_open).filter(|r| process_id(r).is_some())?;
    Some(exact(&record).ok_or("The managed edit Studio has no recorded process creation time."))
}

/// The register while this process may change it. The original server takes the same lock.
struct Register {
    dir: PathBuf,
    token: String,
    _here: MutexGuard<'static, ()>,
}

impl Register {
    fn open() -> Result<Self, String> {
        static HERE: Mutex<()> = Mutex::new(());
        let here = HERE.lock().unwrap_or_else(|p| p.into_inner());
        let (dir, token, until) = (folder(), uuid(), now_ms() + LOCK_TIMEOUT_MS);
        let failed = |e: std::io::Error| format!("Cannot use the managed instance registry {}: {e}", dir.display());
        std::fs::create_dir_all(&dir).map_err(failed)?;
        let lock = dir.join(".lock");
        loop {
            let error = match std::fs::create_dir(&lock) {
                Ok(()) => match std::fs::write(lock.join("owner.json"), json!({ "pid": std::process::id(), "token": token, "createdAt": now_ms() }).to_string() + "\n") {
                    Ok(()) => return Ok(Self { dir, token, _here: here }),
                    Err(error) => {
                        let _ = std::fs::remove_dir_all(&lock);
                        return Err(failed(error));
                    }
                },
                Err(error) => error,
            };
            // Windows refuses access to a folder that is just being removed.
            if !matches!(error.kind(), std::io::ErrorKind::AlreadyExists | std::io::ErrorKind::PermissionDenied) {
                return Err(failed(error));
            }
            let (owner, age) = (lock_owner(&lock), lock.metadata().and_then(|m| m.modified()).ok().and_then(|at| at.elapsed().ok()));
            let abandoned = match &owner {
                // Inside this process HERE decides, so a lock with this id is left over from an earlier process.
                Some((pid, _)) => *pid == std::process::id() || !processes::is_alive(*pid),
                None => age.is_some_and(|age| age > LOCK_STALE),
            };
            // Another waiter may have replaced the abandoned lock in the meantime.
            if abandoned && lock_owner(&lock) == owner {
                let _ = std::fs::remove_dir_all(&lock);
            }
            if now_ms() > until {
                return Err(format!("Timed out waiting for managed instance registry lock: {}", lock.display()));
            }
            std::thread::sleep(Duration::from_millis(if abandoned { 1 } else { 25 }));
        }
    }

    fn write(&self, record: &Obj) -> Result<(), String> {
        let id = text(record, "recordId").unwrap_or_default();
        let temporary = self.dir.join(format!("{id}.{}.tmp", std::process::id()));
        let save = || {
            let mut file = std::fs::File::create(&temporary)?;
            std::io::Write::write_all(&mut file, format!("{:#}\n", json!(record)).as_bytes())?;
            file.sync_all()?;
            std::fs::rename(&temporary, self.dir.join(format!("{id}.json")))
        };
        save().map_err(|e| format!("Cannot write the record of Studio launch {id}: {e}"))
    }

    /// Diagnostics, kept for two days.
    fn log(&self, event: &str, record: &Obj, reason: &str, action: &str) {
        let mut line = obj(json!({ "ts": iso_time(now_ms()), "event": event }));
        for key in ["recordId", "instanceId", "source"] {
            line.extend(record.get(key).map(|v| (key.to_string(), v.clone())));
        }
        put(&mut line, "reason", reason);
        put(&mut line, "action", action);
        let file = self.dir.join(format!("events-{}.jsonl", &iso_time(now_ms())[..10]));
        let _ = std::fs::OpenOptions::new().create(true).append(true).open(file).and_then(|mut f| std::io::Write::write_all(&mut f, format!("{}\n", json!(line)).as_bytes()));
    }

    fn remove_old_logs(&self) {
        let oldest = iso_time(now_ms() - 2 * DAY_MS)[..10].to_string();
        for entry in std::fs::read_dir(&self.dir).into_iter().flatten().flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.strip_prefix("events-").and_then(|n| n.strip_suffix(".jsonl")).is_some_and(|date| date.len() == 10 && date < oldest.as_str()) {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
}

impl Drop for Register {
    fn drop(&mut self) {
        let lock = self.dir.join(".lock");
        if lock_owner(&lock).is_some_and(|(_, token)| token == self.token) {
            let _ = std::fs::remove_dir_all(lock);
        }
    }
}

fn lock_owner(lock: &Path) -> Option<(u32, String)> {
    let owner: Value = serde_json::from_slice(&std::fs::read(lock.join("owner.json")).ok()?).ok()?;
    Some((owner["pid"].as_u64()? as u32, owner["token"].as_str()?.into()))
}

// --- baseplate copies -----------------------------------------------------------------------------

fn baseplates() -> PathBuf {
    std::env::temp_dir().join("robloxstudio-mcp-baseplates")
}

/// The id of the server that made this baseplate copy, if the name is one of ours.
fn baseplate_owner(name: &str) -> Option<u32> {
    static NAME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^Baseplate-(\d+)-\d+\.rbxl(?:\.lock)?$").unwrap());
    NAME.captures(name)?[1].parse().ok()
}

fn new_baseplate() -> Result<String, String> {
    let dir = baseplates();
    let failed = |e: std::io::Error| format!("Cannot write a baseplate in {}: {e}", dir.display());
    std::fs::create_dir_all(&dir).map_err(failed)?;
    // Copies stay behind when Studio still holds them at its end, or when a server is stopped.
    for entry in std::fs::read_dir(&dir).map_err(failed)?.flatten() {
        let Some(owner) = baseplate_owner(&entry.file_name().to_string_lossy()) else { continue };
        let old = entry.metadata().and_then(|m| m.modified()).ok().and_then(|at| SystemTime::now().duration_since(at).ok()).is_some_and(|age| age.as_millis() as u64 > DAY_MS);
        if old && (owner == std::process::id() || !processes::is_alive(owner)) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
    let file = dir.join(format!("Baseplate-{}-{}.rbxl", std::process::id(), now_ms()));
    std::fs::write(&file, BASEPLATE).map_err(failed)?;
    Ok(file.to_string_lossy().into_owned())
}

/// Removes the copy made for this launch. Studio may hold it for a moment; then a later launch removes it.
fn remove_baseplate(source: &str, file: Option<&str>) {
    let Some(file) = file.filter(|_| source == "baseplate").map(Path::new) else { return };
    if file.parent() == Some(&baseplates()) && file.file_name().is_some_and(|n| baseplate_owner(&n.to_string_lossy()).is_some()) {
        let _ = std::fs::remove_file(file);
        let _ = std::fs::remove_file(format!("{}.lock", file.display()));
    }
}

// --- watching -------------------------------------------------------------------------------------

type Snapshot = Result<Vec<Process>, String>;

enum Seen {
    Running,
    Missing,
    /// Windows gave the id to another process.
    Replaced,
    Unknown(String),
}

fn seen(record: &Obj, processes: &Snapshot) -> Seen {
    let all = match processes {
        Ok(all) => all,
        Err(error) => return Seen::Unknown(error.clone()),
    };
    let Some(id) = process_id(record) else { return Seen::Running };
    let started = text(record, "nativeProcessStartedAt");
    match all.iter().find(|p| u64::from(p.id) == id) {
        None => Seen::Missing,
        Some(process) if started.is_some_and(|at| at != process.started.to_string()) => Seen::Replaced,
        Some(_) => Seen::Running,
    }
}

/// Writes down what was seen at `at`. True when the process has certainly ended.
fn note(record: &mut Obj, seen: &Seen, at: u64) -> bool {
    let before = number(record, "lastProcessObservationAt");
    if before.is_some_and(|before| at < before) {
        return false;
    }
    put(record, "lastProcessObservationAt", at);
    if !matches!(seen, Seen::Unknown(_)) {
        put(record, "lastSuccessfulProcessObservationAt", at);
        record.shift_remove("lastProcessObservationError");
    }
    let known = match seen {
        Seen::Missing | Seen::Replaced => {
            let fresh = text(record, "processObservationStatus") != Some("not_running") || before != Some(at);
            put(record, "processObservationStatus", "not_running");
            let misses = number(record, "consecutiveConfirmedMisses").unwrap_or(0) + u64::from(fresh);
            put(record, "consecutiveConfirmedMisses", misses);
            let first = number(record, "firstConfirmedMissAt").unwrap_or(at);
            put(record, "firstConfirmedMissAt", first);
            return matches!(seen, Seen::Replaced) || (fresh && misses >= 2 && at - first >= EXIT_GRACE_MS);
        }
        Seen::Running => "running",
        Seen::Unknown(error) => {
            put(record, "lastProcessObservationError", error.as_str());
            "unknown"
        }
    };
    put(record, "processObservationStatus", known);
    put(record, "consecutiveConfirmedMisses", 0);
    record.shift_remove("firstConfirmedMissAt");
    false
}

/// Marks a launch as over and lets go of everything kept for it.
fn end(app: &App, record: &mut Obj, reason: Option<&str>) {
    let now = now_ms();
    for key in ["exitedAt", "closedAt", "lastProcessObservationAt", "lastSuccessfulProcessObservationAt"] {
        put(record, key, now);
    }
    if text(record, "state") != Some("failed") {
        put(record, "state", "exited");
    }
    put(record, "processObservationStatus", "not_running");
    record.shift_remove("lastProcessObservationError");
    if let Some(reason) = reason {
        put(record, "failureReason", reason);
    }
    app.launches.gates().remove(text(record, "recordId").unwrap_or_default());
    remove_baseplate(text(record, "source").unwrap_or_default(), text(record, "localPlaceFile"));
}

fn fail(record: &mut Obj, reason: &str) {
    put(record, "state", "failed");
    put(record, "failedAt", now_ms());
    put(record, "failureReason", reason);
}

/// Whether the plugin that reports this place can belong to the launch.
fn opens(record: &Obj, place_id: &Value, names: [Option<&str>; 2]) -> bool {
    match (text(record, "source"), text(record, "localPlaceFile")) {
        (Some("published_place"), _) => record.get("placeId").is_some_and(|id| id.as_u64() == crate::cloud::whole(place_id)),
        (Some("baseplate" | "local_file"), Some(file)) => {
            let file = Path::new(file).file_name().map(|n| n.to_string_lossy());
            file.is_some_and(|file| names.contains(&Some(&*file)))
        }
        _ => true,
    }
}

/// A launch whose server ended before the launch was completed. Nobody else can resume it.
fn is_orphan(app: &App, record: &Obj) -> bool {
    let Some(owner) = number(record, "ownerPid") else { return false };
    let released = matches!(text(record, "processAuthorizationState"), None | Some("released"));
    let here = owner == u64::from(std::process::id());
    let held = app.launches.gates().contains_key(text(record, "recordId").unwrap_or_default());
    !released && !held && (here || !processes::is_alive(owner as u32))
}

/// Brings every record up to date with the running processes and connected plugins, and returns all of them
/// together with the ones that need something ended.
fn sweep(app: &App) -> Result<(Vec<Obj>, Vec<(Obj, &'static str)>), String> {
    let (at, processes) = (now_ms(), processes::studio_processes());
    let register = Register::open()?;
    register.remove_old_logs();
    let (mut kept, mut ending) = (vec![], vec![]);
    for (path, value) in files(&register.dir) {
        // A newer server may know more than this one.
        if value.as_ref().is_some_and(|v| v["version"].as_f64().is_some_and(|version| version > 1.0)) {
            continue;
        }
        let Some(mut record) = value.as_ref().filter(|v| is_record(v)).cloned().map(obj) else {
            let _ = std::fs::remove_file(path);
            register.log("registry_pruned_malformed_record", &Obj::new(), if value.is_some() { "invalid_shape" } else { "parse_error" }, "deleted_record");
            continue;
        };
        if let Some(over) = number(&record, "closedAt").or(number(&record, "exitedAt")) {
            if at.saturating_sub(over) > DAY_MS {
                let _ = std::fs::remove_file(path);
                register.log("registry_pruned_terminal_record", &record, "terminal_retention_expired", "deleted_record");
            } else {
                kept.push(record);
            }
            continue;
        }
        if !text(&record, "bootId").is_some_and(processes::is_this_boot) {
            let reason = text(&record, "failureReason").unwrap_or("Studio process belongs to a previous host boot.").to_string();
            end(app, &mut record, Some(&reason));
            register.log("registry_marked_previous_boot_exited", &record, "boot_id_changed", "marked_exited_and_cleaned_baseplate");
        } else {
            let seen = seen(&record, &processes);
            if note(&mut record, &seen, at) {
                let replaced = matches!(seen, Seen::Replaced);
                let reason = match (replaced, record.contains_key("instanceId")) {
                    (true, _) => "Studio process identity changed; the retained PID was not reused.",
                    (false, true) => "Studio process exited.",
                    (false, false) => "Studio process exited before the MCP plugin connected.",
                };
                end(app, &mut record, Some(reason));
                register.log("registry_marked_process_exited", &record, if replaced { "identity_mismatch" } else { "pid_not_running" }, "marked_exited_and_cleaned_baseplate");
            } else if is_orphan(app, &record) {
                if matches!(seen, Seen::Running) {
                    ending.push((record.clone(), "Orphaned unreleased Studio launch was stopped after its broker owner exited."));
                }
            } else if app.launches.gates().get(text(&record, "recordId").unwrap_or_default()).is_some_and(|gate| at >= gate.expires_at) {
                ending.push((record.clone(), "Carbon did not complete Studio launch ownership transfer before timeout."));
            }
        }
        register.write(&record)?;
        kept.push(record);
    }
    connect(app, &register, &mut kept)?;
    Ok((kept, ending))
}

/// Joins launches to the plugins that connected since, and gives up on those that took too long.
fn connect(app: &App, register: &Register, records: &mut [Obj]) -> Result<(), String> {
    let mut taken: Vec<String> = records.iter().filter(|r| is_open(r)).filter_map(|r| text(r, "instanceId").map(str::to_string)).collect();
    let peers = app.bridge.peers();
    let mut waiting: Vec<&mut Obj> = records.iter_mut().filter(|r| is_open(r) && text(r, "state") == Some("launching") && !r.contains_key("instanceId")).collect();
    waiting.sort_by_key(|r| number(r, "launchedAt"));
    for record in waiting {
        let from = number(record, "launchedAt").unwrap_or(0).saturating_sub(1_000);
        let fits = |p: &&Peer| p.role == "edit" && p.connected_at >= from && !taken.contains(&p.instance) && opens(record, &p.place_id, [Some(&p.place_name), Some(&p.data_model_name)]);
        if let Some(peer) = peers.iter().filter(fits).max_by_key(|p| p.connected_at) {
            put(record, "instanceId", peer.instance.as_str());
            put(record, "state", "connected");
            put(record, "attachedAt", now_ms());
            taken.push(peer.instance.clone());
        } else if number(record, "connectionDeadlineAt").is_some_and(|until| now_ms() >= until) {
            fail(record, NOT_CONNECTED);
        } else {
            continue;
        }
        register.write(record)?;
    }
    Ok(())
}

async fn blocking<T: Send + 'static>(app: &Arc<App>, work: impl FnOnce(&App) -> Result<T, String> + Send + 'static) -> Result<T, String> {
    let app = app.clone();
    tokio::task::spawn_blocking(move || work(&app)).await.unwrap_or_else(|e| Err(e.to_string()))
}

/// Every record, up to date.
async fn refresh(app: &Arc<App>) -> Result<Vec<Obj>, String> {
    let (mut records, ending) = blocking(app, sweep).await?;
    for (record, reason) in ending {
        let ended = give_up(app, &record, reason).await?;
        records.iter_mut().filter(|r| r["recordId"] == ended["recordId"]).for_each(|r| *r = ended.clone());
    }
    Ok(records)
}

/// Changes the current version of a record.
async fn change(app: &Arc<App>, record: &Obj, edit: impl FnOnce(&App, &mut Obj) + Send + 'static) -> Result<Obj, String> {
    let old = record.clone();
    blocking(app, move |app| {
        let register = Register::open()?;
        let mut record = find(&records(), "recordId", text(&old, "recordId").unwrap_or_default()).unwrap_or(old);
        edit(app, &mut record);
        register.write(&record).map(|()| record)
    })
    .await
}

/// Ends a launch that was never completed, and marks it as failed.
async fn give_up(app: &Arc<App>, record: &Obj, reason: &str) -> Result<Obj, String> {
    let gate = app.launches.gates().remove(text(record, "recordId").unwrap_or_default());
    let ended = match (gate.and_then(|gate| gate.suspended), exact(record)) {
        (Some(suspended), _) => blocking(app, |_| suspended.abort()).await,
        (None, Some(process)) => processes::close_studio(process).await,
        (None, None) => Err("it has no exact process identity".into()),
    };
    let reason = reason.to_string();
    change(app, record, move |app, record| match ended {
        Ok(()) => {
            fail(record, &reason);
            end(app, record, None);
        }
        Err(error) => fail(record, &format!("{reason} Exact process cleanup also failed: {error}")),
    })
    .await
}

/// Keeps the records of this process up to date while it has open ones.
fn watch(app: &Arc<App>) {
    if app.launches.watching.swap(true, Ordering::AcqRel) {
        return;
    }
    let app = app.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(WATCH_EVERY).await;
            // Launches take the same turn, so none can start between this look and the end of the watch.
            let _turn = app.launches.turn.lock().await;
            let here = |r: &Obj| is_open(r) && number(r, "ownerPid") == Some(u64::from(std::process::id()));
            match refresh(&app).await {
                Ok(records) if !records.iter().any(here) => return app.launches.watching.store(false, Ordering::Release),
                Ok(_) => {}
                Err(error) => eprintln!("[studio] Could not update the Studio launches: {error}"),
            }
        }
    });
}

// --- closing --------------------------------------------------------------------------------------

/// Closes the Studio of this launch and its test windows. The status is "already_closed" when it had ended by itself.
async fn close(app: &Arc<App>, record: &Obj) -> Result<(Obj, &'static str), String> {
    if !is_open(record) {
        return Ok((record.clone(), "already_closed"));
    }
    let Some(id) = process_id(record) else {
        return Err(format!("Cannot close {} because its process id was not detected.", text(record, "instanceId").unwrap_or("Studio launch")));
    };
    let suspended = app.launches.gates().get_mut(text(record, "recordId").unwrap_or_default()).and_then(|gate| gate.suspended.take());
    let mut status = "closed";
    if let Some(suspended) = suspended {
        blocking(app, |_| suspended.abort()).await?;
    } else {
        match seen(record, &processes::studio_processes()) {
            Seen::Unknown(error) => return Err(format!("Cannot verify the managed Studio process because process observation failed: {error}")),
            Seen::Running => match exact(record) {
                Some(process) => processes::close_studio(process).await?,
                None => return Err(format!("Cannot stop Studio process {id} without its creation time.")),
            },
            Seen::Missing | Seen::Replaced => status = "already_closed",
        }
    }
    let record = change(app, record, |app, record| end(app, record, None)).await?;
    Ok((record, status))
}

/// Twice, because a plugin that is just closing can register once more.
async fn disconnect(app: &App, instance: Option<&str>) {
    let Some(instance) = instance else { return };
    app.bridge.unregister_instance(instance);
    tokio::time::sleep(Duration::from_millis(500)).await;
    app.bridge.unregister_instance(instance);
}

// --- the tool -------------------------------------------------------------------------------------

/// A Studio that connected but was refused explains a missing connection better than "timed out".
fn failure_reason(app: &App, record: &Obj) -> Option<String> {
    let reason = text(record, "failureReason")?;
    let from = number(record, "launchedAt").unwrap_or(0).saturating_sub(1_000);
    let refused = app.bridge.rejections().into_iter().filter(|_| reason == NOT_CONNECTED).rfind(|r| {
        text(r, "role") == Some("edit") && number(r, "rejectedAt").is_some_and(|at| at >= from) && opens(record, r.get("placeId").unwrap_or(&Value::Null), [text(r, "placeName"), text(r, "dataModelName")])
    });
    Some(refused.map_or_else(|| reason.to_string(), |r| format!("Studio connected but was rejected: {}", text(&r, "hint").unwrap_or_default())))
}

fn status(app: &App, record: &Obj) -> Obj {
    let field = |key: &str| record.get(key).cloned().unwrap_or(Value::Null);
    let time = |key: &str| number(record, key).filter(|at| *at > 0).map(iso_time);
    let mut roles: Vec<String> = app.bridge.peers().into_iter().filter(|p| text(record, "instanceId") == Some(&p.instance)).map(|p| p.role).collect();
    roles.sort();
    let authorization = text(record, "processAuthorizationState").unwrap_or("released");
    let observed = text(record, "processObservationStatus").unwrap_or("unknown");
    let running = match observed {
        _ if !is_open(record) || record.contains_key("exitedAt") => Some(false),
        "running" => Some(true),
        "not_running" => Some(false),
        _ => None,
    };
    let state = text(record, "state").unwrap_or(if !is_open(record) { "exited" } else if record.contains_key("instanceId") { "connected" } else { "launching" });
    let mut out = obj(json!({
        "launch_id": field("recordId"), "instance_id": field("instanceId"), "managed": true, "state": state, "pid": process_id(record),
        "process_started_at_file_time": field("nativeProcessStartedAt"), "process_authorized": authorization != "pending", "process_ownership_released": authorization == "released",
        "process_observation_status": observed, "last_process_observation_at": time("lastProcessObservationAt"),
        "last_successful_process_observation_at": time("lastSuccessfulProcessObservationAt"), "last_process_observation_error": field("lastProcessObservationError"),
        "consecutive_confirmed_misses": number(record, "consecutiveConfirmedMisses").unwrap_or(0), "source": field("source"), "local_place_file": field("localPlaceFile"),
        "studio_working_directory": field("studioWorkingDirectory"), "place_id": field("placeId"), "place_version": field("placeVersion"),
        "launched_at": time("launchedAt"), "connected_at": time("attachedAt"), "failed_at": time("failedAt"), "exited_at": time("exitedAt"),
        "exit_code": field("exitCode"), "failure_reason": failure_reason(app, record), "connected": !roles.is_empty(), "roles": roles,
    }));
    out.retain(|_, value| !value.is_null());
    put(&mut out, "process_running", running);
    out
}

fn with(mut body: Obj, more: Value) -> Reply {
    body.extend(obj(more));
    done(body)
}
fn closed(app: &App, record: &Obj, status_text: &str) -> Reply {
    let message = if status_text == "already_closed" { "Studio instance was already closed." } else { "Studio instance closed." };
    with(status(app, record), json!({ "close_status": status_text, "message": message }))
}

fn positive(args: &Obj, key: &str) -> Result<u64, ToolError> {
    match args.get(key).and_then(Value::as_f64).filter(|n| *n > 0.0) {
        Some(n) => Ok(n as u64),
        None => plain(format!("{key} must be a positive number.")),
    }
}

async fn place_versions(args: &Obj) -> Reply {
    if crate::cloud::api_key().is_none() {
        return done(json!({ "error": "ROBLOX_OPEN_CLOUD_API_KEY is required to list place versions." }));
    }
    let place = positive(args, "place_id")?;
    let size = match args.get("max_page_size") {
        None | Some(Value::Null) => 10.0,
        Some(size) => size.as_f64().ok_or_else(|| ToolError::Plain("max_page_size must be a finite number.".into()))?,
    };
    let mut query = vec![("maxPageSize", (size.trunc().clamp(1.0, 50.0) as u64).to_string())];
    query.extend(text(args, "page_token").map(|token| ("pageToken", token.to_string())));
    let page = crate::cloud::get(&format!("/assets/v1/assets/{place}/versions"), &query).await?;
    let version = |v: &Value| {
        let number = v["path"].as_str().and_then(|p| p.rsplit_once("/versions/")).and_then(|(_, n)| n.parse::<u64>().ok());
        let mut row = obj(json!({ "version": number, "created_at": v["createTime"], "path": v["path"], "moderation_state": v["moderationResult"]["moderationState"] }));
        row.retain(|_, value| !value.is_null());
        row
    };
    let mut body = obj(json!({ "versions": page["assetVersions"].as_array().into_iter().flatten().map(version).collect::<Vec<_>>() }));
    body.extend(page.get("nextPageToken").filter(|t| t.as_str() != Some("")).map(|t| ("next_page_token".to_string(), t.clone())));
    done(body)
}

async fn universe_of(place: u64) -> Result<u64, ToolError> {
    let url = crate::web::at(&format!("https://apis.roblox.com/universes/v1/places/{place}/universe"));
    let failed = |e: reqwest::Error| ToolError::Plain(format!("Could not resolve the universe for place_id {place}: {e}"));
    let response = crate::web::client().get(url).timeout(Duration::from_secs(30)).send().await.map_err(failed)?;
    let (status, body) = (response.status(), response.text().await.map_err(failed)?);
    if !status.is_success() {
        return plain(format!("Could not resolve the universe for place_id {place} ({}): {body}", status.as_u16()));
    }
    let universe = serde_json::from_str::<Value>(&body).ok().and_then(|v| v["universeId"].as_f64());
    universe.map(|id| id as u64).ok_or_else(|| ToolError::Plain(format!("Could not resolve the universe for place_id {place}.")))
}

/// Environment variables to set and to remove.
type Environment = (Vec<(String, String)>, Vec<String>);

fn environment(value: Option<&Value>) -> Result<Environment, ToolError> {
    let Some(value) = value else { return Ok(Environment::default()) };
    let Some(fields) = value.as_object() else { return plain("process_environment must be an object when provided.") };
    let unknown: Vec<&str> = fields.keys().map(String::as_str).filter(|k| !["set", "remove"].contains(k)).collect();
    if !unknown.is_empty() {
        return plain(format!("process_environment contains unsupported field(s): {}.", unknown.join(", ")));
    }
    let named = |name: &str| {
        let valid = name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_') && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
        if valid { Ok(name.to_string()) } else { plain(format!("Invalid process environment variable name \"{name}\".")) }
    };
    let (mut set, mut remove) = Environment::default();
    match fields.get("set") {
        None => {}
        Some(Value::Object(all)) => {
            for (name, value) in all {
                let name = named(name)?;
                let Some(value) = value.as_str() else { return plain(format!("process_environment.set.{name} must be a string.")) };
                if value.contains('\0') {
                    return plain(format!("process_environment.set.{name} must not contain a null character."));
                }
                set.push((name, value.into()));
            }
        }
        Some(_) => return plain("process_environment.set must be an object mapping names to string values."),
    }
    if let Some(list) = fields.get("remove") {
        let names = list.as_array().and_then(|l| l.iter().map(Value::as_str).collect::<Option<Vec<_>>>());
        for name in names.ok_or_else(|| ToolError::Plain("process_environment.remove must be an array of environment variable names.".into()))? {
            remove.push(named(name)?);
        }
    }
    Ok((set, remove))
}

struct Request {
    source: String,
    file: Option<String>,
    place: Option<u64>,
    universe: Option<u64>,
    version: Option<u64>,
    exe: Option<String>,
    environment: Environment,
    folder: Option<String>,
    identity: bool,
    timeout_ms: u64,
}

async fn read_request(args: &Obj) -> Result<Request, ToolError> {
    let source = text(args, "source").unwrap_or_default();
    if !["baseplate", "local_file", "published_place", "place_revision"].contains(&source) {
        return plain("manage_instance action=launch requires source=baseplate|local_file|published_place|place_revision");
    }
    let published = matches!(source, "published_place" | "place_revision");
    let place = if published { Some(positive(args, "place_id")?) } else { None };
    let version = if source == "place_revision" { Some(positive(args, "place_version")?) } else { None };
    let exe = match args.get("studio_executable") {
        None => None,
        Some(Value::String(exe)) if !exe.is_empty() && !exe.contains('\0') => Some(exe.clone()),
        Some(_) => return plain("studio_executable must be a non-empty string when provided."),
    };
    let environment = environment(args.get("process_environment"))?;
    let folder = match args.get("studio_working_directory") {
        None => None,
        Some(Value::String(dir)) if !dir.trim().is_empty() && !dir.contains('\0') => Some(dir.clone()),
        Some(_) => return plain("studio_working_directory must be a non-empty string without null characters."),
    };
    let universe = match place {
        Some(place) => Some(universe_of(place).await?),
        None => None,
    };
    if args.get("require_process_identity").is_some_and(|v| !v.is_boolean()) {
        return plain("require_process_identity must be a boolean when provided.");
    }
    let timeout_ms = if args.get("timeout_ms").is_none_or(Value::is_null) { 120_000 } else { positive(args, "timeout_ms")? };
    let file = text(args, "local_place_file").filter(|f| !f.is_empty()).map(str::to_string);
    Ok(Request { source: source.into(), file, place, universe, version, exe, environment, folder, identity: args.get("require_process_identity") == Some(&json!(true)), timeout_ms })
}

/// Starts Studio and writes its record.
fn start(app: &App, request: Request) -> Result<Obj, String> {
    let exe = request.exe.map_or_else(|| processes::studio_exe().map(|exe| exe.to_string_lossy().into_owned()), Ok)?;
    let file = match (request.source.as_str(), request.file) {
        ("baseplate", None) => Some(new_baseplate()?),
        ("local_file", None) => return Err("local_place_file is required when source=\"local_file\".".into()),
        (_, file) => file,
    };
    let shown = |n: Option<u64>| n.unwrap_or(0).to_string();
    let args: Vec<String> = match request.source.as_str() {
        "published_place" => ["--task", "EditPlace", "--placeId", &shown(request.place), "--universeId", &shown(request.universe)].map(String::from).into(),
        "place_revision" => ["--task", "EditPlaceRevision", "--placeId", &shown(request.place), "--universeId", &shown(request.universe), "--placeVersion", &shown(request.version)].map(String::from).into(),
        _ => ["--task", "EditFile", "--localPlaceFile", file.as_deref().unwrap_or_default()].map(String::from).into(),
    };
    let mut command = std::process::Command::new(&exe);
    command.args(&args).envs(request.environment.0);
    for name in &request.environment.1 {
        command.env_remove(name);
    }
    if let Some(dir) = &request.folder {
        command.current_dir(dir);
    }
    let (process, suspended) = processes::start(command, request.identity).inspect_err(|_| remove_baseplate(&request.source, file.as_deref()))?;

    let (now, id) = (now_ms(), uuid());
    let mut record = obj(json!({
        "version": 1, "recordId": id, "source": request.source, "nativeProcessId": process.id, "nativeProcessStartedAt": process.started.to_string(), "spawnPid": process.id,
        "exe": exe, "args": args, "placeId": request.place, "universeId": request.universe, "placeVersion": request.version, "localPlaceFile": file,
        "deleteLocalPlaceFileOnClose": request.source == "baseplate", "studioWorkingDirectory": request.folder, "launchedAt": now,
        "connectionDeadlineAt": (!request.identity).then_some(now + request.timeout_ms), "state": "launching", "ownerPid": std::process::id(), "bootId": processes::boot_id(),
        "processObservationStatus": "running", "processAuthorizationState": if request.identity { "pending" } else { "released" },
        "lastProcessObservationAt": now, "lastSuccessfulProcessObservationAt": now, "consecutiveConfirmedMisses": 0,
    }));
    record.retain(|_, value| !value.is_null());
    // Listed first: a sweep ends any launch of this process that is on record but not held.
    if suspended.is_some() {
        app.launches.gates().insert(id.clone(), Gate { suspended, expires_at: now + COMPLETE_WITHIN_MS });
    }
    let saved = Register::open().and_then(|register| register.write(&record));
    if let Err(error) = saved {
        app.launches.gates().remove(&id);
        let stopped = if request.identity { Ok(()) } else { processes::stop(process) };
        remove_baseplate(&request.source, file.as_deref());
        let detail = stopped.err().map_or_else(String::new, |e| format!(" The newly launched process could not be stopped: {e}"));
        return Err(format!("Studio launched, but its managed-instance record could not be persisted: {error}.{detail}"));
    }
    Ok(record)
}

async fn launch(app: &Arc<App>, args: &Obj) -> Reply {
    let request = read_request(args).await?;
    let (wait, version) = (!request.identity && args.get("wait_for_connection") != Some(&json!(false)), request.version);
    let mut record = {
        let _turn = app.launches.turn.lock().await;
        refresh(app).await.map_err(ToolError::Plain)?;
        let record = blocking(app, |app| start(app, request)).await.map_err(ToolError::Plain)?;
        watch(app);
        record
    };
    if !wait {
        return with(status(app, &record), json!({ "message": "Studio launch requested." }));
    }
    while is_open(&record) && text(&record, "state") == Some("launching") {
        tokio::time::sleep(Duration::from_millis(250)).await;
        let id = text(&record, "recordId").unwrap_or_default().to_string();
        record = find(&refresh(app).await.map_err(ToolError::Plain)?, "recordId", &id).unwrap_or(record);
    }
    if is_open(&record) && text(&record, "state") == Some("connected") {
        let message = version.map_or_else(|| "Studio opened.".to_string(), |v| format!("Studio opened place revision {v}."));
        return with(status(app, &record), json!({ "message": message }));
    }
    // The reason why it failed is the useful answer, whether or not this works.
    if let Ok((ended, _)) = close(app, &record).await {
        record = ended;
    }
    let reason = failure_reason(app, &record).unwrap_or_else(|| NOT_CONNECTED.into());
    with(status(app, &record), json!({ "error": reason }))
}

/// Lets a suspended launch run (authorize), or hands its Studio over to the caller (complete).
async fn advance(app: &Arc<App>, id: &str, complete: bool) -> Reply {
    let mine = find(&records(), "recordId", id).filter(|r| is_open(r) && number(r, "ownerPid") == Some(u64::from(std::process::id())));
    let Some(record) = mine else { return plain(format!("Launch {id} is not retained by this broker process.")) };
    if matches!(text(&record, "state"), Some("failed" | "exited")) {
        return plain(format!("Launch {id} is no longer eligible for {}.", if complete { "ownership release" } else { "process authorization" }));
    }
    let (from, to) = if complete { ("authorized", "released") } else { ("pending", "authorized") };
    let state = text(&record, "processAuthorizationState").unwrap_or("released");
    if state == to {
        return done(status(app, &record));
    }
    let resumed = match app.launches.gates().get_mut(id).filter(|_| state == from) {
        None => return plain(format!("Launch {id} has no {}.", if complete { "authorized ownership handle to release" } else { "retained process authorization handle" })),
        Some(gate) => {
            gate.expires_at = now_ms() + COMPLETE_WITHIN_MS;
            gate.suspended.take().map_or(Ok(()), Leash::resume)
        }
    };
    if let Err(error) = resumed {
        give_up(app, &record, &format!("Studio process authorization failed: {error}")).await.map_err(ToolError::Plain)?;
        return plain(error);
    }
    let record = change(app, &record, move |app, record| {
        put(record, "processAuthorizationState", to);
        if complete {
            app.launches.gates().remove(text(record, "recordId").unwrap_or_default());
        } else {
            note(record, &Seen::Running, now_ms());
        }
    });
    done(status(app, &record.await.map_err(ToolError::Plain)?))
}

fn connected(app: &App) -> Vec<Value> {
    let mut found: Vec<(String, Peer, Vec<String>)> = vec![];
    for peer in app.bridge.peers() {
        match found.iter_mut().find(|(id, ..)| *id == peer.instance) {
            Some((_, first, roles)) => {
                roles.push(peer.role.clone());
                if peer.role == "edit" {
                    *first = peer;
                }
            }
            None => found.push((peer.instance.clone(), peer.clone(), vec![peer.role])),
        }
    }
    let row = |(id, peer, mut roles): (String, Peer, Vec<String>)| {
        roles.sort();
        json!({ "instance_id": id, "place_id": peer.place_id, "place_name": peer.place_name, "roles": roles })
    };
    found.into_iter().map(row).collect()
}

pub async fn manage_instance(app: &Arc<App>, args: &Obj) -> Reply {
    let (instance, launch_id) = (text(args, "instance_id").filter(|i| !i.is_empty()), text(args, "launch_id").filter(|i| !i.is_empty()));
    if instance.is_some() && launch_id.is_some() {
        return plain("manage_instance accepts only one of instance_id or launch_id.");
    }
    let action = text(args, "action").unwrap_or_default();
    match action {
        "launch" => return launch(app, args).await,
        "list_place_versions" => return place_versions(args).await,
        "authorize" | "complete" => {
            let Some(id) = launch_id else { return plain(format!("manage_instance action={action} requires launch_id.")) };
            return advance(app, id, action == "complete").await;
        }
        "close" | "status" => {}
        _ => return plain("manage_instance requires action=launch|authorize|complete|close|status|list_place_versions"),
    }
    let records = refresh(app).await.map_err(ToolError::Plain)?;
    let record = match (launch_id, instance) {
        (Some(id), _) => match find(&records, "recordId", id) {
            None => return done(json!({ "error": "Launch is not managed.", "launch_id": id })),
            found => found,
        },
        (None, Some(id)) => find(&records, "instanceId", id),
        (None, None) => None,
    };
    let closing = action == "close";
    if let Some(record) = record {
        if !closing {
            return done(status(app, &record));
        }
        let (record, close_status) = close(app, &record).await.map_err(ToolError::Plain)?;
        disconnect(app, text(&record, "instanceId")).await;
        return closed(app, &record, close_status);
    }
    if let Some(id) = instance {
        let mut found = connected(app).into_iter().filter(|i| i["instance_id"] == id);
        let edit = app.bridge.peers().into_iter().find(|p| p.instance == id && p.role == "edit");
        return match (found.next(), edit) {
            (Some(row), _) if !closing => done(json!({ "instance_id": id, "managed": false, "state": "connected", "place_id": row["place_id"], "connected": true, "roles": row["roles"] })),
            (Some(_), Some(edit)) => match processes::close_connected(&edit).await {
                Err(error) => done(json!({ "error": error, "instance_id": id })),
                Ok(()) => {
                    disconnect(app, Some(id)).await;
                    done(json!({ "instance_id": id, "close_status": "closed", "message": "Studio instance closed." }))
                }
            },
            _ => done(json!({ "error": "Instance is not connected or managed.", "instance_id": id })),
        };
    }
    let open: Vec<Obj> = records.into_iter().filter(is_open).collect();
    let managed: Vec<Obj> = open.iter().map(|r| status(app, r)).collect();
    if !closing {
        return done(json!({ "managed": managed, "connected": connected(app) }));
    }
    match open.as_slice() {
        [] => done(json!({ "message": "No managed Studio instances are active." })),
        [only] => {
            let (record, close_status) = close(app, only).await.map_err(ToolError::Plain)?;
            disconnect(app, text(&record, "instanceId")).await;
            closed(app, &record, close_status)
        }
        _ => done(json!({ "error": "instance_id is required because multiple managed Studio instances are active.", "managed": managed })),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_misses_before_it_believes_an_exit() {
        let mut record = obj(json!({ "nativeProcessId": 5, "nativeProcessStartedAt": "70" }));
        let process = |started| Ok(vec![Process { id: 5, started, ..Process::default() }]);
        let look = |record: &mut Obj, processes: Snapshot, at| {
            let seen = seen(record, &processes);
            note(record, &seen, at)
        };
        assert!(!look(&mut record, process(70), 1_000));
        assert_eq!(text(&record, "processObservationStatus"), Some("running"));
        // Two looks too close together, an unreadable list in between, then two that are far enough apart.
        assert!(!note(&mut record, &Seen::Missing, 2_000) && !note(&mut record, &Seen::Missing, 3_000));
        assert!(!look(&mut record, Err("denied".into()), 4_000));
        assert_eq!((number(&record, "consecutiveConfirmedMisses"), text(&record, "lastProcessObservationError")), (Some(0), Some("denied")));
        assert!(!note(&mut record, &Seen::Missing, 5_000) && !note(&mut record, &Seen::Missing, 4_500));
        assert!(look(&mut record, Ok(vec![]), 10_000));
        // Another process with the same id ends it at once.
        assert!(look(&mut record, process(71), 11_000));
    }

    #[test]
    fn recognises_the_place_of_a_launch() {
        let file = obj(json!({ "source": "local_file", "localPlaceFile": if cfg!(windows) { r"C:\a\One.rbxl" } else { "/a/One.rbxl" } }));
        assert!(opens(&file, &json!(0), [Some("x"), Some("One.rbxl")]) && !opens(&file, &json!(0), [Some("Two.rbxl"), None]));
        let place = obj(json!({ "source": "published_place", "placeId": 9 }));
        assert!(opens(&place, &json!(9), [None, None]) && !opens(&place, &json!(8), [None, None]));
        assert!(environment(Some(&json!({ "set": { "A_1": "x" }, "remove": ["B"] }))).is_ok());
        assert!(environment(Some(&json!({ "set": { "1A": "x" } }))).is_err() && environment(Some(&json!({ "remove": [1] }))).is_err());
    }
}
