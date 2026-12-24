//! Network and device simulation in the edit window and in playtest clients.

use crate::bridge::{Bridge, DEFAULT_TIMEOUT_MS, Obj, ToolError, is_client, obj, plain};
use crate::tools::{Reply, ask_role, bounded, choice, client_roles, done, instance_only, one_role, pick, role_for, roles, shown, text};
use futures_util::future::join_all;
use serde_json::{Value, json};
use std::sync::Arc;

const NETWORK_KEYS: [&str; 6] = [
    "InboundNetworkMinDelayMs", "OutboundNetworkMinDelayMs", "InboundNetworkJitterMs", "OutboundNetworkJitterMs",
    "InboundNetworkLossPercent", "OutboundNetworkLossPercent",
];
/// Roblox itself limits simulated packet loss.
const MAX_LOSS_PERCENT: f64 = 0.5;

fn network_values(profile: &str, overrides: Option<&Value>) -> Result<Obj, ToolError> {
    let preset = |delay: u32, jitter: u32, loss: Value| -> Obj {
        NETWORK_KEYS.iter().map(|k| (*k).to_string()).zip([json!(delay), json!(delay), json!(jitter), json!(jitter), loss.clone(), loss]).collect()
    };
    let mut values = match profile {
        "great" => preset(15, 0, json!(0)),
        "good" => preset(50, 10, json!(0)),
        "poor" => preset(150, 100, json!(0.5)),
        "custom" => Obj::new(),
        _ => return plain("profile must be \"great\", \"good\", \"poor\", or \"custom\""),
    };
    if let Some(overrides) = overrides {
        let Some(overrides) = overrides.as_object() else { return plain("overrides must be an object when provided") };
        for (key, value) in overrides {
            if !NETWORK_KEYS.contains(&key.as_str()) {
                return plain(format!("Unsupported network override \"{key}\". Allowed: {}", NETWORK_KEYS.join(", ")));
            }
            let Some(number) = value.as_f64() else { return plain(format!("Network override \"{key}\" must be a finite number")) };
            if number < 0.0 {
                return plain(format!("Network override \"{key}\" must be greater than or equal to 0"));
            }
            if key.ends_with("LossPercent") && number > MAX_LOSS_PERCENT {
                return plain(format!("Network override \"{key}\" cannot exceed {MAX_LOSS_PERCENT}; Roblox engine limits packet loss simulation to 0.5%."));
            }
            values.insert(key.clone(), value.clone());
        }
    }
    if values.is_empty() { plain("custom profile requires at least one override") } else { Ok(values) }
}

/// JSON as a Luau string literal.
fn quoted(value: &Value) -> String {
    json!(value.to_string()).to_string()
}

async fn luau_json(bridge: &Arc<Bridge>, instance: &str, role: &str, code: String, label: &str) -> Result<Value, ToolError> {
    let response = ask_role(bridge, "/api/execute-luau", json!({ "code": code }), instance, role, DEFAULT_TIMEOUT_MS).await?;
    if response["success"] == false {
        let reason = ["error", "message"].iter().filter_map(|k| response[*k].as_str()).find(|m| !m.is_empty());
        return plain(reason.map_or_else(|| format!("{label} Luau execution failed"), str::to_string));
    }
    match response["returnValue"].as_str() {
        None => Ok(Arc::unwrap_or_clone(response)),
        Some("") => Ok(json!({})),
        Some(returned) => serde_json::from_str(returned).or_else(|_| plain(format!("{label} returned non-JSON data: {returned}"))),
    }
}

async fn read(bridge: &Arc<Bridge>, instance: &str, role: &str, endpoint: &str, data: Value, label: &str) -> Result<Value, ToolError> {
    let response = Arc::unwrap_or_clone(ask_role(bridge, endpoint, data, instance, role, DEFAULT_TIMEOUT_MS).await?);
    let failure = |code: &str, message: String, details: Obj| Err(ToolError::Request { code: code.into(), message, details });
    let Some(fields) = response.as_object() else { return failure("invalid_response", format!("{label} returned an invalid response"), Obj::new()) };
    if response["success"] == false {
        let code = text(fields, "error").filter(|e| !e.is_empty()).unwrap_or("read_failed");
        let message = text(fields, "message").filter(|m| !m.is_empty()).map_or_else(|| format!("{label} failed: {code}"), str::to_string);
        let details = fields.iter().filter(|(k, _)| !["success", "error", "message"].contains(&k.as_str())).map(|(k, v)| (k.clone(), v.clone())).collect();
        return failure(code, message, details);
    }
    match text(fields, "error") {
        Some(error) => failure("studio_error", error.into(), Obj::new()),
        None => Ok(response),
    }
}
async fn read_network(bridge: &Arc<Bridge>, instance: &str, role: &str) -> Result<Value, ToolError> {
    read(bridge, instance, role, "/api/get-network-simulation-state", json!({}), "network simulation get").await
}
pub async fn read_device(bridge: &Arc<Bridge>, instance: &str, role: &str, list: bool, device: Option<&str>) -> Result<Value, ToolError> {
    let mut data = json!({ "includeDeviceList": list });
    if let Some(device) = device {
        data["deviceId"] = json!(device);
    }
    read(bridge, instance, role, "/api/get-device-simulator-state", data, "device simulator get").await
}
/// Applies `{ settings }` or `{ stopSimulation: true }`.
pub async fn set_device(bridge: &Arc<Bridge>, instance: &str, role: &str, change: Obj) -> Result<Value, ToolError> {
    let mut options = obj(json!({ "operation": "set" }));
    options.extend(change);
    let code = include_str!("../assets/device_simulator.luau").replace("__OPTIONS__", &quoted(&Value::Object(options)));
    luau_json(bridge, instance, role, code, "device simulator set").await
}
pub fn stop_simulation() -> Obj {
    obj(json!({ "stopSimulation": true }))
}

pub fn device_settings(input: &Obj) -> Result<Obj, ToolError> {
    for key in ["deviceId", "orientation", "scalingMode"] {
        if input.get(key).is_some_and(|v| v.as_str().is_none_or(|s| s.trim().is_empty())) {
            return plain(format!("{key} must be a non-empty string"));
        }
    }
    if let Some(resolution) = input.get("resolution") {
        if !resolution.is_object() {
            return plain("resolution must be an object with positive integer width and height");
        }
        if ["width", "height"].iter().any(|k| resolution[*k].as_f64().is_none_or(|n| n.fract() != 0.0 || n <= 0.0)) {
            return plain("resolution.width and resolution.height must be positive integers");
        }
    }
    if input.get("pixelDensity").is_some_and(|v| v.as_f64().is_none_or(|n| n <= 0.0)) {
        return plain("pixelDensity must be a positive finite number");
    }
    let mut settings = pick(input, &["deviceId", "orientation", "resolution", "pixelDensity", "scalingMode"]);
    if let Some(resolution) = settings.get_mut("resolution") {
        *resolution = json!({ "width": resolution["width"], "height": resolution["height"] });
    }
    Ok(settings)
}

/// The edit window or one client: its instance, its role, and the target as the caller chose it.
pub fn device_target(bridge: &Bridge, args: &Obj, tool: &str) -> Result<(String, String), ToolError> {
    let instance_id = text(args, "instance_id");
    let role = role_for(bridge, &choice(args, "edit", is_client), instance_id)?.unwrap_or_default();
    if role != "edit" && !is_client(&role) {
        return plain(format!("{tool} target must be \"edit\" or \"client-N\" (got: {role})"));
    }
    Ok((one_role(bridge, &role, instance_id)?.instance, role))
}

fn or_none(list: &[String]) -> String {
    if list.is_empty() { "none".into() } else { list.join(", ") }
}
fn no_client(bridge: &Bridge, instance: &str, role: &str) -> ToolError {
    let clients = or_none(&client_roles(bridge, instance));
    bridge.routing("target_role_not_present_on_instance", format!("instance \"{instance}\" has no role \"{role}\". Available client roles: {clients}."))
}
fn no_clients(bridge: &Bridge, instance: &str) -> ToolError {
    bridge.routing("target_role_not_present_on_instance", format!("instance \"{instance}\" has no connected playtest client roles. Start a playtest first."))
}

/// Puts each role's reply into `body.targets`, or fails with everything that did work.
fn per_role(tool: &str, mut body: Obj, replies: Vec<(String, Result<Value, ToolError>)>) -> Reply {
    let (mut targets, mut failures) = (Obj::new(), vec![]);
    for (role, reply) in replies {
        let value = reply.unwrap_or_else(|error| {
            failures.push(format!("{role}: {}", error.message()));
            json!({ "error": error.message() })
        });
        targets.insert(role, value);
    }
    body.insert("targets".into(), Value::Object(targets));
    if failures.is_empty() {
        return done(body);
    }
    plain(format!("{tool} failed for {}. Partial result: {}", failures.join("; "), Value::Object(body)))
}

pub async fn set_network_profile(bridge: &Arc<Bridge>, args: &Obj) -> Reply {
    let profile = text(args, "profile").unwrap_or("");
    let values = Value::Object(network_values(profile, args.get("overrides"))?);
    let instance_id = text(args, "instance_id");
    let instance = instance_only(bridge, instance_id)?;
    let clients = client_roles(bridge, &instance);
    let target = role_for(bridge, &choice(args, "client-1", is_client), instance_id)?.unwrap_or_default();
    let targets = match target.as_str() {
        "all-clients" if clients.is_empty() => return Err(no_clients(bridge, &instance)),
        "all-clients" => clients,
        role if !is_client(role) => return plain(format!("set_network_profile target must be \"client-N\" or \"all-clients\" (got: {role})")),
        role if !clients.iter().any(|c| c == role) => return Err(no_client(bridge, &instance, role)),
        role => vec![role.to_string()],
    };
    let code = include_str!("../assets/network_profile.luau").replace("__VALUES__", &quoted(&values)).replace("__PROFILE__", &json!(profile).to_string());
    let replies = join_all(targets.into_iter().map(async |role| {
        let reply = luau_json(bridge, &instance, &role, code.clone(), "set_network_profile").await;
        (role, reply)
    }));
    per_role("set_network_profile", obj(json!({ "profile": profile, "target": target, "applied": values, "targets": {} })), replies.await)
}

pub async fn set_device_simulator(bridge: &Arc<Bridge>, args: &Obj) -> Reply {
    let settings = device_settings(args)?;
    let stop = args.get("stopSimulation") == Some(&json!(true));
    if stop && !settings.is_empty() {
        return plain("stopSimulation=true cannot be combined with deviceId, orientation, resolution, pixelDensity, or scalingMode");
    }
    if !stop && settings.is_empty() {
        return plain("set_device_simulator requires stopSimulation=true or at least one simulator setting");
    }
    let instance_id = text(args, "instance_id");
    let target = role_for(bridge, &choice(args, "edit", is_client), instance_id)?.unwrap_or_default();
    let (instance, targets) = if target == "all-clients" {
        let instance = instance_only(bridge, instance_id)?;
        let clients = client_roles(bridge, &instance);
        if clients.is_empty() {
            return Err(no_clients(bridge, &instance));
        }
        (instance, clients)
    } else {
        let (instance, role) = device_target(bridge, args, "set_device_simulator")?;
        (instance, vec![role])
    };
    let change = if stop { stop_simulation() } else { obj(json!({ "settings": settings })) };
    let replies = join_all(targets.into_iter().map(async |role| {
        let reply = set_device(bridge, &instance, &role, change.clone()).await;
        (role, reply)
    }));
    per_role("set_device_simulator", obj(json!({ "target": target, "targets": {} })), replies.await)
}

pub async fn device_simulator_state(bridge: &Arc<Bridge>, args: &Obj) -> Reply {
    let device = text(args, "deviceId");
    if device.is_some_and(|d| d.trim().is_empty()) {
        return plain("deviceId must be a non-empty string when provided");
    }
    let (instance, role) = device_target(bridge, args, "get_device_simulator_state")?;
    let state = read_device(bridge, &instance, &role, args.get("includeDeviceList") != Some(&json!(false)), device).await?;
    let mut out = obj(json!({ "target": role, "role": role }));
    out.extend(obj(state));
    done(out)
}

struct Targets {
    instance: String,
    target: String,
    roles: Vec<String>,
    warnings: Vec<String>,
}

fn simulation_targets(bridge: &Bridge, args: &Obj, tool: &str) -> Result<Targets, ToolError> {
    let instance_id = text(args, "instance_id");
    let target = role_for(bridge, &choice(args, "edit-and-clients", is_client), instance_id)?.unwrap_or_default();
    let refuse = || plain(format!("{tool} target must be \"edit\", \"client-N\", \"all-clients\", or \"edit-and-clients\" (got: {target})"));
    if target == "server" || target == "all" {
        return refuse();
    }
    let instance = instance_only(bridge, instance_id)?;
    let connected = roles(bridge, &instance);
    let has_edit = connected.iter().any(|r| r == "edit");
    let clients = client_roles(bridge, &instance);
    let mut warnings = vec![];
    let chosen = match target.as_str() {
        "edit" if has_edit => vec![target.clone()],
        "edit" => return Err(bridge.routing("target_role_not_present_on_instance", format!("instance \"{instance}\" has no role \"edit\". Available roles: {}.", or_none(&connected)))),
        "all-clients" => {
            if clients.is_empty() {
                warnings.push(format!("No connected playtest client roles found for instance \"{instance}\"."));
            }
            clients
        }
        "edit-and-clients" => {
            if !has_edit {
                warnings.push(format!("No edit role found for instance \"{instance}\"."));
            }
            has_edit.then(|| "edit".to_string()).into_iter().chain(clients).collect()
        }
        role if !is_client(role) => return refuse(),
        role if !clients.iter().any(|c| c == role) => return Err(no_client(bridge, &instance, role)),
        _ => vec![target.clone()],
    };
    Ok(Targets { instance, target, roles: chosen, warnings })
}

pub async fn simulation_state(bridge: &Arc<Bridge>, args: &Obj) -> Reply {
    let include = text(args, "include").unwrap_or("both");
    if !["network", "deviceSimulator", "both"].contains(&include) {
        return plain(format!("get_simulation_state include must be \"network\", \"deviceSimulator\", or \"both\" (got: {include})"));
    }
    let at = simulation_targets(bridge, args, "get_simulation_state")?;
    let states = join_all(at.roles.iter().map(async |role| {
        let (mut state, mut errors) = (Obj::new(), Obj::new());
        let mut keep = |key: &str, reply: Result<Value, ToolError>| match reply {
            Ok(value) => state.insert(key.into(), value),
            Err(error) => errors.insert(key.into(), json!({ "code": error.code("studio_error"), "message": bounded(&error.message()) })),
        };
        if include != "deviceSimulator" {
            keep("network", read_network(bridge, &at.instance, role).await);
        }
        if include != "network" {
            keep("deviceSimulator", read_device(bridge, &at.instance, role, false, None).await);
        }
        if !errors.is_empty() {
            state.insert("errors".into(), Value::Object(errors));
        }
        (role.clone(), Value::Object(state))
    }));
    let by_role: Obj = states.await.into_iter().collect();
    done(json!({
        "include": include, "target": at.target, "roles": by_role, "warnings": at.warnings,
        "persistenceNotes": [
            "Normal Play client changes can write back to edit state.",
            "Multiplayer clients inherit baseline at startup but are isolated afterward.",
            "StudioTestService client device simulator state may appear stale on fresh clients, so reset after client startup is required.",
        ],
    }))
}

pub async fn reset_simulation_state(bridge: &Arc<Bridge>, args: &Obj) -> Reply {
    let wanted = |key: &str| args.get(key) != Some(&json!(false));
    let (network, device) = (wanted("network"), wanted("deviceSimulator"));
    if !network && !device {
        return plain("reset_simulation_state requires network=true and/or deviceSimulator=true; both default to true");
    }
    let at = simulation_targets(bridge, args, "reset_simulation_state")?;
    let resets = join_all(at.roles.iter().map(async |role| {
        let (mut result, mut errors) = (Obj::new(), Obj::new());
        let mut keep = |key: &str, reply: Result<Value, ToolError>| match reply {
            Ok(value) => result.insert(key.into(), value),
            Err(error) => errors.insert(key.into(), json!(error.message())),
        };
        if network {
            keep("network", luau_json(bridge, &at.instance, role, include_str!("../assets/network_reset.luau").into(), "network simulation reset").await);
        }
        if device {
            keep("deviceSimulator", set_device(bridge, &at.instance, role, stop_simulation()).await);
        }
        if !errors.is_empty() {
            result.insert("errors".into(), Value::Object(errors));
        }
        (role.clone(), result)
    }))
    .await;
    let failures: Vec<String> = resets.iter().flat_map(|(role, result)| {
        let errors = result.get("errors").and_then(Value::as_object);
        errors.into_iter().flatten().map(move |(kind, message)| format!("{role}.{kind}: {}", shown(Some(message), "")))
    }).collect();
    let body = |roles: Obj| json!({ "success": true, "target": at.target, "network": network, "deviceSimulator": device, "roles": roles, "warnings": at.warnings });
    if !failures.is_empty() {
        let all = resets.into_iter().map(|(role, result)| (role, Value::Object(result))).collect();
        return plain(format!("reset_simulation_state failed for {}. Partial result: {}", failures.join("; "), body(all)));
    }
    done(body(resets.into_iter().map(|(role, result)| (role, result.into_iter().map(|(kind, _)| (kind, json!(true))).collect::<Obj>().into())).collect()))
}
