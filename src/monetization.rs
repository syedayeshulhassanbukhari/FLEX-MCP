//! manage_monetization: developer products and game passes. Roblox cannot delete either, so a duplicate stays for good.

use crate::App;
use crate::bridge::{Obj, now_ms, obj};
use crate::cloud::{self, CloudError, id_of, whole};
use crate::experience::{Stop, explain, filled, flag, id_argument, invalid, only_fields, refuse, require_key, robux, string, universe};
use crate::tools::{Reply, done, iso_time, text};
use reqwest::Method;
use reqwest::multipart::{Form, Part};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, Weak};

/// 200 pages of 50 items. A universe with more is checked no further, and nothing is created.
const MAX_PAGES: u32 = 200;
/// Roblox shows icons at 512x512, so a larger file is almost always the wrong one.
const MAX_ICON_BYTES: usize = 10 * 1024 * 1024;
/// How long a create that may have reached Roblox blocks another create of the same name.
const UNKNOWN_FOR_MS: u64 = 10 * 60 * 1000;

/// The two APIs differ only in paths and field names.
struct Kind {
    name: &'static str,
    label: &'static str,
    api: &'static str,
    collection: &'static str,
    list: &'static str,
    id: &'static str,
    icon: &'static str,
    scope: &'static str,
}
const PRODUCT: Kind = Kind {
    name: "developer_product", label: "developer product", api: "/developer-products/v2", collection: "developer-products", list: "developerProducts", id: "productId",
    icon: "iconImageAssetId", scope: "developer-product",
};
const PASS: Kind = Kind {
    name: "game_pass", label: "game pass", api: "/game-passes/v1", collection: "game-passes", list: "gamePasses", id: "gamePassId", icon: "iconAssetId", scope: "game-pass",
};

impl Kind {
    fn path(&self, universe: u64) -> String {
        format!("{}/universes/{universe}/{}", self.api, self.collection)
    }

    /// The item as this tool reports it.
    fn item(&self, universe: u64, raw: &Value) -> Result<Obj, CloudError> {
        let Some(id) = id_of(&raw[self.id]) else { return Err(CloudError::Other(format!("Open Cloud returned a {} without a valid {}.", self.label, self.id))) };
        let words = |key: &str| raw[key].as_str().unwrap_or("");
        let mut item = obj(json!({
            "kind": self.name, "id": id, "universe_id": id_of(&raw["universeId"]).unwrap_or(universe), "name": words("name"), "description": words("description"),
            "for_sale": raw["isForSale"] == true, "price": whole(&raw["priceInformation"]["defaultPriceInRobux"]), "managed_pricing": raw["isManagedPricingEnabled"] == true,
            "icon_asset_id": id_of(&raw[self.icon]),
        }));
        for (from, to) in [("createdTimestamp", "created_at"), ("updatedTimestamp", "updated_at")] {
            item.extend(raw[from].as_str().map(|time| (to.into(), json!(time))));
        }
        item.extend(raw["isImmutable"].as_bool().filter(|_| self.name == PRODUCT.name).map(|fixed| ("immutable".into(), json!(fixed))));
        Ok(item)
    }

    async fn list(&self, universe: u64, page: Option<&str>) -> Result<(Vec<Obj>, Option<String>), CloudError> {
        let query: Vec<(&str, String)> = page.map(|token| ("pageToken", token.to_string())).into_iter().collect();
        let reply = cloud::get(&format!("{}/creator", self.path(universe)), &query).await?;
        let Some(rows) = reply[self.list].as_array() else { return Err(CloudError::Other(format!("Open Cloud returned a {} list without {}.", self.label, self.list))) };
        let items = rows.iter().map(|row| self.item(universe, row)).collect::<Result<Vec<_>, _>>()?;
        forget(&items);
        Ok((items, reply["nextPageToken"].as_str().filter(|t| !t.is_empty()).map(str::to_string)))
    }
    async fn get(&self, universe: u64, id: u64) -> Result<Obj, CloudError> {
        let item = self.item(universe, &cloud::get(&format!("{}/{id}/creator", self.path(universe)), &[]).await?)?;
        forget(std::slice::from_ref(&item));
        Ok(item)
    }
}

// --- names ----------------------------------------------------------------------------------------

fn comparable(name: &str) -> String {
    name.trim().to_lowercase()
}
fn name_key(universe: u64, kind: &str, name: &str) -> String {
    format!("{universe}:{kind}:{}", comparable(name))
}

/// When the last create of each name ended without a known outcome.
fn unknown_creates() -> MutexGuard<'static, HashMap<String, u64>> {
    static UNKNOWN: LazyLock<Mutex<HashMap<String, u64>>> = LazyLock::new(Mutex::default);
    UNKNOWN.lock().unwrap_or_else(|p| p.into_inner())
}

/// An item that Roblox lists settles any unknown create of its name.
fn forget(items: &[Obj]) {
    let mut unknown = unknown_creates();
    for item in items {
        unknown.remove(&name_key(item["universe_id"].as_u64().unwrap_or(0), item["kind"].as_str().unwrap_or(""), item["name"].as_str().unwrap_or("")));
    }
}

/// Only one call at a time may look for a name and claim it. Other processes are not coordinated.
async fn lock_name(key: &str) -> tokio::sync::OwnedMutexGuard<()> {
    static LOCKS: Mutex<Vec<(String, Weak<tokio::sync::Mutex<()>>)>> = Mutex::new(vec![]);
    let lock = {
        let mut locks = LOCKS.lock().unwrap_or_else(|p| p.into_inner());
        locks.retain(|(_, lock)| lock.strong_count() > 0);
        match locks.iter().find(|(name, _)| name == key).and_then(|(_, lock)| lock.upgrade()) {
            Some(lock) => lock,
            None => {
                let lock = Arc::new(tokio::sync::Mutex::new(()));
                locks.push((key.into(), Arc::downgrade(&lock)));
                lock
            }
        }
    };
    lock.lock_owned().await
}

/// Refuses a name that another item has, or may have after a create with an unknown outcome.
async fn check_name(kind: &Kind, universe: u64, name: &str, own_id: Option<u64>) -> Result<(), Stop> {
    let mut page: Option<String> = None;
    let mut searched = false;
    for _ in 0..MAX_PAGES {
        let (items, next) = kind.list(universe, page.as_deref()).await?;
        if let Some(taken) = items.into_iter().find(|item| item["id"].as_u64() != own_id && comparable(item["name"].as_str().unwrap_or("")) == comparable(name)) {
            let message = format!("A {} named \"{}\" already exists in universe {universe}. Update it or choose another name.", kind.label, taken["name"].as_str().unwrap_or(""));
            return refuse("duplicate_name", message, json!({ "existing": taken }));
        }
        page = next;
        if page.is_none() {
            searched = true;
            break;
        }
    }
    if !searched {
        let nothing = if own_id.is_none() { "created" } else { "changed" };
        return refuse("duplicate_check_incomplete", format!("Stopped looking for an existing {} named \"{name}\" after {MAX_PAGES} pages, so nothing was {nothing}.", kind.label), Value::Null);
    }
    let failed_at = unknown_creates().get(&name_key(universe, kind.name, name)).copied().filter(|at| now_ms().saturating_sub(*at) < UNKNOWN_FOR_MS);
    if let Some(failed_at) = failed_at {
        let nothing = if own_id.is_none() { "created" } else { "renamed" };
        let message = format!("A recent create of the {} \"{name}\" in universe {universe} may have succeeded, but no item with that name is listed yet, so nothing was {nothing}.", kind.label);
        return refuse("create_outcome_unknown", message, json!({
            "hint": "No item with this name is listed yet. If list still shows none, create can be retried after retry_after.", "retry_after": iso_time(failed_at + UNKNOWN_FOR_MS),
        }));
    }
    Ok(())
}

// --- the tool -------------------------------------------------------------------------------------

/// The changed fields as Open Cloud form fields.
type Changes = Vec<(&'static str, String)>;

/// The file's bytes decide its type, not its extension.
async fn icon(path: &str) -> Result<(Vec<u8>, &'static str, &'static str), Stop> {
    let check = |size: usize| if size > MAX_ICON_BYTES { Err(format!("image_path is {size} bytes; icons are limited to {MAX_ICON_BYTES} bytes.")) } else { Ok(()) };
    let bytes = match crate::rbxm::read_file(Path::new(path), "image_path", check).await {
        Ok(bytes) => bytes,
        Err(error) => return invalid(error),
    };
    let (mime, name) = match bytes.as_slice() {
        [0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n', ..] => ("image/png", "icon.png"),
        [0xff, 0xd8, 0xff, ..] => ("image/jpeg", "icon.jpg"),
        [b'B', b'M', ..] => ("image/bmp", "icon.bmp"),
        _ => return invalid("image_path must be a PNG, JPEG, or BMP file."),
    };
    Ok((bytes, mime, name))
}

fn form(changes: &Changes, icon: Option<(Vec<u8>, &'static str, &'static str)>) -> Result<Form, CloudError> {
    let mut form = changes.iter().fold(Form::new(), |form, (field, value)| form.text(*field, value.clone()));
    if let Some((bytes, mime, name)) = icon {
        form = form.part("imageFile", Part::bytes(bytes).file_name(name).mime_str(mime).map_err(|e| CloudError::Other(e.to_string()))?);
    }
    Ok(form)
}

async fn create(kind: &Kind, universe: u64, name: &str, form: Form) -> Result<Obj, Stop> {
    let key = name_key(universe, kind.name, name);
    let _claim = lock_name(&key).await;
    check_name(kind, universe, name, None).await?;
    let sent = cloud::send_form(Method::POST, &kind.path(universe), form).await;
    let created = sent.and_then(|bytes| {
        let raw: Value = serde_json::from_slice(&bytes).map_err(|e| CloudError::Other(format!("Roblox sent an unreadable answer: {e}")))?;
        kind.item(universe, &raw)
    });
    match created {
        Ok(item) => {
            unknown_creates().remove(&key);
            Ok(item)
        }
        // Roblox answered and refused.
        Err(error @ CloudError::Http { status: ..500, .. }) => Err(error.into()),
        // Everything else, such as a timeout, can hide a create that worked.
        Err(error) => {
            let now = now_ms();
            let mut unknown = unknown_creates();
            unknown.retain(|_, at| now.saturating_sub(*at) < UNKNOWN_FOR_MS);
            unknown.insert(key, now);
            let reason = match &error {
                CloudError::Http { status, message, .. } => format!("HTTP {status}: {message}"),
                other => other.message(),
            };
            refuse("create_outcome_unknown", format!("Could not confirm whether the {} \"{name}\" was created in universe {universe}: {reason}", kind.label), json!({
                "hint": "An item may have been created; run list (or get) before retrying create.", "retry_after": iso_time(now + UNKNOWN_FOR_MS),
            }))
        }
    }
}

async fn run(app: &Arc<App>, args: &Obj, kind: &Kind, scopes: &[String]) -> Result<Obj, Stop> {
    const ITEM: [&str; 6] = ["name", "description", "price", "for_sale", "managed_pricing", "image_path"];
    const FIELDS: [&str; 8] = ["id", "page_token", "name", "description", "price", "for_sale", "managed_pricing", "image_path"];
    let action = text(args, "action").unwrap_or("");
    let allowed: Vec<&str> = match action {
        "list" => vec!["page_token"],
        "get" => vec!["id"],
        "create" => ITEM.to_vec(),
        _ => [&["id"], &ITEM[..]].concat(),
    };
    only_fields(args, action, &FIELDS, &allowed)?;
    let (named_universe, id, page) = (id_argument(args, "universe_id")?, id_argument(args, "id")?, filled(args, "page_token")?);
    let (name, description, price) = (filled(args, "name")?.map(str::trim), string(args, "description")?, robux(args, "price", 1)?);
    let (for_sale, managed, image) = (flag(args, "for_sale")?, flag(args, "managed_pricing")?, filled(args, "image_path")?);
    if id.is_none() && matches!(action, "get" | "update") {
        return invalid(format!("id is required for action={action}."));
    }
    if action == "create" {
        if name.is_none() {
            return invalid("name is required for action=create.");
        }
        if for_sale == Some(true) && price.is_none() {
            return invalid("price is required to create an item with for_sale=true.");
        }
    }
    let for_sale = for_sale.or((action == "create").then_some(false));
    let changes: Changes = [
        ("name", name.map(str::to_string)), ("description", description.map(str::to_string)), ("price", price.map(|p| p.to_string())),
        ("isForSale", for_sale.map(|on| on.to_string())), ("isManagedPricingEnabled", managed.map(|on| on.to_string())),
    ]
    .into_iter()
    .filter_map(|(field, value)| Some((field, value?)))
    .collect();
    if action == "update" && changes.is_empty() && image.is_none() {
        return invalid("update needs at least one of name, description, price, for_sale, managed_pricing, or image_path.");
    }
    require_key(scopes)?;
    // Local mistakes show before Studio or Roblox hears anything.
    let icon = match image {
        Some(path) => Some(icon(path).await?),
        None => None,
    };
    let universe = universe(app, args, named_universe).await?;
    match (action, id, name) {
        ("list", ..) => {
            let (items, next) = kind.list(universe, page).await?;
            let mut out = obj(json!({ "kind": kind.name, "universe_id": universe, "items": items }));
            out.extend(next.map(|token| ("next_page_token".into(), json!(token))));
            Ok(out)
        }
        ("get", Some(id), _) => Ok(obj(json!({ "item": kind.get(universe, id).await? }))),
        ("create", _, Some(name)) => Ok(obj(json!({ "created": true, "item": create(kind, universe, name, form(&changes, icon)?).await? }))),
        (_, Some(id), name) => {
            // A rename claims the new name, so that it cannot race a create of that name.
            let _claim = match name {
                Some(name) => {
                    let claim = lock_name(&name_key(universe, kind.name, name)).await;
                    check_name(kind, universe, name, Some(id)).await?;
                    Some(claim)
                }
                None => None,
            };
            cloud::send_form(Method::PATCH, &format!("{}/{id}", kind.path(universe)), form(&changes, icon)?).await?;
            Ok(obj(match kind.get(universe, id).await {
                Ok(item) => json!({ "updated": true, "item": item }),
                Err(error) => json!({ "updated": true, "item": null, "warnings": [format!("The update succeeded, but reading the item back failed: {}", error.message())] }),
            }))
        }
        _ => invalid("action must be list, get, create, or update."),
    }
}

pub async fn tool(app: &Arc<App>, args: &Obj) -> Reply {
    let refusal = |message: &str| done(json!({ "error": "invalid_argument", "message": message }));
    let writes = match text(args, "action") {
        Some("list" | "get") => false,
        Some("create" | "update") => true,
        _ => return refusal("action must be list, get, create, or update."),
    };
    let kind = match text(args, "kind") {
        Some("developer_product") => &PRODUCT,
        Some("game_pass") => &PASS,
        _ => return refusal("kind must be developer_product or game_pass."),
    };
    let scopes: Vec<String> = ["read", "write"].iter().take(if writes { 2 } else { 1 }).map(|access| format!("{}:{access}", kind.scope)).collect();
    match run(app, args, kind, &scopes).await {
        Ok(body) | Err(Stop::Refused(body)) => done(body),
        Err(Stop::Tool(error)) => Err(error),
        Err(Stop::Cloud(error)) => match explain(&error, &scopes, "Check id, kind, and universe_id.", None) {
            Some(body) => done(body),
            None => Err(error.into()),
        },
    }
}
