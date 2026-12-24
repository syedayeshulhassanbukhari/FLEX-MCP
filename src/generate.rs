//! generate_model, and the reference images it uploads first. Every upload makes a new asset, so a retry has to
//! find the earlier upload instead of repeating it.

use crate::App;
use crate::assets::image_in_decal;
use crate::bridge::{Obj, Peer, ToolError, now_ms, obj, plain, uuid, valid_operation_id};
use crate::cloud::{self, CloudError, Report, Step, Upload, id_of, whole};
use crate::images;
use crate::studio::Ask;
use crate::tools::{Outcome, Reply, bounded, done, one_role, pick, text};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Notify;

const ENDPOINT: &str = "/api/generate-model";
const LABEL: &str = "Studio Assistant Source Image";
const FILE_NAME: &str = "generate-model-reference.png";
const MAX_IMAGE_PIXELS: u64 = 8 * 1024 * 1024;
const MAX_IMAGE_SIDE: u32 = 1024;
/// By then the server that owns the port has a request that was sent to it.
const ARRIVAL_MS: u64 = 2_000;
/// Longer than the bridge keeps the generation: that is open for up to 5 minutes and kept 5 minutes more.
const RETAIN_MS: u64 = 10 * 60_000;
const MAX_RECORDS: usize = 256;

// --- the uploads of this session ------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
enum Stage {
    /// An upload, or the wait for one that Roblox accepted, is running.
    Uploading,
    Uploaded,
    /// The generation went to Studio under this operation id.
    Dispatched,
    /// Roblox made nothing, so a retry uploads again.
    Failed,
    /// An asset may exist, so the upload is never repeated.
    Unknown,
}

#[derive(Clone)]
struct Record {
    id: String,
    identity: Value,
    peer: String,
    /// The Studio this operation started on. It never changes.
    instance: String,
    stage: Stage,
    sent: bool,
    operation: Option<(&'static str, String)>,
    created: Option<String>,
    image: Option<u64>,
    error: Option<String>,
    started: u64,
    updated: u64,
}

impl Record {
    fn view(&self) -> Obj {
        let stage = match self.stage {
            Stage::Uploading => "uploading",
            Stage::Uploaded => "uploaded",
            Stage::Dispatched => "dispatched",
            Stage::Failed => "upload_failed",
            Stage::Unknown => "upload_unknown",
        };
        let mut view = obj(json!({ "stage": stage, "targetPeerId": self.peer, "targetInstanceId": self.instance, "startedAt": self.started, "updatedAt": self.updated }));
        view.extend(self.image.map(|id| ("imageAssetId".into(), json!(id))));
        view.extend(self.created.as_ref().map(|id| ("uploadedAssetId".into(), json!(id))));
        view.extend(self.operation.as_ref().map(|(provider, id)| ("remoteOperation".into(), json!({ "provider": provider, "id": id }))));
        view.extend(self.error.as_ref().map(|e| ("error".into(), json!(e))));
        view
    }

    /// The status of a model that Studio has not been asked for yet.
    fn status(&self) -> Obj {
        let failed = self.error.is_some() || matches!(self.stage, Stage::Failed | Stage::Unknown);
        let phase = if failed { "failed" } else if self.stage == Stage::Uploading { "uploading" } else { "preparing" };
        obj(json!({
            "requestId": self.id, "targetPeerId": self.peer, "queuedAt": self.started, "phase": phase, "stage": "preparing", "state": if failed { "settled" } else { "pending" },
            "outcome": if failed { "error" } else { "pending" }, "executionOutcome": "not_executed", "preparation": self.view(),
        }))
    }

    /// Whether Roblox certainly made no asset.
    fn made_nothing(&self, error: &CloudError) -> bool {
        match (error, self.created.is_some(), self.operation.is_some(), self.sent) {
            (_, false, false, false) => true,
            (_, true, ..) => false,
            (CloudError::Operation { unconfirmed, .. }, ..) => !unconfirmed,
            (CloudError::Http { status, .. }, _, false, _) => *status < 500,
            _ => false,
        }
    }
    fn failure(&self) -> ToolError {
        let error = self.error.as_deref().unwrap_or("no answer");
        match self.stage {
            Stage::Failed => refusal("reference_upload_failed", format!("Reference image upload failed: {error}")),
            _ => refusal("reference_upload_unknown", format!("Reference image upload for operation {} has an unknown outcome: {error}", self.id)),
        }
    }
}

fn refusal(code: &str, message: String) -> ToolError {
    ToolError::Request { code: code.into(), message, details: Obj::new() }
}

/// What a call has to do to get its image.
enum Next {
    Have(u64),
    Upload,
    Resume(Record),
    /// Another call with the same id is uploading it.
    Wait,
}

#[derive(Default)]
pub struct Uploads {
    records: Mutex<Vec<Record>>,
    changed: Notify,
}

impl Uploads {
    /// Runs `with` on the records, oldest change first, after dropping those that expired.
    fn with<T>(&self, with: impl FnOnce(&mut Vec<Record>) -> T) -> T {
        let mut records = self.records.lock().unwrap_or_else(|p| p.into_inner());
        let now = now_ms();
        records.retain(|r| r.stage == Stage::Uploading || now.saturating_sub(r.updated) < RETAIN_MS);
        while records.len() > MAX_RECORDS {
            let Some(oldest) = records.iter().position(|r| r.stage != Stage::Uploading) else { break };
            records.remove(oldest);
        }
        with(&mut records)
    }
    fn find(&self, id: &str) -> Option<Record> {
        self.with(|records| records.iter().find(|r| r.id == id).cloned())
    }
    fn update(&self, id: &str, change: impl FnOnce(&mut Record)) {
        self.with(|records| {
            if let Some(at) = records.iter().position(|r| r.id == id) {
                let mut record = records.remove(at);
                change(&mut record);
                record.updated = now_ms();
                records.push(record);
            }
        });
        self.changed.notify_waiters();
    }
    /// The record of this operation. An error when the id belongs to a different one.
    fn matching(&self, id: &str, identity: &Value, target: &Peer) -> Result<Option<Record>, ToolError> {
        let record = self.find(id);
        // A sent generation is bound to its peer, exactly like the bridge's record of it.
        let same = |r: &Record| r.identity == *identity && r.instance == target.instance && (r.stage != Stage::Dispatched || r.peer == target.id);
        match record {
            Some(record) if !same(&record) => Err(refusal("operation_id_collision", format!("Request {id} already identifies a different operation; nothing was uploaded or sent"))),
            record => Ok(record),
        }
    }

    /// Claims the upload, or finds out what the calls before this one already did.
    fn begin(&self, id: &str, identity: &Value, target: &Peer) -> Result<Next, ToolError> {
        let Some(record) = self.matching(id, identity, target)? else {
            let now = now_ms();
            let fresh = Record {
                id: id.into(), identity: identity.clone(), peer: target.id.clone(), instance: target.instance.clone(), stage: Stage::Uploading, sent: false,
                operation: None, created: None, image: None, error: None, started: now, updated: now,
            };
            self.with(|records| records.push(fresh));
            return Ok(Next::Upload);
        };
        let next = match (record.stage, record.image) {
            (Stage::Uploading, _) => return Ok(Next::Wait),
            (_, Some(image)) => Next::Have(image),
            (Stage::Unknown, _) if record.operation.is_some() || record.created.is_some() => Next::Resume(record.clone()),
            (Stage::Unknown, _) => {
                let error = record.error.as_deref().unwrap_or("no answer");
                return Err(refusal("reference_upload_unknown", format!("The reference image upload for operation {id} has an unknown outcome ({error}); it may have created an asset, so it is not repeated. Pass image_asset_id for an asset it created, or use a new operation_id.")));
            }
            _ => Next::Upload,
        };
        self.update(id, |r| {
            // Until it is sent, a retry may reach the same Studio through a reloaded plugin.
            r.peer = target.id.clone();
            match next {
                Next::Have(_) => {}
                Next::Resume(_) => (r.stage, r.error) = (Stage::Uploading, None),
                _ => (r.stage, r.error, r.sent, r.operation, r.created) = (Stage::Uploading, None, false, None, None),
            }
        });
        Ok(next)
    }

    /// Waits until the operation's own preparation ended: its generation was sent, or it failed.
    async fn prepared(&self, id: &str, wait_ms: u64) {
        let ended = async {
            loop {
                let changed = self.changed.notified();
                match self.find(id) {
                    Some(r) if r.stage == Stage::Uploading || (r.stage == Stage::Uploaded && r.error.is_none()) => changed.await,
                    _ => return,
                }
            }
        };
        let _ = tokio::time::timeout(Duration::from_millis(wait_ms), ended).await;
    }
}

/// The image that `next` leads to. Records every step, so that a failure can say what may exist.
async fn image_for(app: &Arc<App>, id: &str, next: Next, instance: &str, png: Vec<u8>) -> Result<u64, ToolError> {
    let report = |step: Step| {
        app.uploads.update(id, |r| match step {
            Step::Sending => r.sent = true,
            Step::Accepted(provider, operation) => r.operation = Some((provider, operation)),
            Step::Created(asset) => r.created = Some(asset),
        });
    };
    let result = match next {
        Next::Have(image) => return Ok(image),
        Next::Wait => loop {
            let changed = app.uploads.changed.notified();
            match app.uploads.find(id) {
                Some(r) if r.stage == Stage::Uploading => changed.await,
                Some(Record { image: Some(image), .. }) => return Ok(image),
                Some(record) => return Err(record.failure()),
                None => return plain(format!("The upload for operation {id} is no longer known.")),
            }
        },
        Next::Upload => upload_reference(app, png, instance, &report).await,
        Next::Resume(Record { created: Some(decal), .. }) => image_of_decal(app, &decal, instance).await,
        Next::Resume(Record { operation: Some(("user_auth", operation)), .. }) => cloud::resume_image(&operation).await,
        Next::Resume(record) => {
            let path = record.operation.map(|(_, path)| path).unwrap_or_default();
            match cloud::resume_asset(&path).await {
                Ok(result) => created_decal(app, &result, instance, &report).await,
                Err(error) => Err(error),
            }
        }
    };
    app.uploads.update(id, |r| match &result {
        Ok(image) => (r.image, r.stage) = (Some(*image), Stage::Uploaded),
        Err(error) => {
            r.stage = if r.made_nothing(error) { Stage::Failed } else { Stage::Unknown };
            r.error = Some(bounded(&error.message()));
        }
    });
    result.map_err(|error| app.uploads.find(id).map_or_else(|| error.into(), |r| r.failure()))
}

// --- the upload itself ----------------------------------------------------------------------------

/// Why this session cannot upload an image, if it cannot.
fn upload_unavailable() -> Option<&'static str> {
    if cloud::cookie().is_some() {
        None
    } else if cloud::api_key().is_none() {
        Some("image_path and image_base64 require Roblox asset upload credentials because GenerateModelAsync only accepts rbxassetid:// or rbxasset:// image inputs. Set ROBLOX_OPEN_CLOUD_API_KEY plus ROBLOX_CREATOR_USER_ID or ROBLOX_CREATOR_GROUP_ID, or pass image_asset_id.")
    } else if cloud::creator(None, None).is_none() {
        Some("Creator identity required for image upload. Set ROBLOX_CREATOR_USER_ID or ROBLOX_CREATOR_GROUP_ID, or pass image_asset_id.")
    } else {
        None
    }
}

async fn upload_reference(app: &Arc<App>, png: Vec<u8>, instance: &str, report: Report<'_>) -> Result<u64, CloudError> {
    let upload = Upload { kind: "Decal", name: LABEL, description: LABEL, creator: cloud::creator(None, None), file_name: FILE_NAME, bytes: png };
    if cloud::cookie().is_some() {
        return cloud::upload_image(&upload, report).await;
    }
    created_decal(app, &cloud::create_asset(&upload, report).await?, instance, report).await
}

async fn created_decal(app: &Arc<App>, result: &Value, instance: &str, report: Report<'_>) -> Result<u64, CloudError> {
    let Some(decal) = id_of(&result["response"]["assetId"]) else { return Err(CloudError::Other("Reference image upload did not return an asset ID.".into())) };
    report(Step::Created(decal.to_string()));
    image_of_decal(app, &decal.to_string(), instance).await
}

/// Roblox needs a moment before a new Decal can be read.
async fn image_of_decal(app: &Arc<App>, decal: &str, instance: &str) -> Result<u64, CloudError> {
    let mut last = String::new();
    for attempt in 0..10 {
        if attempt > 0 {
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        if cloud::api_key().is_some() {
            match cloud::get_public(&format!("/toolbox-service/v2/assets/{decal}"), &[]).await {
                Ok(details) => {
                    if let Some(image) = whole(&details["asset"]["textureId"]).filter(|id| *id > 0) {
                        return Ok(image);
                    }
                }
                Err(error) => last = format!(" Last resolver error: {}", error.message()),
            }
        }
        if let Some(image) = image_in_decal(app, decal, Some(instance)).await.and_then(|id| id_of(&json!(id))) {
            return Ok(image);
        }
    }
    Err(CloudError::Other(format!("Reference image upload succeeded, but the backing image asset ID could not be resolved for Decal {decal}.{last}")))
}

// --- the tool -------------------------------------------------------------------------------------

struct Request {
    payload: Obj,
    png: Option<Vec<u8>>,
    timeout_ms: u64,
    submit: bool,
}

async fn parse(args: &Obj) -> Result<Request, ToolError> {
    let filled = |key: &str| text(args, key).filter(|t| !t.is_empty());
    let prompt = text(args, "prompt").filter(|p| !p.trim().is_empty());
    let (path, encoded, asset) = (filled("image_path"), filled("image_base64"), args.get("image_asset_id").and_then(Value::as_f64));
    let sources = usize::from(path.is_some()) + usize::from(encoded.is_some()) + usize::from(asset.is_some());
    if prompt.is_none() && sources == 0 {
        return plain("generate_model requires prompt, image_path, image_base64, or image_asset_id.");
    }
    if sources > 1 {
        return plain("generate_model accepts only one image source: image_path, image_base64, or image_asset_id.");
    }
    let (schema, groups) = (filled("schema"), args.get("schema_groups").and_then(Value::as_array));
    if schema.is_some() && groups.is_some() {
        return plain("schema and schema_groups are mutually exclusive.");
    }
    if schema.is_some_and(|s| s != "Body1" && s != "Car5") {
        return plain("schema must be Body1 or Car5.");
    }
    if groups.is_some_and(|g| g.is_empty() || g.iter().any(|name| name.as_str().is_none_or(|n| n.trim().is_empty()))) {
        return plain("schema_groups must be a non-empty array of strings.");
    }
    let size = args.get("size").map(|size| ["x", "y", "z"].iter().map(|axis| Some(((*axis).to_string(), Some(&size[*axis]).filter(|n| n.as_f64().is_some_and(|n| n > 0.0))?.clone()))).collect::<Option<Obj>>());
    if size == Some(None) {
        return plain("size must be an object with positive x, y, and z numbers.");
    }
    let pixels = |bytes: Vec<u8>| images::decode_png(&bytes, MAX_IMAGE_PIXELS)?.at_most(MAX_IMAGE_SIDE).to_png();
    let png = if let Some(path) = path {
        Some(crate::rbxm::read_file(Path::new(path), "image_path", images::check_png_size).await.and_then(pixels).map_err(ToolError::Plain)?)
    } else if let Some(encoded) = encoded {
        if text(args, "image_mime_type") != Some("image/png") {
            return plain("image_mime_type must be \"image/png\" when image_base64 is provided.");
        }
        Some(images::decode_base64(encoded).and_then(pixels).map_err(ToolError::Plain)?)
    } else {
        None
    };
    if asset.is_some_and(|id| id < 1.0) {
        return plain("image_asset_id must be a positive number.");
    }
    let positive = |key: &str| match args.get(key) {
        None => Ok(None),
        Some(n) => n.as_f64().filter(|n| *n > 0.0).map_or_else(|| plain(format!("{key} must be a positive number.")), |n| Ok(Some(n as u64))),
    };
    let (triangles, timeout_ms) = (positive("max_triangles")?, positive("timeout_ms")?.unwrap_or(120_000));
    if timeout_ms > 300_000 {
        return plain("timeout_ms must be 300000 or less.");
    }
    if args.get("operation_id").is_some_and(|id| !id.as_str().is_some_and(valid_operation_id)) {
        return plain("operation_id must contain between 1 and 128 characters.");
    }
    if args.get("async").is_some_and(|a| !a.is_boolean()) {
        return plain("async must be a boolean.");
    }

    let mut payload = Obj::new();
    payload.extend(prompt.map(|p| ("prompt".into(), json!(p))));
    payload.extend(asset.map(|id| ("image".into(), json!({ "kind": "asset", "asset_id": id as u64 }))));
    payload.extend(filled("name").map(|n| ("name".into(), json!(n))));
    payload.extend(size.flatten().map(|s| ("size".into(), Value::Object(s))));
    payload.extend(triangles.map(|n| ("max_triangles".into(), json!(n))));
    if args.get("generate_textures").is_some_and(Value::is_boolean) {
        payload.extend(pick(args, &["generate_textures"]));
    }
    match groups {
        Some(groups) => payload.insert("schema_groups".into(), json!(groups)),
        None => payload.insert("schema".into(), json!(schema.unwrap_or("Body1"))),
    };
    Ok(Request { payload, png, timeout_ms, submit: args.get("async") == Some(&json!(true)) })
}

/// A bridge status, with the preparation of its image when this session made it.
fn with_preparation(app: &App, id: &str, status: Option<Value>) -> Obj {
    let known = status.is_some();
    let mut status = status.map_or_else(|| crate::tools::unretained(id), obj);
    if let Some(record) = app.uploads.find(id) {
        let is = |key: &str, value: &str| status.get(key).is_some_and(|v| v == value);
        let phase = match () {
            () if is("state", "pending") => "generating",
            () if is("state", "settled") => if is("outcome", "success") { "completed" } else { "failed" },
            () if is("outcome", "not_executed") || is("executionOutcome", "not_executed") => "failed",
            () => "unknown",
        };
        if known {
            status.insert("phase".into(), json!(phase));
        }
        status.insert("preparation".into(), Value::Object(record.view()));
    }
    status
}

/// Whether this session prepares an image under this id.
pub fn knows(app: &App, id: &str) -> bool {
    app.uploads.find(id).is_some()
}
/// The status of an operation whose image this session prepares or prepared.
pub async fn status(app: &Arc<App>, id: &str, wait_ms: u64) -> Result<Obj, ToolError> {
    let started = now_ms();
    app.uploads.prepared(id, wait_ms).await;
    loop {
        let record = app.uploads.find(id);
        if let Some(record) = record.as_ref().filter(|r| r.stage != Stage::Dispatched) {
            return Ok(record.status());
        }
        let left = wait_ms.saturating_sub(now_ms().saturating_sub(started));
        let status = app.studio_status(id, left).await?;
        // A record says "dispatched" a moment before the server that owns the port has the request.
        let on_its_way = status.is_none() && record.is_some_and(|r| now_ms().saturating_sub(r.updated) < ARRIVAL_MS);
        if !on_its_way {
            return Ok(with_preparation(app, id, status));
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn dispatch(app: &Arc<App>, request: &Request, payload: Obj, instance: Option<&str>, operation_id: Option<&str>, identity: Option<&Value>, sending: impl FnOnce(&str)) -> Reply {
    let peer = one_role(&*app.studios().await?, "edit", instance)?;
    sending(&peer.id);
    let ask = Ask { endpoint: ENDPOINT, data: &Value::Object(payload), timeout_ms: request.timeout_ms, operation_id, identity };
    if !request.submit {
        return app.ask_studio(ask, &peer.id).await.map(Outcome::Json);
    }
    let status = app.submit_to_studio(ask, &peer.id).await?;
    let id = status["requestId"].as_str().unwrap_or("").to_string();
    done(with_preparation(app, &id, Some(status)))
}

/// Studio never got the request, so a retry may send it again with the same image.
fn not_admitted(error: &ToolError) -> bool {
    match error {
        ToolError::Routing { .. } => true,
        ToolError::Request { code, details, .. } => {
            ["invalid_operation_id", "request_too_large", "request_capacity_exceeded", "primary_unsupported", "forbidden_endpoint"].contains(&code.as_str())
                && details.get("stage").is_some_and(|s| s == "queued") && details.get("outcome").is_some_and(|o| o == "not_executed")
        }
        _ => false,
    }
}

/// Another session may have started this operation. True when this process can wait for that one.
async fn already_started(app: &Arc<App>, peer: &Peer, id: &str, identity: &Value) -> Result<bool, ToolError> {
    if app.owns_port() {
        return app.bridge.joins(ENDPOINT, &peer.id, id, identity);
    }
    let Some(status) = app.studio_status(id, 0).await? else { return Ok(false) };
    let details = obj(json!({
        "requestId": id, "targetPeerId": status["targetPeerId"], "stage": status["stage"], "outcome": if status["outcome"] == "not_executed" { "not_executed" } else { "unknown" },
    }));
    let (code, message) = if status["targetPeerId"] == json!(peer.id) {
        ("operation_unverifiable", format!("The MCP server that owns port {} already holds request {id}. This server did not prepare it and cannot confirm the arguments match without repeating the preparation; use get_request_status, or retry with a new operation_id; not replayed", app.port))
    } else {
        ("operation_id_collision", format!("Request {id} already identifies a different operation; existing operation {}; not replayed", status["stage"].as_str().unwrap_or("")))
    };
    Err(ToolError::Request { code: code.into(), message, details })
}

async fn run(app: &Arc<App>, args: &Obj) -> Reply {
    let mut request = parse(args).await?;
    let (instance_id, operation_id) = (text(args, "instance_id"), text(args, "operation_id"));
    let Some(png) = request.png.take() else { return dispatch(app, &request, request.payload.clone(), instance_id, operation_id, None, |_| {}).await };
    if let Some(reason) = upload_unavailable() {
        return plain(reason);
    }
    // The target is settled before anything is uploaded, and a retry that names no Studio returns to its own.
    let pinned = operation_id.and_then(|id| app.uploads.find(id)).map(|r| r.instance);
    let peer = one_role(&*app.studios().await?, "edit", instance_id.or(pinned.as_deref())).map_err(|error| match (error, &pinned, instance_id) {
        (ToolError::Routing { code, data, .. }, Some(pinned), None) => ToolError::Routing {
            code, data,
            message: format!("Operation {} is tied to Studio instance {pinned}, which is no longer connected; reconnect that Studio, or start over with a new operation_id.", operation_id.unwrap_or("")),
        },
        (error, ..) => error,
    })?;
    // A retry is recognised by the picture, because the uploaded id differs each time.
    let hash: String = Sha256::digest(&png).iter().map(|b| format!("{b:02x}")).collect();
    let mut identity = request.payload.clone();
    identity.insert("image".into(), json!({ "kind": "png_sha256", "sha256": hash }));
    let identity = Value::Object(identity);
    let with_image = |payload: &Obj, image: u64| {
        let mut payload = payload.clone();
        payload.insert("image".into(), json!({ "kind": "asset", "asset_id": image }));
        payload
    };
    if operation_id.is_none() && !request.submit {
        // Nothing can retry this call, so nothing is recorded.
        let image = upload_reference(app, png, &peer.instance, &|_| {}).await?;
        return dispatch(app, &request, with_image(&request.payload, image), Some(&peer.instance), None, Some(&identity), |_| {}).await;
    }

    let id = operation_id.map_or_else(uuid, str::to_string);
    if operation_id.is_some() && app.uploads.matching(&id, &identity, &peer)?.is_none() && already_started(app, &peer, &id, &identity).await? {
        return if request.submit { done(app.bridge.status(&id).unwrap_or(Value::Null)) } else { app.bridge.settled(&id).await.map(Outcome::Json) };
    }
    let next = app.uploads.begin(&id, &identity, &peer)?;
    let has_image = matches!(next, Next::Have(_));
    let (submit, work) = (request.submit, {
        let (app, id) = (app.clone(), id.clone());
        async move {
            let image = image_for(&app, &id, next, &peer.instance, png).await?;
            let sent_to = Mutex::new(peer.id.clone());
            let sending = |to: &str| {
                *sent_to.lock().unwrap_or_else(|p| p.into_inner()) = to.into();
                // The first one wins: the bridge refuses a second peer, which must not take the record over.
                app.uploads.update(&id, |r| if r.stage != Stage::Dispatched || r.peer == to { (r.stage, r.peer, r.error) = (Stage::Dispatched, to.into(), None) });
            };
            let reply = dispatch(&app, &request, with_image(&request.payload, image), Some(&peer.instance), Some(&id), Some(&identity), sending).await;
            if let Some(error) = reply.as_ref().err().filter(|e| not_admitted(e)) {
                let sent_to = sent_to.lock().unwrap_or_else(|p| p.into_inner()).clone();
                app.uploads.update(&id, |r| if r.stage != Stage::Dispatched || r.peer == sent_to { (r.stage, r.error) = (Stage::Uploaded, Some(bounded(&error.message()))) });
            }
            reply
        }
    });
    if submit && !has_image {
        // The job outlives this call from here on. get_request_status reports its progress.
        let status = app.uploads.find(&id).map(|r| r.status()).unwrap_or_default();
        tokio::spawn(work);
        return done(status);
    }
    work.await
}

pub async fn tool(app: &Arc<App>, args: &Obj) -> Reply {
    match run(app, args).await {
        // Mistakes in the arguments are an ordinary reply. Failures that need recovery keep their code and fields.
        Err(error @ (ToolError::Plain(_) | ToolError::Raw(_))) => done(json!({ "success": false, "error": error.message() })),
        reply => reply,
    }
}
