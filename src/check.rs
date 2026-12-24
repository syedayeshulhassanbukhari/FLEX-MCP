//! "Check my setup": looks at the settings file, the keys, the plugin and the AI apps, and says how to fix what is wrong.
//! It only looks. A key goes to Roblox and nowhere else, and never into an answer.

use crate::apps::{self, State};
use crate::services::{self, KEY};
use crate::setup;
use crate::tools::iso_time;
use futures_util::future::join_all;
use serde_json::{Value, json};
use std::path::Path;
use std::time::Duration;

const USER: &str = "ROBLOX_CREATOR_USER_ID";
const GROUP: &str = "ROBLOX_CREATOR_GROUP_ID";
/// Everything the server reads from its settings file.
const KNOWN: [&str; 17] = [
    KEY, USER, GROUP, "ROBLOSECURITY", "BLENDER_PORT", "ROBLOX_STUDIO_FFMPEG", "ROBLOX_STUDIO_EXE", "MCP_PLUGINS_DIR", "ROBLOX_STUDIO_HOST_CAPTURE", "ROBLOX_STUDIO_TEST_WINDOW_CLEANUP", "ROBLOX_STUDIO_MCP_RESPONSE_BUDGET_MS",
    "ROBLOX_STUDIO_HOST", "ROBLOX_STUDIO_PORT", "ROBLOX_STUDIO_AUTH_TOKEN", "ROBLOX_STUDIO_ALLOWED_ORIGINS", "ROBLOX_STUDIO_NO_AUTH", "ROBLOXSTUDIO_MCP_MANAGED_INSTANCE_REGISTRY_DIR",
];
const NUMBERS: [&str; 5] = [USER, GROUP, "BLENDER_PORT", "ROBLOX_STUDIO_PORT", "ROBLOX_STUDIO_MCP_RESPONSE_BUDGET_MS"];
const PATHS: [&str; 3] = ["ROBLOX_STUDIO_FFMPEG", "ROBLOX_STUDIO_EXE", "MCP_PLUGINS_DIR"];
/// What the permissions of a key are good for.
const USES: [(&str, &[(&str, &str)]); 5] = [
    ("uploads and models from Blender", &[("asset", "read"), ("asset", "write")]),
    ("game passes", &[("game-pass", "read"), ("game-pass", "write")]),
    ("developer products", &[("developer-product", "read"), ("developer-product", "write")]),
    ("experience settings", &[("universe", "write"), ("universe.place", "write")]),
    ("sound previews", &[("legacy-asset", "manage")]),
];
const CREDENTIALS: &str = "create.roblox.com/dashboard/credentials";
const PATIENCE: Duration = Duration::from_secs(8);

/// `state` is "bad" (does not work), "warn" (look at it), "ok" or "info" (optional, not set up).
pub struct Check {
    pub state: &'static str,
    pub title: String,
    pub text: String,
    pub fix: String,
}
fn check(state: &'static str, title: &str, text: impl Into<String>, fix: impl Into<String>) -> Check {
    Check { state, title: title.into(), text: text.into(), fix: fix.into() }
}

/// `panel` is the version of the panel that asks, or `None` when this runs in a terminal. What needs attention comes first.
pub async fn run(panel: Option<&str>) -> Vec<Check> {
    let (key, creators, services, program, blender, server) = tokio::join!(open_cloud(), creators(), saved_keys(), ffmpeg(), blender(), server(panel));
    let mut all = settings_file();
    all.extend([key, creators, services].into_iter().flatten());
    all.extend([server, plugin(panel)]);
    // Reading the settings of the apps may wait for a slow disk, but never for long.
    all.extend(tokio::task::spawn_blocking(ai_apps).await.unwrap_or_default());
    all.extend([program, blender]);
    all.sort_by_key(|c| ["bad", "warn", "ok", "info"].iter().position(|s| *s == c.state));
    all
}
pub async fn all(panel: Option<&str>) -> Value {
    run(panel).await.into_iter().map(|c| json!({ "state": c.state, "title": c.title, "text": c.text, "fix": c.fix })).collect()
}

/// Tries twice: a website may close a connection just as it is used again, and that is no reason for a warning.
async fn ask(request: reqwest::RequestBuilder) -> reqwest::Result<reqwest::Response> {
    let request = request.timeout(PATIENCE);
    let again = request.try_clone();
    match (request.send().await, again) {
        (Err(e), Some(again)) if !e.is_timeout() => again.send().await,
        (answer, _) => answer,
    }
}

// --- Settings file --------------------------------------------------------------------------------

fn settings_file() -> Vec<Check> {
    let (path, title) = (setup::env_path(), "Settings file");
    let place = path.display();
    let text = match std::fs::read(&path).map(String::from_utf8) {
        Ok(Ok(text)) => text,
        Ok(Err(_)) => return vec![check("bad", title, "It is not saved as UTF-8 text, so none of it is used.", format!("Open {place} in Notepad, choose Save as, and pick UTF-8 as the encoding."))],
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return vec![check("info", title, "There is none yet. It is made when you save the first key.", "")],
        Err(e) => return vec![check("bad", title, format!("It cannot be read: {e}"), format!("Check {place}"))],
    };
    let mut found: Vec<Check> = problems(&text).into_iter().map(|(state, text, fix)| check(state, title, text, fix)).collect();
    let set = setup::settings(&text);
    for name in PATHS {
        if let Some(value) = set.get(name).filter(|v| !v.is_empty() && !Path::new(v).exists()) {
            found.push(check("bad", title, format!("{name} points to {value}, which does not exist."), "Correct the path, or put a # in front of the line: usually it is found by itself."));
        }
    }
    let hidden: Vec<&str> = KNOWN.into_iter().filter(|name| std::env::var(name).is_ok_and(|v| !v.trim().is_empty() && set.get(*name).is_some_and(|own| !own.is_empty() && *own != v.trim()))).collect();
    if !hidden.is_empty() {
        found.push(check("warn", title, format!("{} is set in your AI app as well, and that value is the one in use.", hidden.join(", ")), "Remove it from the settings of the AI app to use the one from the file."));
    }
    if found.iter().all(|c| c.state == "info") {
        let count = set.values().filter(|v| !v.is_empty()).count();
        found.push(check("ok", title, format!("Readable, {count} {} set.", if count == 1 { "value" } else { "values" }), ""));
    }
    found
}

/// Letters and digits only, so that "open-cloud api" and "OPEN_CLOUD_API" are the same.
fn plain(name: &str) -> String {
    name.chars().filter(char::is_ascii_alphanumeric).map(|c| c.to_ascii_uppercase()).collect()
}
/// How many letters have to be typed, removed or changed to get from one text to the other.
fn distance(a: &str, b: &str) -> usize {
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, x) in a.bytes().enumerate() {
        let mut corner = std::mem::replace(&mut row[0], i + 1);
        for (j, y) in b.bytes().enumerate() {
            let changed = corner + usize::from(x != y);
            let fewest = changed.min(row[j] + 1).min(row[j + 1] + 1);
            corner = std::mem::replace(&mut row[j + 1], fewest);
        }
    }
    row[b.len()]
}
/// The setting that was probably meant.
fn meant(name: &str) -> Option<&'static str> {
    let given = plain(name);
    match given.as_str() {
        "ROBLOXAPIKEY" | "ROBLOXKEY" => Some(KEY),
        "ROBLOXUSERID" | "CREATORUSERID" => Some(USER),
        "ROBLOXGROUPID" | "CREATORGROUPID" => Some(GROUP),
        _ if given.contains("OPENCLOUD") => Some(KEY),
        _ => KNOWN.into_iter().map(|known| (distance(&given, &plain(known)), known)).filter(|(far, _)| *far <= 2).min().map(|(_, known)| known),
    }
}

/// State, text and fix for each mistake. A line that cannot be read is only named by its number, because it may hold a key.
fn problems(text: &str) -> Vec<(&'static str, String, String)> {
    let mut found = vec![];
    let mut seen: Vec<(String, String)> = vec![];
    for (index, line) in text.trim_start_matches('\u{feff}').lines().enumerate().filter(|(_, l)| !l.trim().is_empty() && !l.trim().starts_with('#')) {
        let number = index + 1;
        let Some((name, value)) = setup::settings(line).into_iter().next().filter(|(name, _)| !name.is_empty() && !name.contains(char::is_whitespace)) else {
            found.push(("bad", format!("Line {number} is not of the form NAME=value, so it is ignored."), "Correct the line, or put a # in front of it.".into()));
            continue;
        };
        if seen.iter().any(|(n, _)| *n == name) {
            found.push(("warn", format!("{name} is there twice. The one on line {number} counts."), "Remove the other line.".into()));
        }
        seen.push((name, value));
    }
    let set = setup::settings(text);
    let has = |name: &str| set.get(name).is_some_and(|v| !v.is_empty());
    for (name, value) in set.iter().filter(|(_, v)| !v.is_empty()) {
        let known = KNOWN.contains(&name.as_str());
        let owner = name.strip_suffix("_URL").unwrap_or(name);
        if let Some(right) = meant(name).filter(|right| !known && !has(right)) {
            found.push(("bad", format!("{name} is not a name that FLEX knows, so it is not used."), format!("Rename it to {right}")));
        } else if !known && !services::valid_name(owner) {
            found.push(("info", format!("{name} is not used by FLEX."), String::new()));
        } else if owner != name && !has(owner) {
            found.push(("warn", format!("{name} is an address without a key."), format!("Add the key: FLEX MCP panel, Keys, name {owner}")));
        }
        if NUMBERS.contains(&name.as_str()) && value.parse::<u64>().is_err() {
            found.push(("bad", format!("{name} must be a number."), "Copy only the digits.".into()));
        }
        if known && (value.contains('<') || value.to_lowercase().starts_with("your")) {
            found.push(("bad", format!("{name} still holds the example text."), "Fill in your own value, or put a # in front of the line.".into()));
        }
    }
    if set.get("ROBLOX_STUDIO_NO_AUTH").is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true")) {
        found.push(("warn", "ROBLOX_STUDIO_NO_AUTH is on: any program on this PC can control Studio.".into(), "Put a # in front of the line, unless you need it.".into()));
    }
    if set.get("ROBLOX_STUDIO_HOST").is_some_and(|v| !v.is_empty() && !["127.0.0.1", "localhost", "::1"].contains(&v.as_str())) {
        found.push(("warn", "ROBLOX_STUDIO_HOST lets other computers reach the server.".into(), "Put a # in front of the line, unless you need it.".into()));
    }
    found.sort_by(|a, b| a.1.cmp(&b.1));
    found
}

// --- Keys -----------------------------------------------------------------------------------------

async fn open_cloud() -> Vec<Check> {
    let title = "Open Cloud key";
    let Some(key) = crate::env(KEY) else {
        return vec![check("info", title, "Not set. Only uploads, models from Blender, game passes, products and experience settings need it.", format!("Create one at {CREDENTIALS} and paste it here under Keys."))];
    };
    let request = crate::web::client().post(crate::web::at("https://apis.roblox.com/api-keys/v1/introspect")).header("content-type", "application/json").body(json!({ "apiKey": key }).to_string());
    let response = match ask(request).await {
        Ok(response) => response,
        Err(e) => return vec![check("warn", title, format!("Roblox could not be asked about it: {}", crate::cloud::reason(&e)), "Check the internet connection and try again.")],
    };
    let status = response.status().as_u16();
    let answer: Value = response.bytes().await.ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    match status {
        200 if answer["scopes"].is_array() => key_report(&answer, crate::env(USER), crate::env(GROUP), crate::bridge::now_ms()),
        400 | 401 | 403 | 404 => vec![check("bad", title, "Roblox does not accept this key. It was deleted, regenerated or not copied completely.", format!("Copy it again from {CREDENTIALS} and paste it under Keys."))],
        _ => vec![check("warn", title, format!("Roblox could not check it right now (code {status})."), "Try again in a minute.")],
    }
}

/// What Roblox says about the key, in terms of what it is good for here.
fn key_report(key: &Value, user: Option<String>, group: Option<String>, now: u64) -> Vec<Check> {
    let title = "Open Cloud key";
    let edit = |what: &str| format!("Open the key at {CREDENTIALS} and {what}");
    let expires = key["expirationTimeUtc"].as_str().unwrap_or("");
    if key["enabled"] == false {
        return vec![check("bad", title, "The key is switched off.", edit("enable it."))];
    }
    if key["expired"] == true {
        return vec![check("bad", title, "The key has expired.", edit("give it a new date."))];
    }
    let scopes = key["scopes"].as_array().map_or(&[][..], Vec::as_slice);
    let allows = |(name, operation): &(&str, &str)| scopes.iter().any(|s| s["name"] == *name && s["operations"].as_array().is_some_and(|o| o.iter().any(|o| o == operation)));
    let (can, cannot): (Vec<_>, Vec<_>) = USES.iter().partition(|(_, needs)| needs.iter().all(allows));
    let names = |uses: &[&(&str, &[(&str, &str)])]| uses.iter().map(|(name, _)| *name).collect::<Vec<_>>().join(", ");
    let mut found = vec![];
    if can.is_empty() {
        found.push(check("bad", title, "The key is valid, but has none of the permissions that FLEX needs.", edit("add asset:read and asset:write for uploads.")));
    } else {
        found.push(check("ok", title, format!("Valid. Works for {}.", names(&can)), ""));
        if !cannot.is_empty() {
            let missing: Vec<String> = cannot.iter().flat_map(|(_, needs)| needs.iter()).filter(|n| !allows(n)).map(|(name, operation)| format!("{name}:{operation}")).collect();
            found.push(check("info", title, format!("Not allowed: {}.", names(&cannot)), edit(&format!("add what you need: {}", missing.join(", ")))));
        }
    }
    // Both dates are written the same way, so they sort as text.
    if !expires.is_empty() && *expires < *iso_time(now + 14 * 86_400_000) {
        found.push(check("warn", title, format!("It expires on {}.", &expires.get(..10).unwrap_or(expires)), edit("give it a later date.")));
    }
    if can.iter().any(|(name, _)| *name == USES[0].0) {
        let covers = |list: &str, id: &str| {
            let targets: Vec<&Value> = scopes.iter().filter(|s| s["name"] == "asset").filter_map(|s| s[list].as_array()).flatten().collect();
            targets.iter().any(|t| **t == "*" || t.as_str() == Some(id) || t.as_u64().is_some_and(|n| n.to_string() == id))
        };
        let limited = scopes.iter().any(|s| s["name"] == "asset" && (s["userIds"].is_array() || s["groupIds"].is_array()));
        match (&group, &user) {
            (Some(id), _) if limited && !covers("groupIds", id) => found.push(check("warn", title, format!("It may not upload for group {id}."), edit("choose that group for the asset permission."))),
            (None, Some(id)) if limited && !covers("userIds", id) => found.push(check("warn", title, format!("It may not upload for user {id}."), edit("choose that user for the asset permission, or correct the user ID."))),
            (None, None) => {
                let own = key["authorizedUserId"].as_u64().map_or(String::new(), |id| format!(" The key belongs to user {id}."));
                found.push(check("warn", "Upload owner", format!("Uploads need to know who owns them.{own}"), "Fill in the user ID or the group ID under Keys."));
            }
            _ => {}
        }
    }
    found
}

/// Asks Roblox who the owner of uploads is.
async fn creators() -> Vec<Check> {
    let (title, group, user) = ("Upload owner", crate::env(GROUP), crate::env(USER));
    let (kind, id, url) = match (&group, &user) {
        (Some(id), _) => ("Group", id, format!("https://groups.roblox.com/v1/groups/{}", crate::web::encode(id))),
        (None, Some(id)) => ("User", id, format!("https://users.roblox.com/v1/users/{}", crate::web::encode(id))),
        _ => return vec![],
    };
    let answer = ask(crate::web::client().get(crate::web::at(&url))).await;
    let mut found = vec![match answer {
        Ok(r) if r.status().is_success() => {
            let name = r.bytes().await.ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()).and_then(|v| v["name"].as_str().map(str::to_string));
            check("ok", title, format!("{kind} {} ({id}).", name.as_deref().unwrap_or("found")), "")
        }
        Ok(r) if matches!(r.status().as_u16(), 400 | 404) => check("bad", title, format!("Roblox knows no {} {id}.", kind.to_lowercase()), "Copy the number from the address of its page on roblox.com."),
        Ok(r) => check("warn", title, format!("Roblox could not check {id} right now (code {}).", r.status().as_u16()), "Try again in a minute."),
        Err(e) => check("warn", title, format!("Roblox could not be asked: {}", crate::cloud::reason(&e)), "Check the internet connection and try again."),
    }];
    if group.is_some() && user.is_some() {
        found.push(check("info", title, "Both a group and a user are set. Uploads go to the group.", ""));
    }
    found
}

/// Whether the web addresses of saved keys answer at all. The keys are not sent.
async fn saved_keys() -> Vec<Check> {
    let saved = services::saved();
    let found = join_all(saved.iter().filter_map(|s| Some((s, s.url.as_deref()?))).map(async |(key, url)| {
        match ask(crate::web::client().get(crate::web::at(url))).await {
            Ok(_) => check("ok", &key.name, format!("{url} answers. The key itself was not tried."), ""),
            Err(e) => check("warn", &key.name, format!("{url} does not answer: {}", if e.is_timeout() { "no reply in time".into() } else { crate::cloud::reason(&e) }), "Check the web address under Keys, or whether that service is running."),
        }
    }));
    let mut found = found.await;
    let bare = saved.iter().filter(|s| s.url.is_none()).count();
    if bare > 0 {
        found.push(check("ok", "Saved keys", format!("{bare} without a web address, for scripts."), ""));
    }
    found
}

// --- Programs -------------------------------------------------------------------------------------

/// The version as the panel shows it: 1.3.0 is 1.3.
fn shown_version() -> &'static str {
    env!("CARGO_PKG_VERSION").strip_suffix(".0").unwrap_or(env!("CARGO_PKG_VERSION"))
}

async fn server(panel: Option<&str>) -> Check {
    let title = "Server";
    if panel.is_some() {
        return check("ok", title, format!("FLEX {} is running.", shown_version()), "");
    }
    let port = crate::env("ROBLOX_STUDIO_PORT").unwrap_or_else(|| "58741".into());
    let Ok(answer) = crate::web::client().get(format!("http://127.0.0.1:{port}/health")).timeout(Duration::from_secs(3)).send().await else {
        return check("info", title, "Not running. Your AI app starts it.", "");
    };
    let health: Value = answer.bytes().await.ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    match (health["service"].is_string() || health["serverVersion"].is_string(), health["implementation"] == "rust") {
        (_, true) => check("ok", title, format!("FLEX is running on port {port}. Studio windows connected: {}.", health["instanceCount"]), ""),
        (true, false) => check("bad", title, format!("The original server is running on port {port}, not FLEX."), "Restart your AI apps after the setup. The app that still starts the original is listed here too."),
        _ => check("bad", title, format!("Another program uses port {port}."), "Close that program, then restart your AI app."),
    }
}

fn plugin(panel: Option<&str>) -> Check {
    let title = "Studio plugin";
    let restart = "Close Studio completely and open it again.";
    match setup::plugin_state() {
        Err(e) => check("bad", title, e, ""),
        Ok((file, None)) => check("bad", title, format!("It is not in {}.", file.display()), setup_again("Then restart Studio.")),
        Ok((_, Some(false))) => check("warn", title, "The installed plugin belongs to another version of the server.", setup_again("Then restart Studio.")),
        Ok((_, Some(true))) => match panel {
            Some(loaded) if loaded != shown_version() => check("warn", title, format!("This Studio still runs version {loaded}; {} is installed.", shown_version()), restart),
            _ => check("ok", title, format!("Version {} is installed.", shown_version()), ""),
        },
    }
}

/// The path has a line of its own, so that it can be copied.
fn setup_again(then: &str) -> String {
    let exe = setup::installed();
    let how = if exe.exists() { format!("Double-click\n{}", exe.display()) } else { "Run the FLEX MCP setup.".into() };
    format!("{how}\n{then}").trim_end().into()
}

fn ai_apps() -> Vec<Check> {
    let exe = setup::installed();
    let mut found = vec![];
    let (mut ready, mut unset) = (vec![], vec![]);
    for app in apps::all().into_iter().filter(|a| a.found) {
        match app.state(&exe) {
            Ok(State::Flex { off: false }) => ready.push(app.name),
            Ok(State::Flex { off: true }) => found.push(check("warn", app.name, "FLEX is there, but switched off in the app.", format!("Turn it on in {}.", app.name))),
            Ok(State::Other) => found.push(check("warn", app.name, "It still starts the original server or another copy, which can put back an older plugin.", setup_again(&format!("Then restart {}.", app.name)))),
            Ok(State::NotSet) => unset.push(app.name),
            Err(e) => found.push(check("bad", app.name, format!("Its settings file cannot be used: {e}."), format!("Correct {}", app.file.display()))),
        }
    }
    if !ready.is_empty() {
        found.push(check("ok", "AI apps", format!("FLEX is set up in {}.", ready.join(", ")), ""));
    } else if found.is_empty() {
        found.push(check("warn", "AI apps", "FLEX is not set up in any AI app.", setup_again("")));
    }
    if !unset.is_empty() {
        found.push(check("info", "AI apps", format!("Also on this PC, without FLEX: {}.", unset.join(", ")), setup_again("")));
    }
    found
}

async fn ffmpeg() -> Check {
    let (title, get) = ("FFmpeg", "Run: winget install Gyan.FFmpeg");
    let program = crate::video::program();
    let output = tokio::time::timeout(PATIENCE, crate::video::command(&program, &["-version".into()]).stdout(std::process::Stdio::piped()).output()).await;
    let Ok(Ok(output)) = output else { return check("info", title, "Not found. Only recording video needs it.", get) };
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    let version = text.strip_prefix("ffmpeg version ").and_then(|t| t.split_whitespace().next()).unwrap_or("unknown");
    let short = version.split('-').next().unwrap_or(version);
    // Builds between releases start with a letter and are newer.
    match short.split('.').next().and_then(|n| n.parse::<u32>().ok()) {
        Some(major) if major < 8 => check("warn", title, format!("Version {short} is too old for recording video."), get),
        _ => check("ok", title, format!("Version {short}, for recording video."), ""),
    }
}

async fn blender() -> Check {
    let port = crate::blender::port();
    match tokio::time::timeout(Duration::from_secs(2), tokio::net::TcpStream::connect(("127.0.0.1", port))).await {
        Ok(Ok(_)) => check("ok", "Blender", format!("Something answers on port {port}."), ""),
        _ => check("info", "Blender", format!("Not connected on port {port}. Only needed to bring models over."), "Open Blender and start its MCP add-on."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(found: &[Check]) -> Vec<String> {
        found.iter().map(|c| format!("{} {} | {}", c.state, c.text, c.fix)).collect()
    }

    #[test]
    fn the_example_is_fine() {
        let example = include_str!("../.env.example");
        assert!(problems(example).is_empty());
        // Every name in it is one we know, and a filled-in copy of its own examples is accepted.
        let filled: String = example.lines().filter_map(|l| l.strip_prefix('#')).filter(|l| !l.starts_with(' ') && l.contains('=')).map(|l| format!("{l}\n")).collect();
        assert!(filled.lines().count() > 15 && filled.lines().all(|l| KNOWN.contains(&l.split('=').next().unwrap()) || l.starts_with("TASKBOARD")), "{filled}");
    }

    #[test]
    fn finds_mistakes_in_the_file() {
        let file = "OPEN-CLOUD-API=sk-1\nroblox_creator_user_id=12\nROBLOX_CREATOR_GROUP_ID=group 7\nBLENDER_PORT=1\nBLENDER_PORT=2\nsk-secret-value\nPATH_X=1\nBOARD_TOKEN_URL=https://b\nROBLOX_STUDIO_EXE=C:\\Users\\<you>\\x.exe\nGEMINI_API_KEY=k\n";
        let found = problems(file);
        let all = found.iter().map(|(s, t, f)| format!("{s} {t} | {f}")).collect::<Vec<_>>().join("\n");
        assert_eq!(
            all,
            "warn BLENDER_PORT is there twice. The one on line 5 counts. | Remove the other line.\n\
             warn BOARD_TOKEN_URL is an address without a key. | Add the key: FLEX MCP panel, Keys, name BOARD_TOKEN\n\
             bad Line 6 is not of the form NAME=value, so it is ignored. | Correct the line, or put a # in front of it.\n\
             bad OPEN-CLOUD-API is not a name that FLEX knows, so it is not used. | Rename it to ROBLOX_OPEN_CLOUD_API_KEY\n\
             info PATH_X is not used by FLEX. | \n\
             bad ROBLOX_CREATOR_GROUP_ID must be a number. | Copy only the digits.\n\
             bad ROBLOX_STUDIO_EXE still holds the example text. | Fill in your own value, or put a # in front of the line.\n\
             bad roblox_creator_user_id is not a name that FLEX knows, so it is not used. | Rename it to ROBLOX_CREATOR_USER_ID"
        );
        assert!(!all.contains("sk-"));
        assert_eq!(meant("ROBLOX_OPEN_CLOUD_KEY"), Some(KEY));
        assert_eq!(meant("ROBLOX_STUDIO_PROT"), Some("ROBLOX_STUDIO_PORT"));
        assert_eq!([meant("TASKBOARD_TOKEN"), meant("GEMINI_API_KEY"), meant("GROUP_KEY")], [None; 3]);
    }

    #[test]
    fn explains_a_key() {
        let key = |more: Value| {
            let mut key = json!({ "name": "n", "authorizedUserId": 5, "enabled": true, "expired": false, "scopes": [{ "name": "asset", "operations": ["read", "write"], "userIds": ["5"], "groupIds": [] }, { "name": "game-pass", "operations": ["read"] }] });
            key.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
            key
        };
        let id = |id: &str| Some(id.to_string());
        let now = 1_800_000_000_000; // 2027-01-15
        let good = key_report(&key(json!({})), id("5"), None, now);
        assert_eq!(good.iter().map(|c| c.state).collect::<Vec<_>>(), ["ok", "info"]);
        assert!(good[0].text.ends_with("Works for uploads and models from Blender.") && good[1].fix.contains("game-pass:write") && !good[1].fix.contains("game-pass:read"));
        assert!(texts(&key_report(&key(json!({})), id("6"), None, now))[2].starts_with("warn It may not upload for user 6."));
        assert!(texts(&key_report(&key(json!({})), id("5"), id("7"), now))[2].starts_with("warn It may not upload for group 7."));
        assert!(texts(&key_report(&key(json!({})), None, None, now))[2].contains("belongs to user 5"));
        assert!(texts(&key_report(&key(json!({ "expirationTimeUtc": "2027-01-20T00:00:00Z" })), id("5"), None, now))[2].starts_with("warn It expires on 2027-01-20."));
        assert_eq!(key_report(&key(json!({ "expirationTimeUtc": "2027-03-20T00:00:00Z" })), id("5"), None, now).len(), 2);
        for (more, word) in [(json!({ "enabled": false }), "switched off"), (json!({ "expired": true }), "expired"), (json!({ "scopes": [] }), "none of the permissions")] {
            let found = key_report(&key(more), id("5"), None, now);
            assert!(found.len() == 1 && found[0].state == "bad" && found[0].text.contains(word));
        }
    }
}
