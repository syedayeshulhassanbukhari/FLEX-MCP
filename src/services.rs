//! The Keys page of the Studio panel, and call_service, which uses the keys that were saved there with a web address.

use crate::bridge::{Obj, plain};
use crate::setup;
use crate::tools::{Reply, done, text};
use reqwest::{Method, Url};
use serde_json::{Value, json};
use std::time::Duration;

/// Our own settings that the panel may change. Never the path of a program: whatever else on this PC reaches this port
/// could then choose what the server starts.
const SETTINGS: [&str; 4] = [KEY, "ROBLOX_CREATOR_USER_ID", "ROBLOX_CREATOR_GROUP_ID", "BLENDER_PORT"];
pub const KEY: &str = "ROBLOX_OPEN_CLOUD_API_KEY";
/// Names of the other settings, which a saved key must not take over.
const RESERVED: [&str; 4] = ["ROBLOX_STUDIO", "ROBLOSECURITY", "MCP", "BLENDER"];
/// Every saved name ends like this. Scripts load the file as their environment, where a name like NODE_OPTIONS would run code.
const ENDINGS: [&str; 5] = ["_TOKEN", "_KEY", "_SECRET", "_PASSWORD", "_ID"];
const MAX_ANSWER: usize = 100_000;

pub struct Saved {
    pub name: String,
    key: String,
    pub url: Option<String>,
}

/// Stored as NAME and, for a web service, NAME_URL. Both come from the file, so an address can never be paired with a key from elsewhere.
pub fn saved() -> Vec<Saved> {
    let file = setup::env_file();
    let url = |name: &str| file.get(&format!("{name}_URL")).filter(|u| !u.is_empty()).map(|u| u.trim_end_matches('/').into());
    let mut all: Vec<Saved> = file.iter().filter(|(name, key)| valid_name(name) && !key.is_empty()).map(|(name, key)| Saved { name: name.clone(), key: key.clone(), url: url(name) }).collect();
    all.sort_by(|a, b| a.name.cmp(&b.name));
    all
}
pub fn valid_name(name: &str) -> bool {
    name.len() <= 60
        && name.starts_with(|c: char| c.is_ascii_uppercase())
        && name.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
        && ENDINGS.iter().any(|e| name.ends_with(e))
        && !SETTINGS.contains(&name)
        && !RESERVED.iter().any(|r| name.starts_with(r))
}
/// "taskBoard" and "TASKBOARD" are the same.
fn upper(given: &str) -> String {
    given.trim().chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_uppercase() } else { '_' }).collect()
}
/// The name a key is saved under: "taskBoard" becomes TASKBOARD_TOKEN, and "Open Cloud API" is Roblox's key.
fn name_of(given: &str) -> String {
    let name = upper(given);
    match name.strip_prefix("ROBLOX_").unwrap_or(&name) {
        "OPEN_CLOUD" | "OPEN_CLOUD_API" | "OPEN_CLOUD_KEY" | "OPEN_CLOUD_API_KEY" => KEY.into(),
        _ if ENDINGS.iter().any(|e| name.ends_with(e)) => name,
        _ => format!("{name}_TOKEN"),
    }
}

/// What the panel shows. Keys never leave this server; it only learns that one is set.
pub fn list() -> Value {
    let file = setup::env_file();
    let settings: Vec<Value> = SETTINGS
        .iter()
        .map(|name| {
            let fixed = std::env::var(name).is_ok_and(|v| !v.trim().is_empty());
            let value = file.get(*name).filter(|v| !v.is_empty());
            json!({ "name": name, "set": fixed || value.is_some(), "fixed": fixed, "value": value.filter(|_| *name != KEY) })
        })
        .collect();
    let keys: Vec<Value> = saved().iter().map(|s| json!({ "name": s.name, "url": s.url })).collect();
    json!({ "settings": settings, "keys": keys, "file": setup::env_path() })
}

/// Saves what the panel sends, all of it or nothing: `settings` {name: value}, `keys` [{name, key, url}], or `remove` with the name of a key.
pub fn save(body: &Obj) -> Result<(), String> {
    if body.contains_key("service") {
        return Err("This panel is older than the server. Restart Studio.".into());
    }
    let mut changes: Vec<(String, String)> = vec![];
    for (name, value) in body.get("settings").and_then(Value::as_object).into_iter().flatten() {
        let value = value.as_str().ok_or_else(|| format!("{name} must be text."))?;
        changes.push(setting(name, value.trim())?);
    }
    for entry in body.get("keys").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_object) {
        let field = |key: &str| text(entry, key).unwrap_or("").trim();
        let (given, name, key, url) = (field("name"), name_of(field("name")), field("key"), field("url"));
        if key.is_empty() {
            return Err(format!("\"{given}\" has no key yet."));
        }
        if changes.iter().any(|(n, _)| *n == name) {
            return Err(format!("{name} is there twice. Give each key its own name."));
        }
        if SETTINGS.contains(&name.as_str()) {
            changes.push(setting(&name, key)?);
            continue;
        }
        if upper(given).ends_with("_URL") {
            return Err(format!("{given} is an address. Add it to its key as the web address."));
        }
        if !valid_name(&name) {
            return Err(format!("\"{given}\" cannot be used as a name. Start with a letter, for example taskBoard."));
        }
        let address = Url::parse(url).ok().filter(|u| {
            let local = matches!(u.host_str(), Some("localhost" | "127.0.0.1"));
            (u.scheme() == "https" || (u.scheme() == "http" && local)) && u.username().is_empty() && u.password().is_none() && u.query().is_none() && u.fragment().is_none()
        });
        if address.is_none() && !url.is_empty() {
            return Err(format!("The web address of {given} must look like https://board.example.com"));
        }
        // Always together: a new address must never receive the old key, nor an old address the new key.
        changes.push((format!("{name}_URL"), address.map_or(String::new(), |u| u.as_str().trim_end_matches('/').into())));
        changes.push((name, key.into()));
    }
    if let Some(name) = text(body, "remove").filter(|n| valid_name(n)) {
        changes.extend([name.into(), format!("{name}_URL")].map(|name| (name, String::new())));
    }
    if let Some((name, _)) = changes.iter().find(|(_, value)| value.len() > 8192 || value.contains(|c: char| c.is_control() || c == '"')) {
        return Err(format!("{name} contains a line break or a quotation mark, or is too long. Copy it again."));
    }
    if changes.is_empty() { Ok(()) } else { setup::save(&changes) }
}
/// Checks a change of one of our own settings.
fn setting(name: &str, value: &str) -> Result<(String, String), String> {
    let number = value.parse::<u64>().ok().filter(|n| *n > 0);
    match name {
        _ if !SETTINGS.contains(&name) => Err(format!("{name} cannot be changed here.")),
        "BLENDER_PORT" if !value.is_empty() && number.is_none_or(|n| n > 65535) => Err("The Blender port must be a number from 1 to 65535.".into()),
        KEY | "BLENDER_PORT" => Ok((name.into(), value.into())),
        _ if !value.is_empty() && number.is_none() => Err("The user ID and the group ID are numbers only.".into()),
        _ => Ok((name.into(), value.into())),
    }
}

/// shortcut: sends the key as "Authorization: Bearer", as most services want it; add a header name when a service needs another.
pub async fn call(args: &Obj) -> Reply {
    let (all, wanted) = (saved(), upper(text(args, "service").unwrap_or("")));
    let services: Vec<(&Saved, &str)> = all.iter().filter_map(|s| Some((s, s.url.as_deref()?))).collect();
    // "taskBoard" is enough for TASKBOARD_TOKEN, unless it fits several.
    let fits: Vec<_> = services.iter().filter(|(s, _)| s.name.strip_prefix(&wanted).is_some_and(|rest| !wanted.is_empty() && rest.starts_with('_'))).collect();
    let Some((service, address)) = services.iter().find(|(s, _)| s.name == wanted).or(fits.first().copied().filter(|_| fits.len() == 1)) else {
        let names = |with: bool| all.iter().filter(|s| s.url.is_some() == with).map(|s| s.name.as_str()).collect::<Vec<_>>().join(", ");
        let mut answer = format!("No service \"{wanted}\".");
        if !services.is_empty() {
            answer += &format!(" Saved services: {}.", names(true));
        }
        if services.len() < all.len() {
            answer += &format!(" Saved keys without a web address: {}. A script can load them with node --env-file=\"{}\"; never print a key.", names(false), setup::env_path().display());
        }
        return plain(format!("{answer} The user adds keys and web addresses in Studio: FLEX MCP panel, Keys. Never ask for a key in the chat."));
    };
    let path = text(args, "path").unwrap_or("/");
    // Starting with a slash, it cannot change the host that gets the key.
    let Some(url) = Some(path).filter(|p| p.starts_with('/')).and_then(|p| Url::parse(&format!("{address}{p}")).ok()) else {
        return plain("path must start with \"/\", for example /api/me");
    };
    let method = Method::from_bytes(text(args, "method").unwrap_or("GET").as_bytes()).unwrap_or(Method::GET);
    let mut request = crate::web::client().request(method, crate::web::at(url.as_str())).bearer_auth(&service.key).timeout(Duration::from_secs(30));
    if let Some(body) = args.get("body") {
        request = request.header("content-type", "application/json").body(body.to_string());
    }
    let failed = |e: reqwest::Error| if e.is_timeout() { format!("{} did not answer within 30 seconds.", service.name) } else { format!("Could not reach {}: {}", service.name, crate::cloud::reason(&e)) };
    let response = match request.send().await {
        Ok(response) => response,
        Err(error) => return plain(failed(error)),
    };
    let status = response.status();
    let answer = match response.text().await {
        // Some services repeat the key in an error message.
        Ok(answer) => answer.replace(&service.key, "***"),
        Err(error) => return plain(failed(error)),
    };
    let cut = answer.chars().count() > MAX_ANSWER;
    let answer: String = answer.chars().take(MAX_ANSWER).collect();
    let mut out = json!({ "success": status.is_success(), "status": status.as_u16(), "response": serde_json::from_str(&answer).unwrap_or(Value::String(answer)) });
    if cut {
        out["truncated"] = json!(true);
    }
    done(out)
}
