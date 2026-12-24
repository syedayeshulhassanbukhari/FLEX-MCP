//! import_from_blender: takes a model out of the open Blender, uploads it to Roblox and puts it into Studio.
//! Blender needs one of its two MCP add-ons, whose server listens on this computer.

use crate::App;
use crate::bridge::{DEFAULT_TIMEOUT_MS, Obj, obj, plain};
use crate::studio::Ask;
use crate::tools::{Reply, done, one_role, pick, text};
use serde_json::{Value, json};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const SCRIPT: &str = include_str!("export.py");
/// Longer than Blender Lab's add-on sleeps between two looks at its connections, with time for some other work.
const ANSWERS_WITHIN: Duration = Duration::from_secs(20);
const EXPORTS_WITHIN: Duration = Duration::from_secs(300);
/// Roblox refuses meshes with more.
const MAX_TRIANGLES: u64 = 20_000;

type Result<T> = std::result::Result<T, String>;

/// Both add-ons use the same port, but not the same messages.
enum AddOn {
    /// "MCP" by Blender Lab, blender.org/lab/mcp-server
    BlenderLab,
    /// "MCP for Blender", mcp-for-blender.com
    McpForBlender,
}

pub fn port() -> u16 {
    crate::env("BLENDER_PORT").and_then(|p| p.parse().ok()).unwrap_or(9876)
}

/// Sends a request and reads the answer, a JSON object that a zero byte may follow.
async fn exchange(request: &[u8]) -> Result<Value> {
    let lost = |e: std::io::Error| format!("The connection to Blender broke: {e}");
    let mut stream = TcpStream::connect(("127.0.0.1", port())).await.map_err(|_| {
        format!("Blender does not answer on port {}. Open Blender and start its MCP add-on: \"MCP\" starts in Edit > Preferences > Add-ons, \"MCP for Blender\" in the sidebar of the 3D view (N key).", port())
    })?;
    stream.write_all(request).await.map_err(lost)?;
    let mut answer = vec![];
    loop {
        if stream.read_buf(&mut answer).await.map_err(lost)? == 0 {
            return Err("Blender closed the connection without a complete answer.".into());
        }
        let whole = answer.strip_suffix(b"\0").unwrap_or(&answer);
        if whole.ends_with(b"}")
            && let Ok(value) = serde_json::from_slice(whole)
        {
            return Ok(value);
        }
    }
}

/// Each add-on understands only one of these two requests, so the answer tells which one is running.
async fn add_on() -> Result<AddOn> {
    let lab = exchange(b"{\"type\":\"ping\"}\0");
    let other = async {
        match exchange(b"{\"type\":\"ping\"}").await {
            Ok(answer) if answer["result"]["pong"] == true => {}
            _ => std::future::pending().await, // Blender Lab's add-on waited for the zero byte until it gave up
        }
    };
    let first = async {
        tokio::select! {
            biased; // connects the first one first, because Blender without a window serves one connection at a time
            answer = lab => answer.map(|_| AddOn::BlenderLab),
            () = other => Ok(AddOn::McpForBlender),
        }
    };
    tokio::time::timeout(ANSWERS_WITHIN, first).await.unwrap_or_else(|_| Err("Blender is running but did not answer. It may be busy, for example rendering; try again when it is done.".into()))
}

async fn export(file: &Path, names: &Value) -> Result<Obj> {
    // A JSON text is also a Python one, and in quotes it can hold no code.
    let literal = |value: &Value| format!("json.loads({})", json!(value.to_string()));
    let code = SCRIPT.replacen("FILE, NAMES", &format!("{}, {}", literal(&json!(file)), literal(names)), 1);
    let add_on = add_on().await?;
    let request = match add_on {
        AddOn::BlenderLab => format!("{}\0", json!({ "type": "execute", "code": code, "strict_json": true })),
        AddOn::McpForBlender => json!({ "type": "execute_code", "params": { "code": code } }).to_string(),
    };
    let answer = tokio::time::timeout(EXPORTS_WITHIN, exchange(request.as_bytes())).await.map_err(|_| "Blender did not finish the export within 5 minutes.".to_string())??;
    let printed = match add_on {
        AddOn::BlenderLab => &answer["stdout"],
        AddOn::McpForBlender => &answer["result"]["result"],
    };
    let result = printed.as_str().and_then(|out| out.lines().rev().find_map(|line| line.strip_prefix("ROBLOX "))).and_then(|line| serde_json::from_str::<Value>(line).ok()).map(obj);
    let Some(result) = result else {
        return Err(format!("Blender could not run the export: {}", crate::tools::bounded(answer["message"].as_str().unwrap_or("no reason given"))));
    };
    match text(&result, "error") {
        Some(error) => Err(error.into()),
        None => Ok(result),
    }
}

pub async fn import(app: &Arc<App>, args: &Obj) -> Reply {
    let names = args.get("object_names").filter(|n| n.as_array().is_some_and(|n| !n.is_empty())).cloned().unwrap_or(Value::Null);
    let name: String = text(args, "name").or_else(|| names[0].as_str()).map(str::trim).filter(|n| !n.is_empty()).unwrap_or("Blender model").chars().take(50).collect();
    let uploads = crate::cloud::api_key().is_some() && crate::cloud::creator(None, None).is_some();
    // Settled before anything is uploaded.
    let peer = if uploads { Some(one_role(&*app.studios().await?, "edit", text(args, "instance_id"))?) } else { None };

    // One file for each name, so repeated exports do not fill the disk.
    let file_name: String = name.chars().map(|c| if c.is_alphanumeric() || " -_".contains(c) { c } else { '_' }).collect();
    let folder = std::env::temp_dir().join("robloxstudio-mcp").join("blender");
    let file = folder.join(format!("{file_name}.glb"));
    if let Err(error) = std::fs::create_dir_all(&folder) {
        return plain(format!("Cannot create {}: {error}", folder.display()));
    }
    let exported = match export(&file, &names).await {
        Ok(exported) => exported,
        Err(error) => return plain(error),
    };
    let heavy: Vec<&String> = exported["triangles"].as_object().into_iter().flatten().filter(|(_, n)| n.as_u64() > Some(MAX_TRIANGLES)).map(|(name, _)| name).collect();
    let mut body = obj(json!({ "success": true, "file": file, "blender": exported }));
    if !heavy.is_empty() {
        body.insert("success".into(), json!(false));
        body.insert("error".into(), json!(format!("Roblox takes at most {MAX_TRIANGLES} triangles for each mesh. Reduce or split these in Blender first: {heavy:?}. Nothing was uploaded.")));
        return done(body);
    }
    let Some(peer) = peer else {
        body.insert("uploaded".into(), json!(false));
        body.insert("message".into(), json!(format!(
            "The model is saved, but not uploaded, because no Open Cloud key is set. Import the file with Import 3D in Studio, or put ROBLOX_OPEN_CLOUD_API_KEY and ROBLOX_CREATOR_USER_ID or ROBLOX_CREATOR_GROUP_ID into {} and restart the MCP server.",
            crate::setup::env_path().display()
        )));
        return done(body);
    };

    let upload = obj(json!({ "filePath": file, "assetType": "Model", "displayName": name }));
    let asset = match crate::assets::upload(app, &upload).await? {
        crate::tools::Outcome::Json(result) => result["response"]["assetId"].clone(),
        _ => Value::Null,
    };
    body.insert("uploaded".into(), json!(true));
    body.insert("assetId".into(), asset.clone());
    let mut data = obj(json!({ "assetId": crate::cloud::id_of(&asset), "parentPath": text(args, "parentPath").filter(|p| !p.is_empty()).unwrap_or("game.Workspace") }));
    data.extend(pick(args, &["position"]));
    let ask = Ask { endpoint: "/api/insert-asset", data: &data.into(), timeout_ms: DEFAULT_TIMEOUT_MS, operation_id: None, identity: None };
    // The asset exists from here on, so a failure must still name it.
    let failure = match app.ask_studio(ask, &peer.id).await {
        Ok(inserted) => {
            body.insert("inserted".into(), (*inserted).clone());
            inserted.get("error").map(|e| crate::tools::shown(Some(e), ""))
        }
        Err(error) => Some(error.message()),
    };
    if let Some(error) = failure {
        body.insert("success".into(), json!(false));
        body.insert("error".into(), json!(format!("Uploaded as asset {}, but Studio did not insert it: {error}. Do not upload it again; retry with insert_asset.", crate::tools::shown(Some(&asset), "?"))));
    }
    done(body)
}
