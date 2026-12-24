//! manage_experience, and what it shares with manage_monetization: argument checks and stable error codes.

use crate::App;
use crate::bridge::{DEFAULT_TIMEOUT_MS, Obj, ToolError, obj};
use crate::cloud::{self, CloudError, id_of, whole};
use crate::studio::Ask;
use crate::tools::{NO_FANOUT, Reply, Target, done, one_peer, text};
use serde_json::{Value, json};
use std::sync::Arc;

const MAX_ID: u64 = (1 << 53) - 1;
const MAX_ROBUX: u64 = 1_000_000_000;

/// The names callers use and the fields Open Cloud uses.
const DEVICES: [(&str, &str); 5] = [("desktop", "desktopEnabled"), ("mobile", "mobileEnabled"), ("tablet", "tabletEnabled"), ("console", "consoleEnabled"), ("vr", "vrEnabled")];
const LINKS: [(&str, &str); 7] = [
    ("facebook", "facebookSocialLink"), ("twitter", "twitterSocialLink"), ("youtube", "youtubeSocialLink"), ("twitch", "twitchSocialLink"),
    ("discord", "discordSocialLink"), ("roblox_group", "robloxGroupSocialLink"), ("guilded", "guildedSocialLink"),
];

/// Why a call ended early. A refusal is an ordinary reply with a stable error code.
pub enum Stop {
    Refused(Obj),
    Cloud(CloudError),
    Tool(ToolError),
}
impl From<CloudError> for Stop {
    fn from(error: CloudError) -> Self {
        Self::Cloud(error)
    }
}
impl From<ToolError> for Stop {
    fn from(error: ToolError) -> Self {
        Self::Tool(error)
    }
}

pub fn refuse<T>(code: &str, message: impl Into<String>, details: Value) -> Result<T, Stop> {
    let mut body = obj(json!({ "error": code, "message": message.into() }));
    body.extend(obj(details));
    Err(Stop::Refused(body))
}
pub fn invalid<T>(message: impl Into<String>) -> Result<T, Stop> {
    refuse("invalid_argument", message, Value::Null)
}

// --- arguments ------------------------------------------------------------------------------------

pub fn given<'a>(args: &'a Obj, key: &str) -> Option<&'a Value> {
    args.get(key).filter(|v| !v.is_null())
}
fn number(args: &Obj, key: &str, least: u64, most: u64, rule: &str) -> Result<Option<u64>, Stop> {
    let Some(value) = given(args, key) else { return Ok(None) };
    whole(value).filter(|n| (least..=most).contains(n)).map_or_else(|| invalid(format!("{key} must be {rule}.")), |n| Ok(Some(n)))
}
pub fn id_argument(args: &Obj, key: &str) -> Result<Option<u64>, Stop> {
    number(args, key, 1, MAX_ID, "a positive whole number")
}
pub fn robux(args: &Obj, key: &str, least: u64) -> Result<Option<u64>, Stop> {
    number(args, key, least, MAX_ROBUX, &format!("a whole number of Robux from {least} to {MAX_ROBUX}"))
}
pub fn string<'a>(args: &'a Obj, key: &str) -> Result<Option<&'a str>, Stop> {
    given(args, key).map_or(Ok(None), |v| v.as_str().map_or_else(|| invalid(format!("{key} must be a string.")), |t| Ok(Some(t))))
}
/// Refuses blank text but returns the rest unchanged, since a path may end in a space.
pub fn filled<'a>(args: &'a Obj, key: &str) -> Result<Option<&'a str>, Stop> {
    match string(args, key)? {
        Some(text) if text.trim().is_empty() => invalid(format!("{key} must not be empty.")),
        text => Ok(text),
    }
}
pub fn flag(args: &Obj, key: &str) -> Result<Option<bool>, Stop> {
    given(args, key).map_or(Ok(None), |v| v.as_bool().map_or_else(|| invalid(format!("{key} must be true or false.")), |b| Ok(Some(b))))
}

/// Refuses arguments that this action would silently ignore, such as a price for `get`.
pub fn only_fields(args: &Obj, action: &str, every: &[&str], allowed: &[&str]) -> Result<(), Stop> {
    match every.iter().find(|key| given(args, key).is_some() && !allowed.contains(key)) {
        Some(key) => invalid(format!("{key} is not used by action={action}.")),
        None => Ok(()),
    }
}

pub fn require_key(scopes: &[String]) -> Result<(), Stop> {
    if cloud::api_key().is_some() {
        return Ok(());
    }
    let (with, details) = if scopes.is_empty() { (String::new(), Value::Null) } else { (format!(" with {}", scopes.join(" and ")), json!({ "required_scopes": scopes })) };
    refuse("missing_api_key", format!("ROBLOX_OPEN_CLOUD_API_KEY is not set. Create an Open Cloud API key{with} for this experience."), details)
}

/// The universe the caller named, or the one of the place open in Studio.
pub async fn universe(app: &Arc<App>, args: &Obj, named: Option<u64>) -> Result<u64, Stop> {
    if let Some(id) = named {
        return Ok(id);
    }
    let peer = one_peer(&*app.studios().await?, &Target::Role(None), text(args, "instance_id"), NO_FANOUT).map_err(|error| match error {
        ToolError::Routing { code, message, data } => ToolError::Routing { code, message: format!("{message} Pass universe_id to skip Studio."), data },
        other => other,
    })?;
    let ask = Ask { endpoint: "/api/place-info", data: &json!({}), timeout_ms: DEFAULT_TIMEOUT_MS, operation_id: None, identity: None };
    let info = app.ask_studio(ask, &peer.id).await?;
    match whole(&info["gameId"]).filter(|id| *id > 0) {
        Some(id) => Ok(id),
        None => refuse("unpublished_place", "The connected Studio place is not published, so it has no universe. Publish it or pass universe_id.", Value::Null),
    }
}

/// A failure status from Open Cloud as a stable error code with a hint.
pub fn explain(error: &CloudError, scopes: &[String], not_found: &str, conflict: Option<&str>) -> Option<Obj> {
    let CloudError::Http { status, message, field, hint } = error else { return None };
    let mut body = obj(match status {
        401 => json!({ "error": "unauthorized", "message": message, "hint": "Check ROBLOX_OPEN_CLOUD_API_KEY." }),
        403 if scopes.is_empty() => json!({ "error": "forbidden", "message": message, "hint": "Add this experience to the API key." }),
        403 => json!({ "error": "forbidden", "message": message, "required_scopes": scopes, "hint": "Grant these scopes to the API key and add this experience to it." }),
        404 => json!({ "error": "not_found", "message": message, "hint": not_found }),
        409 => json!({ "error": "conflict", "message": message }),
        429 => json!({ "error": "rate_limited", "message": message, "hint": "Wait before retrying." }),
        400..500 => json!({ "error": "invalid_request", "message": message }),
        _ => json!({ "error": "open_cloud_error", "message": message, "status": status }),
    });
    match status {
        409 => body.extend(conflict.map(|hint| ("hint".into(), json!(hint)))),
        400 | 402 | 405..=428 | 430..500 => {
            body.extend(field.as_ref().map(|f| ("field".into(), json!(f))));
            body.extend(hint.as_ref().map(|h| ("hint".into(), json!(h))));
        }
        _ => {}
    }
    Some(body)
}

// --- the experience -------------------------------------------------------------------------------

/// The changes as Open Cloud fields. Null clears a field.
struct Request {
    universe_id: Option<u64>,
    place_id: Option<u64>,
    universe: Obj,
    place: Obj,
    update: bool,
}

fn names(table: &[(&str, &str)]) -> String {
    table.iter().map(|(name, _)| *name).collect::<Vec<_>>().join(", ")
}
fn field_of(table: &[(&'static str, &'static str)], name: Option<&str>) -> Option<(&'static str, &'static str)> {
    table.iter().find(|(known, _)| Some(*known) == name).copied()
}

fn devices(args: &Obj) -> Result<Obj, Stop> {
    let Some(value) = given(args, "devices") else { return Ok(Obj::new()) };
    let Some(devices) = value.as_object() else { return invalid("devices must be an object of device names to true or false.") };
    let mut out = Obj::new();
    for (device, enabled) in devices {
        let Some((_, field)) = field_of(&DEVICES, Some(device)) else { return invalid(format!("devices.{device} is not one of {}.", names(&DEVICES))) };
        match enabled {
            Value::Null => {}
            Value::Bool(enabled) => drop(out.insert(field.into(), json!(enabled))),
            _ => return invalid(format!("devices.{device} must be true or false.")),
        }
    }
    Ok(out)
}

fn links(args: &Obj) -> Result<Obj, Stop> {
    let mut out = Obj::new();
    if let Some(value) = given(args, "social_links") {
        let Some(entries) = value.as_array() else { return invalid("social_links must be an array of { kind, title, uri }.") };
        for entry in entries {
            let Some((kind, field)) = field_of(&LINKS, entry["kind"].as_str()) else { return invalid(format!("social_links entries need a kind from {}.", names(&LINKS))) };
            let uri = match &entry["uri"] {
                Value::Null => return invalid(format!("social_links {kind} uri is required.")),
                Value::String(uri) if uri.trim().is_empty() => return invalid(format!("social_links {kind} uri must not be empty.")),
                Value::String(uri) => uri.trim(),
                _ => return invalid(format!("social_links {kind} uri must be a string.")),
            };
            let title = match &entry["title"] {
                Value::Null => "",
                Value::String(title) => title,
                _ => return invalid(format!("social_links {kind} title must be a string.")),
            };
            if out.insert(field.into(), json!({ "title": title, "uri": uri })).is_some() {
                return invalid(format!("social_links lists {kind} more than once."));
            }
        }
    }
    if let Some(value) = given(args, "remove_social_links") {
        let Some(kinds) = value.as_array() else { return invalid("remove_social_links must be an array of link kinds.") };
        for kind in kinds {
            let Some((kind, field)) = field_of(&LINKS, kind.as_str()) else { return invalid(format!("remove_social_links entries must be one of {}.", names(&LINKS))) };
            if out.get(field).is_some_and(|link| !link.is_null()) {
                return invalid(format!("{kind} cannot be set and removed in one call."));
            }
            out.insert(field.into(), Value::Null);
        }
    }
    Ok(out)
}

fn parse(args: &Obj) -> Result<Request, Stop> {
    const FIELDS: [&str; 11] = [
        "place_id", "name", "description", "server_size", "voice_chat_enabled", "private_server_price", "disable_private_servers", "devices", "social_links",
        "remove_social_links", "confirm",
    ];
    let action = text(args, "action");
    // Open Cloud ignores visibility, and the older API could make an experience private but refused to make it
    // public again. Something that can only go private could take a game down for good.
    if action == Some("set_visibility") || given(args, "visibility").is_some() {
        return refuse("visibility_not_supported", "manage_experience cannot make an experience public or private. Open Cloud ignores visibility changes, and Roblox can refuse to make an experience public through an API key. Use Creator Hub or Studio's Game Settings.", Value::Null);
    }
    let update = match action {
        Some("get") => false,
        Some("update") => true,
        _ => return invalid("action must be get or update."),
    };
    only_fields(args, if update { "update" } else { "get" }, &FIELDS, if update { &FIELDS } else { &["place_id"] })?;
    let (universe_id, place_id) = (id_argument(args, "universe_id")?, id_argument(args, "place_id")?);

    let price = robux(args, "private_server_price", 0)?;
    let disable = flag(args, "disable_private_servers")?;
    if disable == Some(false) {
        return invalid("disable_private_servers only accepts true; set private_server_price to enable them.");
    }
    if disable.is_some() && price.is_some() {
        return invalid("Pass either private_server_price or disable_private_servers, not both.");
    }
    let mut universe = Obj::new();
    universe.extend(flag(args, "voice_chat_enabled")?.map(|on| ("voiceChatEnabled".into(), json!(on))));
    if price.is_some() || disable.is_some() {
        universe.insert("privateServerPriceRobux".into(), json!(price));
    }
    universe.extend(devices(args)?);
    universe.extend(links(args)?);

    let mut place = Obj::new();
    place.extend(filled(args, "name")?.map(|name| ("displayName".into(), json!(name.trim()))));
    place.extend(string(args, "description")?.map(|text| ("description".into(), json!(text))));
    place.extend(id_argument(args, "server_size")?.map(|size| ("serverSize".into(), json!(size))));
    let confirmed = flag(args, "confirm")? == Some(true);
    if update && universe.is_empty() && place.is_empty() {
        return invalid("update needs at least one of name, description, server_size, voice_chat_enabled, private_server_price, disable_private_servers, devices, social_links, or remove_social_links.");
    }
    // Neither can be undone.
    let warning = match universe.get("privateServerPriceRobux") {
        Some(Value::Null) => Some("Disabling private servers shuts down every active private server."),
        Some(_) => Some("Setting the private server price cancels every existing private server subscription."),
        None => None,
    };
    if let Some(warning) = warning.filter(|_| !confirmed) {
        return refuse("confirmation_required", format!("{warning} Repeat the call with confirm=true to proceed."), Value::Null);
    }
    Ok(Request { universe_id, place_id, universe, place, update })
}

/// The id at the end of a resource path such as universes/1/places/2.
fn last_id(path: &Value) -> Option<u64> {
    path.as_str().and_then(|p| p.rsplit('/').next()).and_then(|id| id_of(&json!(id)))
}
fn times(source: &Value, out: &mut Obj) {
    for (from, to) in [("createTime", "created_at"), ("updateTime", "updated_at")] {
        out.extend(source[from].as_str().map(|time| (to.into(), json!(time))));
    }
}
fn price_of(universe: &Value) -> Option<u64> {
    whole(&universe["privateServerPriceRobux"])
}
fn link_of<'a>(universe: &'a Value, field: &str) -> Option<(&'a str, &'a str)> {
    let link = &universe[field];
    link["uri"].as_str().filter(|uri| !uri.is_empty()).map(|uri| (link["title"].as_str().unwrap_or(""), uri))
}

struct Snapshot {
    universe_id: u64,
    place_id: u64,
    universe: Value,
    place: Value,
}

fn root_place(universe_id: u64, universe: &Value) -> Result<u64, Stop> {
    match last_id(&universe["rootPlace"]) {
        Some(id) => Ok(id),
        None => refuse("no_root_place", format!("Universe {} has no root place. Pass place_id.", last_id(&universe["path"]).unwrap_or(universe_id)), Value::Null),
    }
}

/// The title and description belong to the root place, which is the default.
async fn read(universe_id: u64, place_id: Option<u64>) -> Result<Snapshot, Stop> {
    let universe = cloud::get(&format!("/cloud/v2/universes/{universe_id}"), &[]).await?;
    let place_id = place_id.map_or_else(|| root_place(universe_id, &universe), Ok)?;
    let place = cloud::get(&format!("/cloud/v2/universes/{universe_id}/places/{place_id}"), &[]).await?;
    Ok(Snapshot { universe_id, place_id, universe, place })
}

fn public(snapshot: &Snapshot) -> Obj {
    let Snapshot { universe_id, place_id, universe, place } = snapshot;
    let text = |source: &Value, key: &str| source[key].as_str().unwrap_or("").to_string();
    let owner = last_id(&universe["group"]).map_or_else(|| json!({ "user_id": last_id(&universe["user"]) }), |id| json!({ "group_id": id }));
    let links: Obj = LINKS.iter().filter_map(|(kind, field)| link_of(universe, field).map(|(title, uri)| ((*kind).into(), json!({ "title": title, "uri": uri })))).collect();
    let devices: Obj = DEVICES.iter().map(|(device, field)| ((*device).into(), json!(universe[*field] == true))).collect();
    let mut whole_universe = obj(json!({
        "universe_id": last_id(&universe["path"]).unwrap_or(*universe_id), "name": text(universe, "displayName"), "description": text(universe, "description"),
        "visibility": text(universe, "visibility").to_lowercase(), "owner": owner, "age_rating": text(universe, "ageRating"), "voice_chat_enabled": universe["voiceChatEnabled"] == true,
        "private_server_price": price_of(universe), "devices": devices, "social_links": links, "root_place_id": last_id(&universe["rootPlace"]),
    }));
    times(universe, &mut whole_universe);
    let mut one_place = obj(json!({
        "place_id": last_id(&place["path"]).unwrap_or(*place_id), "universe_id": universe_id, "name": text(place, "displayName"), "description": text(place, "description"),
        "server_size": id_of(&place["serverSize"]), "root": place["root"] == true,
    }));
    times(place, &mut one_place);
    obj(json!({ "universe": whole_universe, "place": one_place }))
}

/// Roblox stores links in one form, for example without "www." and the last slash.
fn link_target(uri: &str) -> String {
    match reqwest::Url::parse(uri) {
        Ok(url) => {
            let host = url.host_str().unwrap_or("").to_lowercase();
            let query = url.query().filter(|q| !q.is_empty()).map_or_else(String::new, |q| format!("?{q}"));
            format!("{}{}{query}", host.strip_prefix("www.").unwrap_or(&host), url.path().trim_end_matches('/'))
        }
        Err(_) => uri.into(),
    }
}

/// The requested changes that Roblox does not show yet, by argument name.
fn unconfirmed(snapshot: &Snapshot, request: &Request) -> Vec<String> {
    let mut fields = vec![];
    for (field, argument) in [("displayName", "name"), ("description", "description"), ("serverSize", "server_size")] {
        let shown = if field == "serverSize" { json!(id_of(&snapshot.place[field])) } else { json!(snapshot.place[field].as_str().unwrap_or("")) };
        if request.place.get(field).is_some_and(|wanted| *wanted != shown) {
            fields.push(argument.to_string());
        }
    }
    let wanted = |field: &str| request.universe.get(field);
    let on = |field: &str| json!(snapshot.universe[field] == true);
    if wanted("voiceChatEnabled").is_some_and(|v| *v != on("voiceChatEnabled")) {
        fields.push("voice_chat_enabled".into());
    }
    if wanted("privateServerPriceRobux").is_some_and(|v| *v != json!(price_of(&snapshot.universe))) {
        fields.push("private_server_price".into());
    }
    fields.extend(DEVICES.iter().filter(|(_, field)| wanted(field).is_some_and(|v| *v != on(field))).map(|(device, _)| format!("devices.{device}")));
    for (kind, field) in LINKS {
        let Some(link) = wanted(field) else { continue };
        let same = match (link_of(&snapshot.universe, field), link["uri"].as_str()) {
            (None, None) => true,
            (Some((title, uri)), Some(wanted)) => link_target(uri) == link_target(wanted) && link["title"] == title,
            _ => false,
        };
        if !same {
            fields.push(format!("social_links.{kind}"));
        }
    }
    fields
}

/// Sends the changes. A field that the mask names but the body lacks is cleared.
async fn patch(path: String, changes: &Obj) -> Result<(), CloudError> {
    let mask = changes.keys().cloned().collect::<Vec<_>>().join(",");
    let body: Obj = changes.iter().filter(|(_, value)| !value.is_null()).map(|(k, v)| (k.clone(), v.clone())).collect();
    cloud::patch(&path, &[("updateMask", mask)], &Value::Object(body)).await
}

/// What already changed, and the scope that the current step needs.
#[derive(Default)]
struct Progress {
    applied: Vec<&'static str>,
    scope: Option<&'static str>,
}

async fn run(app: &Arc<App>, args: &Obj, progress: &mut Progress) -> Result<Obj, Stop> {
    let request = parse(args)?;
    let mut scopes = vec![];
    if !request.universe.is_empty() {
        scopes.push("universe:write".to_string());
    }
    if !request.place.is_empty() {
        scopes.push("universe.place:write".to_string());
    }
    require_key(&scopes)?;
    let universe_id = universe(app, args, request.universe_id).await?;
    if !request.update {
        return Ok(public(&read(universe_id, request.place_id).await?));
    }
    let mut place_id = request.place_id;
    if !request.place.is_empty() {
        // Found before anything changes, so that a failed lookup leaves nothing half done.
        let place = match place_id {
            Some(id) => id,
            None => root_place(universe_id, &cloud::get(&format!("/cloud/v2/universes/{universe_id}"), &[]).await?)?,
        };
        place_id = Some(place);
        // The place goes first: Roblox refuses it during Team Create, and the other step can cancel subscriptions for good.
        progress.scope = Some("universe.place:write");
        patch(format!("/cloud/v2/universes/{universe_id}/places/{place}"), &request.place).await?;
        progress.applied.push("place");
    }
    if !request.universe.is_empty() {
        progress.scope = Some("universe:write");
        patch(format!("/cloud/v2/universes/{universe_id}"), &request.universe).await?;
        progress.applied.push("universe");
    }
    let mut out = obj(json!({ "updated": true }));
    match read(universe_id, place_id).await {
        Ok(snapshot) => {
            out.extend(public(&snapshot));
            let fields = unconfirmed(&snapshot, &request);
            if !fields.is_empty() {
                out.insert("warnings".into(), json!([format!(
                    "Roblox accepted the update, but reading it back still shows different values for {}. Reads can lag a few seconds behind writes; check with action=get before retrying.",
                    fields.join(", ")
                )]));
            }
        }
        Err(stop) => {
            let reason = match stop {
                Stop::Refused(body) => body["message"].as_str().unwrap_or("").to_string(),
                Stop::Cloud(error) => error.message(),
                Stop::Tool(error) => error.message(),
            };
            out.insert("warnings".into(), json!([format!("The update succeeded, but reading the experience back failed: {reason}")]));
        }
    }
    Ok(out)
}

pub async fn tool(app: &Arc<App>, args: &Obj) -> Reply {
    let mut progress = Progress::default();
    let mut body = match run(app, args, &mut progress).await {
        Ok(body) => return done(body),
        Err(Stop::Refused(body)) => body,
        Err(Stop::Tool(error)) => return Err(error),
        Err(Stop::Cloud(error)) => {
            let scopes: Vec<String> = progress.scope.iter().map(|s| (*s).to_string()).collect();
            let editing = "Roblox refuses place edits while the place is open in an active Team Create session, including one in the connected Studio. Close the place in every Studio that has it open, then retry.";
            let conflict = (progress.scope == Some("universe.place:write")).then_some(editing);
            match explain(&error, &scopes, "Check universe_id and place_id.", conflict) {
                Some(body) => body,
                None => return Err(error.into()),
            }
        }
    };
    if !progress.applied.is_empty() {
        body.insert("applied".into(), json!(progress.applied));
    }
    done(body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_changes_before_sending() {
        let parsed = |args: Value| match parse(&obj(args)) {
            Ok(request) => Ok(json!([request.universe, request.place])),
            Err(Stop::Refused(body)) => Err(body["message"].as_str().unwrap().to_string()),
            Err(_) => panic!("only refusals are expected"),
        };
        assert!(parsed(json!({ "action": "update", "private_server_price": 5 })).unwrap_err().contains("cancels every existing"));
        assert!(parsed(json!({ "action": "update", "disable_private_servers": true })).unwrap_err().contains("shuts down every active"));
        assert_eq!(parsed(json!({ "action": "update", "disable_private_servers": true, "confirm": true })).unwrap(), json!([{ "privateServerPriceRobux": null }, {}]));
        assert!(parsed(json!({ "action": "get", "name": "x" })).unwrap_err().contains("not used by action=get"));
        assert_eq!(link_target("https://www.X.com/a/"), link_target("https://x.com/a"));
    }
}
