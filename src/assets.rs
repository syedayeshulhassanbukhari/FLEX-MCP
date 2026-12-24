//! Creator Store search and previews, and uploads of local files.

use crate::App;
use crate::bridge::{DEFAULT_TIMEOUT_MS, Obj, obj, plain};
use crate::cloud::{self, CloudError, Upload, id_of, shown_id, whole};
use crate::studio::Ask;
use crate::tools::{NO_FANOUT, Outcome, Reply, Target, done, one_peer, one_role, shown, text, truthy};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};
use std::path::Path;
use std::sync::Arc;

const STORE_TYPES: [&str; 10] = ["Audio", "Model", "Decal", "Plugin", "MeshPart", "Video", "FontFamily", "Image", "Particle", "VFX"];
const SORTS: [&str; 7] = ["Relevance", "Trending", "Top", "AudioDuration", "CreateTime", "UpdatedTime", "Ratings"];
const MAX_DESCRIPTION: usize = 240;
const MAX_AUDIO_BYTES: usize = 3_000_000;
const MAX_AUDIO_TOTAL: usize = 6_000_000;
const MAX_PREVIEW_NODES: usize = 100;
/// https://create.roblox.com/docs/cloud/guides/usage-assets
const MAX_UPLOAD: usize = 20 * 1024 * 1024;
const MAX_VIDEO_UPLOAD: u64 = 3_840 * 1024 * 1024;

/// JSON text, then images or sound.
pub fn with_media(body: Value, media: Vec<Value>) -> Reply {
    if media.is_empty() {
        return done(body);
    }
    let mut content = vec![json!({ "type": "text", "text": body.to_string() })];
    content.extend(media);
    Ok(Outcome::Mcp(json!({ "content": content, "structuredContent": body })))
}

// --- the Creator Store ----------------------------------------------------------------------------

pub async fn search(args: &Obj) -> Reply {
    let kind = text(args, "assetType").unwrap_or("");
    if !STORE_TYPES.contains(&kind) {
        return plain(format!("search_assets assetType must be one of: {}", STORE_TYPES.join(", ")));
    }
    let asked = text(args, "query").map(str::trim).filter(|q| !q.is_empty());
    let effect = |suffix: &str| match asked {
        // A query that already names an effect needs no suffix.
        Some(query) if query.split(|c: char| !c.is_ascii_alphanumeric() && c != '_').any(|word| ["particle", "vfx", "effect"].iter().any(|e| word.eq_ignore_ascii_case(e))) => query.to_string(),
        Some(query) => format!("{query} {suffix}"),
        None => suffix.to_string(),
    };
    let (category, query) = match kind {
        "Image" => ("Decal", asked.map(str::to_string)),
        "Particle" => ("Model", Some(effect("particle effect"))),
        "VFX" => ("Model", Some(effect("VFX"))),
        _ => (kind, asked.map(str::to_string)),
    };
    let limit = args.get("maxResults").map_or(Some(25), |n| whole(n).filter(|n| (1..=100).contains(n)));
    let Some(limit) = limit else { return plain("search_assets maxResults must be an integer from 1 to 100") };
    let sort = args.get("sortBy").map(|s| s.as_str().filter(|s| SORTS.contains(s)));
    if sort == Some(None) {
        return plain(format!("search_assets sortBy must be one of: {}", SORTS.join(", ")));
    }
    let mut params = vec![("searchCategoryType", category.to_string()), ("maxPageSize", limit.to_string())];
    params.extend(query.clone().map(|q| ("query", q)));
    params.extend(sort.flatten().map(|s| ("sortCategory", s.to_string())));
    if truthy(args.get("robloxCreatedOnly")) {
        params.push(("userId", "1".into()));
    }
    let reply = cloud::get_public("/toolbox-service/v2/assets:search", &params).await?;
    let results: Vec<Value> = reply["creatorStoreAssets"].as_array().into_iter().flatten().filter_map(|entry| {
        let asset = &entry["asset"];
        let mut row = obj(json!({ "assetId": whole(&asset["id"]).filter(|id| *id > 0)?, "name": asset["name"], "description": short(asset["description"].as_str().unwrap_or("")) }));
        row.extend(Some(&asset["durationSeconds"]).filter(|d| d.is_number()).map(|d| ("duration".into(), d.clone())));
        Some(Value::Object(row))
    }).collect();
    let mut out = obj(json!({ "assetType": kind, "query": query.unwrap_or_default() }));
    if category != kind {
        out.insert("searchedAs".into(), json!(category));
    }
    out.extend(reply.get("totalResults").map(|n| ("totalResults".into(), n.clone())));
    out.insert("results".into(), Value::Array(results));
    done(out)
}

fn short(description: &str) -> String {
    let line = description.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() <= MAX_DESCRIPTION {
        return line;
    }
    format!("{}…", line.chars().take(MAX_DESCRIPTION - 1).collect::<String>().trim_end())
}

fn asset_id<'a>(args: &'a Obj, tool: &str) -> Result<&'a Value, crate::bridge::ToolError> {
    match args.get("assetId").filter(|id| truthy(Some(id))) {
        Some(id) => Ok(id),
        None => plain(format!("Asset ID is required for {tool}")),
    }
}

async fn asset_details(id: &str) -> Result<Value, CloudError> {
    cloud::get_public(&format!("/toolbox-service/v2/assets/{}", crate::web::encode(id)), &[]).await
}
pub async fn details(args: &Obj) -> Reply {
    done(asset_details(&shown_id(asset_id(args, "get_asset_details")?)).await?)
}

pub async fn thumbnail(args: &Obj) -> Reply {
    let id = asset_id(args, "get_asset_thumbnail")?;
    match cloud::thumbnail(&shown_id(id), text(args, "size").unwrap_or("420x420")).await {
        None => done(json!({ "error": "Thumbnail not available for this asset" })),
        Some(png) => with_media(json!({ "assetId": id, "mimeType": "image/png" }), vec![json!({ "type": "image", "data": STANDARD.encode(png), "mimeType": "image/png" })]),
    }
}

// --- preview --------------------------------------------------------------------------------------

/// The number in "123", "rbxassetid://123" or "…?id=123".
fn content_id(value: &Value) -> Option<u64> {
    let Some(text) = value.as_str().map(str::trim) else { return id_of(value) };
    let digits = |t: &str| Some(t).filter(|t| !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit())).and_then(|t| id_of(&json!(t)));
    digits(text.strip_prefix("rbxassetid://").unwrap_or(text)).or_else(|| {
        let query = text.split_once('?').map_or("", |(_, query)| query);
        query.split('&').find_map(|pair| pair.split_once('=').filter(|(key, _)| key.eq_ignore_ascii_case("id")).and_then(|(_, id)| digits(id)))
    })
}
fn sound_id(sound: &Value) -> Option<u64> {
    ["assetId", "soundId", "asset"].iter().map(|k| &sound[*k]).find(|v| !v.is_null()).and_then(content_id)
}
fn rows(value: &Value) -> Vec<&Value> {
    value.as_array().into_iter().flatten().filter(|row| row.is_object()).collect()
}
fn name_and_class(row: &Value) -> Obj {
    obj(json!({ "name": row["name"].as_str().unwrap_or(""), "className": row["className"].as_str().unwrap_or("") }))
}

/// The first nodes of the tree, up to `left` of them, and whether any were dropped.
fn hierarchy(nodes: &[&Value], left: &mut usize) -> (Vec<Value>, bool) {
    let (mut out, mut cut) = (vec![], false);
    for row in nodes {
        if *left == 0 {
            return (out, true);
        }
        *left -= 1;
        let mut node = name_and_class(row);
        if row["properties"].as_object().is_some_and(|p| !p.is_empty()) {
            node.insert("properties".into(), row["properties"].clone());
        }
        let children = rows(&row["children"]);
        if children.is_empty() {
            if row["truncated"] == true {
                node.insert("truncated".into(), json!(true));
                node.extend(row.get("childCount").filter(|n| n.as_f64().is_some_and(|n| n > 0.0)).map(|n| ("childCount".into(), n.clone())));
            }
        } else {
            let (kept, dropped) = hierarchy(&children, left);
            if kept.len() < children.len() {
                node.insert("childCount".into(), json!(children.len()));
                node.insert("truncated".into(), json!(true));
            }
            cut |= dropped;
            if !kept.is_empty() {
                node.insert("children".into(), Value::Array(kept));
            }
        }
        out.push(Value::Object(node));
    }
    (out, cut)
}

fn sound(row: &Value) -> Value {
    let mut out = name_and_class(row);
    out.extend(row["path"].as_str().filter(|p| !p.is_empty()).map(|p| ("path".into(), json!(p))));
    out.extend(sound_id(row).map(|id| ("assetId".into(), json!(id))));
    let number = |key: &str| row[key].as_f64().map(|n| (n, row[key].clone()));
    out.extend(number("volume").filter(|(n, _)| *n != 1.0).map(|(_, v)| ("volume".into(), v)));
    out.extend(number("playbackSpeed").filter(|(n, _)| *n != 1.0).map(|(_, v)| ("playbackSpeed".into(), v)));
    out.extend(number("timeLength").filter(|(n, _)| *n > 0.0).map(|(_, v)| ("duration".into(), v)));
    for key in ["looped", "autoPlay"] {
        if row[key] == true {
            out.insert(key.into(), json!(true));
        }
    }
    Value::Object(out)
}

pub async fn preview(app: &Arc<App>, args: &Obj) -> Reply {
    let id = asset_id(args, "preview_asset")?;
    let Some(most) = args.get("maxAudioPreviews").map_or(Some(3), |n| whole(n).filter(|n| (1..=5).contains(n))) else {
        return plain("maxAudioPreviews must be an integer between 1 and 5.");
    };
    let include_audio = args.get("includeAudio") != Some(&json!(false));
    let data = json!({ "assetId": id, "includeProperties": args.get("includeProperties").unwrap_or(&json!(false)), "maxDepth": args.get("maxDepth").unwrap_or(&json!(4)) });
    let peer = one_peer(&*app.studios().await?, &Target::Role(None), text(args, "instance_id"), NO_FANOUT)?;
    let ask = Ask { endpoint: "/api/preview-asset", data: &data, timeout_ms: DEFAULT_TIMEOUT_MS, operation_id: None, identity: None };
    let reply = app.ask_studio(ask, &peer.id).await?;
    if !reply.is_object() {
        return done(json!({ "assetId": id, "error": "Studio returned an invalid asset preview response." }));
    }
    if let Some(error) = reply["error"].as_str().filter(|e| !e.is_empty()) {
        return done(json!({ "assetId": id, "error": error }));
    }

    let sounds = rows(&reply["sounds"]);
    let mut wanted: Vec<(u64, usize)> = vec![];
    for sound in sounds.iter().filter_map(|s| sound_id(s)) {
        match wanted.iter_mut().find(|(id, _)| *id == sound) {
            Some((_, references)) => *references += 1,
            None => wanted.push((sound, 1)),
        }
    }
    // The asset itself can be a sound. The preview of its structure is useful even when that is unknown.
    let mut direct = false;
    if include_audio && wanted.is_empty() {
        direct = asset_details(&shown_id(id)).await.is_ok_and(|d| d["asset"]["assetTypeId"].as_f64() == Some(3.0));
        wanted.extend(whole(id).filter(|_| direct).map(|id| (id, 0)));
    }
    let (mut media, mut items, mut total, mut attempts) = (vec![], vec![], 0, 0);
    for (sound, references) in wanted.into_iter().filter(|_| include_audio) {
        let left = MAX_AUDIO_TOTAL - total;
        let mut item = obj(json!({ "assetId": sound, "status": "included" }));
        if references > 0 {
            item.insert("references".into(), json!(references));
        }
        if direct {
            item.insert("direct".into(), json!(true));
        }
        if attempts >= most {
            item.insert("status".into(), json!("skipped_limit"));
        } else if left == 0 {
            item.insert("status".into(), json!("skipped_total_size_limit"));
        } else {
            attempts += 1;
            match cloud::download_audio(sound, MAX_AUDIO_BYTES.min(left)).await {
                Ok((bytes, mime)) => {
                    total += bytes.len();
                    item.extend(obj(json!({ "mimeType": mime, "bytes": bytes.len(), "contentIndex": media.len() + 1 })));
                    media.push(json!({ "type": "audio", "data": STANDARD.encode(bytes), "mimeType": mime }));
                }
                Err(error) => {
                    item.insert("status".into(), json!("unavailable"));
                    item.insert("error".into(), json!(error.message()));
                }
            }
        }
        items.push(Value::Object(item));
    }

    let summary = &reply["summary"];
    let count = |key: &str| Some(&summary[key]).filter(|n| n.is_number()).cloned().unwrap_or(json!(0));
    let mut out = obj(json!({ "success": true, "assetId": id, "totalInstances": count("totalInstances") }));
    out.extend(summary["classCounts"].as_object().filter(|c| !c.is_empty()).map(|c| ("classes".into(), json!(c))));
    let capabilities: Vec<&str> = [
        ("hasAnimations", "animations"), ("hasSounds", "sounds"), ("hasParticles", "particles"), ("hasVfx", "vfx"), ("hasDecalsOrTextures", "decalsOrTextures"),
        ("hasMeshes", "meshes"), ("hasLights", "lights"), ("hasAttachments", "attachments"),
    ]
    .into_iter()
    .filter(|(field, _)| summary[*field] == true)
    .map(|(_, label)| label)
    .collect();
    if !capabilities.is_empty() {
        out.insert("capabilities".into(), json!(capabilities));
    }
    out.insert("security".into(), json!({ "scanDepth": "unlimited", "scripts": count("scriptCount"), "packageLinks": count("packageLinkCount") }));
    let (nodes, cut) = hierarchy(&rows(&reply["hierarchy"]), &mut { MAX_PREVIEW_NODES });
    if !nodes.is_empty() {
        out.insert("hierarchy".into(), Value::Array(nodes));
    }
    if cut {
        out.insert("hierarchyTruncated".into(), json!(true));
    }
    if !sounds.is_empty() {
        out.insert("sounds".into(), sounds.iter().map(|s| sound(s)).collect());
    }
    if direct {
        out.insert("directAudioAsset".into(), json!(true));
    }
    if include_audio {
        let mut audio = obj(json!({ "returned": media.len(), "bytes": total }));
        if !items.is_empty() {
            audio.insert("items".into(), Value::Array(items));
        }
        out.insert("audio".into(), Value::Object(audio));
    }
    with_media(Value::Object(out), media)
}

// --- uploads --------------------------------------------------------------------------------------

/// The image inside a Decal, which is what ImageLabel.Image needs. Only Studio can look it up with any sign-in.
pub async fn image_in_decal(app: &Arc<App>, decal: &str, instance_id: Option<&str>) -> Option<String> {
    // The id becomes part of a script, so it must be a number.
    id_of(&json!(decal))?;
    let code = format!(
        r#"
      local InsertService = game:GetService("InsertService")
      local ok, result = pcall(function() return InsertService:LoadAsset({decal}) end)
      if not ok then return nil end
      local decal = result:FindFirstChildWhichIsA("Decal", true)
      local id = decal and decal.Texture:match("(%d+)") or nil
      result:Destroy()
      return id
    "#
    );
    let peer = one_role(&*app.studios().await.ok()?, "edit", instance_id).ok()?;
    let ask = Ask { endpoint: "/api/execute-luau", data: &json!({ "code": code }), timeout_ms: DEFAULT_TIMEOUT_MS, operation_id: None, identity: None };
    let reply = app.ask_studio(ask, &peer.id).await.ok()?;
    Some(shown(reply.get("returnValue"), "")).filter(|id| id_of(&json!(id)).is_some())
}

pub async fn upload(app: &Arc<App>, args: &Obj) -> Reply {
    let (path, kind, name) = (text(args, "filePath").unwrap_or(""), text(args, "assetType").unwrap_or(""), text(args, "displayName").unwrap_or(""));
    let (limit, shown_limit) = if kind == "Video" { (MAX_VIDEO_UPLOAD, "3.75 GB") } else { (MAX_UPLOAD as u64, "20 MB") };
    // Checked before the file is read.
    let check = |size: usize| if size as u64 > limit { Err(format!("File exceeds Roblox's {limit}-byte ({shown_limit}) {kind} upload limit: {path}")) } else { Ok(()) };
    let bytes = match crate::rbxm::read_file(Path::new(path), "File", check).await {
        Ok(bytes) => bytes,
        Err(error) => return plain(error),
    };
    let creator = cloud::creator(text(args, "userId"), text(args, "groupId"));
    let file_name = Path::new(path).file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    let upload = Upload { kind, name, description: text(args, "description").unwrap_or(""), creator, file_name: &file_name, bytes };
    let unseen = |_| {};
    if kind == "Decal" && cloud::cookie().is_some() {
        let id = cloud::upload_image(&upload, &unseen).await?.to_string();
        return done(json!({ "done": true, "response": { "assetId": id, "displayName": name, "assetType": "Image", "decalId": null, "imageId": id } }));
    }
    if cloud::api_key().is_none() {
        let hint = if kind == "Decal" { " Alternatively, set ROBLOSECURITY to use cookie auth." } else { "" };
        return plain(format!("No auth configured for {kind} upload. Set ROBLOX_OPEN_CLOUD_API_KEY (needs asset:write scope).{hint}"));
    }
    if upload.creator.is_none() {
        return plain("Creator identity required for Open Cloud upload. Set ROBLOX_CREATOR_USER_ID or ROBLOX_CREATOR_GROUP_ID, or pass userId/groupId as parameters.");
    }
    let mut result = cloud::create_asset(&upload, &unseen).await?;
    if kind == "Decal" {
        let decal = result["response"]["assetId"].clone();
        let image = match id_of(&decal) {
            Some(id) => image_in_decal(app, &id.to_string(), None).await,
            None => None,
        };
        result["decalId"] = decal;
        result["imageId"] = json!(image);
    }
    done(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_content_ids() {
        for (text, id) in [("rbxassetid://12", Some(12)), (" 12 ", Some(12)), ("http://www.roblox.com/asset/?ID=12&v=1", Some(12)), ("rbxasset://sounds/a.mp3", None), ("", None), ("0", None)] {
            assert_eq!(content_id(&json!(text)), id, "{text}");
        }
    }

    #[test]
    fn cuts_long_trees() {
        let leaf = json!({ "name": "p", "className": "Part" });
        let tree = json!([{ "name": "m", "className": "Model", "children": vec![leaf.clone(); 120] }, leaf]);
        let (nodes, cut) = hierarchy(&rows(&tree), &mut { MAX_PREVIEW_NODES });
        assert!(cut && nodes.len() == 1 && nodes[0]["children"].as_array().unwrap().len() == 99 && nodes[0]["childCount"] == 120);
    }
}
