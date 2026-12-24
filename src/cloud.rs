//! Roblox's web APIs: Open Cloud with an API key, and image uploads with a sign-in cookie.

use crate::bridge::{Obj, ToolError};
use crate::tools::bounded;
use crate::web;
use reqwest::multipart::{Form, Part};
use reqwest::{Method, RequestBuilder, StatusCode};
use serde_json::{Value, json};
use std::sync::Mutex;
use std::time::Duration;

const API: &str = "https://apis.roblox.com";
const TIMEOUT: Duration = Duration::from_secs(30);
const POLL_EVERY: Duration = Duration::from_secs(2);
const MAX_POLLS: u64 = 30;

#[derive(Clone, Debug)]
pub enum CloudError {
    /// Roblox answered with a failure status.
    Http { status: u16, message: String, field: Option<String>, hint: Option<String> },
    /// An upload that Roblox accepted ended without an asset. `unconfirmed` when Roblox named no error, so the asset may exist.
    Operation { message: String, path: Option<String>, code: Option<Value>, unconfirmed: bool },
    Other(String),
}

impl CloudError {
    pub fn message(&self) -> String {
        match self {
            Self::Operation { message, path: Some(path), .. } => format!("Asset upload failed: {message} (operation {path})"),
            Self::Http { message, .. } | Self::Operation { message, .. } | Self::Other(message) => message.clone(),
        }
    }
}

impl From<CloudError> for ToolError {
    fn from(error: CloudError) -> Self {
        match error {
            CloudError::Operation { message, path: Some(path), code, .. } => {
                let mut details = Obj::new();
                details.extend(code.map(|code| ("provider_code".into(), code)));
                details.insert("operation_path".into(), json!(path));
                Self::Request { code: "asset_upload_failed".into(), message: bounded(&message), details }
            }
            other => Self::Plain(other.message()),
        }
    }
}

fn other<T>(message: impl Into<String>) -> Result<T, CloudError> {
    Err(CloudError::Other(message.into()))
}
/// The outer error only says that sending failed; the reason is the innermost one.
pub fn reason(error: &reqwest::Error) -> String {
    std::iter::successors(Some(error as &dyn std::error::Error), |e| e.source()).last().map(ToString::to_string).unwrap_or_default()
}
fn failed(error: reqwest::Error) -> CloudError {
    CloudError::Other(if error.is_timeout() { "Request timed out".into() } else { format!("Could not reach Roblox: {error}: {}", reason(&error)) })
}
fn json_of(bytes: &[u8]) -> Result<Value, CloudError> {
    serde_json::from_slice(bytes).map_err(|e| CloudError::Other(format!("Roblox sent an unreadable answer: {e}")))
}
fn some_text(value: &Value) -> Option<String> {
    value.as_str().filter(|t| !t.is_empty()).map(str::to_string)
}

/// A whole number that JavaScript holds exactly.
pub fn whole(value: &Value) -> Option<u64> {
    let number = value.as_u64().or_else(|| value.as_f64().filter(|n| n.fract() == 0.0 && *n >= 0.0).map(|n| n as u64))?;
    (number < 1 << 53).then_some(number)
}
/// An id as Roblox writes them: a positive number, or its digits as text.
pub fn id_of(value: &Value) -> Option<u64> {
    let digits = value.as_str().filter(|t| t.bytes().all(|b| b.is_ascii_digit())).and_then(|t| t.parse().ok());
    digits.map_or_else(|| whole(value), |n: u64| (n < 1 << 53).then_some(n)).filter(|n| *n > 0)
}
/// A number as JavaScript prints it into a URL.
pub fn shown_id(value: &Value) -> String {
    whole(value).map_or_else(|| value.to_string(), |n| n.to_string())
}

// --- Open Cloud -----------------------------------------------------------------------------------

pub fn api_key() -> Option<String> {
    crate::env("ROBLOX_OPEN_CLOUD_API_KEY")
}

fn refused(status: StatusCode, body: &[u8]) -> CloudError {
    let text = String::from_utf8_lossy(body);
    let parsed: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    // Most Open Cloud APIs use detail or message; the monetization ones use errorMessage.
    let reason = ["detail", "message", "errorMessage"].iter().find_map(|k| some_text(&parsed[*k])).unwrap_or_else(|| text.into_owned());
    let status = status.as_u16();
    let message = match status {
        401 => "Invalid or expired API key".into(),
        403 => format!("API key lacks required permissions: {reason}"),
        429 => "Rate limit exceeded. Please try again later.".into(),
        _ => format!("Open Cloud API error ({status}): {reason}"),
    };
    CloudError::Http { status, message, field: some_text(&parsed["field"]), hint: some_text(&parsed["hint"]) }
}

/// Sends the request and reads its whole answer within the time limit.
async fn exchange(request: RequestBuilder, keyed: bool, limit: Duration) -> Result<Vec<u8>, CloudError> {
    let request = match (keyed, api_key()) {
        (false, _) => request,
        (true, Some(key)) => request.header("x-api-key", key),
        (true, None) => return other("Open Cloud API key not configured. Set ROBLOX_OPEN_CLOUD_API_KEY environment variable."),
    };
    let response = request.timeout(limit).send().await.map_err(failed)?;
    let status = response.status();
    let body = response.bytes().await.map_err(failed)?;
    if status.is_success() { Ok(body.to_vec()) } else { Err(refused(status, &body)) }
}

fn api(method: Method, path: &str, query: &[(&str, String)]) -> RequestBuilder {
    let query: Vec<String> = query.iter().map(|(key, value)| format!("{key}={}", web::encode(value))).collect();
    let mark = if query.is_empty() { "" } else { "?" };
    web::client().request(method, web::at(&format!("{API}{path}{mark}{}", query.join("&"))))
}

pub async fn get(path: &str, query: &[(&str, String)]) -> Result<Value, CloudError> {
    json_of(&exchange(api(Method::GET, path, query), true, TIMEOUT).await?)
}
/// A read that needs no API key.
pub async fn get_public(path: &str, query: &[(&str, String)]) -> Result<Value, CloudError> {
    json_of(&exchange(api(Method::GET, path, query), false, TIMEOUT).await?)
}
pub async fn patch(path: &str, query: &[(&str, String)], body: &Value) -> Result<(), CloudError> {
    let request = api(Method::PATCH, path, query).header("content-type", "application/json").body(body.to_string());
    json_of(&exchange(request, true, TIMEOUT).await?).map(drop)
}
pub async fn send_form(method: Method, path: &str, form: Form) -> Result<Vec<u8>, CloudError> {
    exchange(api(method, path, &[]).multipart(form), true, TIMEOUT).await
}

// --- uploads --------------------------------------------------------------------------------------

/// How far an upload got, reported as it happens so that a failure can say whether an asset may exist.
#[derive(Clone)]
pub enum Step {
    Sending,
    /// Roblox accepted it as this operation of `open_cloud` or `user_auth`.
    Accepted(&'static str, String),
    Created(String),
}
pub type Report<'a> = &'a (dyn Fn(Step) + Send + Sync);

pub struct Upload<'a> {
    pub kind: &'a str,
    pub name: &'a str,
    pub description: &'a str,
    /// `{"userId": …}` or `{"groupId": …}`.
    pub creator: Option<Value>,
    pub file_name: &'a str,
    pub bytes: Vec<u8>,
}

/// Explicit ids replace the environment's, and a group wins over a user.
pub fn creator(user: Option<&str>, group: Option<&str>) -> Option<Value> {
    let given = |id: Option<&str>| id.filter(|id| !id.is_empty()).map(str::to_string);
    let (user, group) = (given(user), given(group));
    let (user, group) = if user.is_some() || group.is_some() { (user, group) } else { (crate::env("ROBLOX_CREATOR_USER_ID"), crate::env("ROBLOX_CREATOR_GROUP_ID")) };
    group.map(|id| json!({ "groupId": id })).or_else(|| user.map(|id| json!({ "userId": id })))
}

fn extension(file_name: &str) -> String {
    file_name.rsplit('.').next().unwrap_or("").to_lowercase()
}
fn image_type(extension: &str) -> Option<&'static str> {
    Some(match extension {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "bmp" => "image/bmp",
        "tga" => "image/tga",
        _ => return None,
    })
}
fn file_type(file_name: &str) -> Result<&'static str, CloudError> {
    let extension = extension(file_name);
    Ok(match extension.as_str() {
        "mp3" => "audio/mpeg",
        "ogg" => "audio/ogg",
        "wav" => "audio/wav",
        "flac" => "audio/flac",
        "fbx" => "model/fbx",
        "gltf" => "model/gltf+json",
        "glb" => "model/gltf-binary",
        "rbxm" | "rbxmx" => "model/x-rbxm",
        "mp4" => "video/mp4",
        "mov" => "video/mov",
        other_type => match image_type(other_type) {
            Some(image) => image,
            None => return other(format!("Unsupported file format: .{extension}. Supported: Image: png/jpg/bmp/tga, Audio: mp3/ogg/wav/flac, Model: fbx/gltf/glb/rbxm/rbxmx, Video: mp4/mov")),
        },
    })
}

fn upload_form(upload: &Upload, creator: &Value, mime: &str) -> Result<Form, CloudError> {
    let request = json!({ "assetType": upload.kind, "displayName": upload.name, "description": upload.description, "creationContext": { "creator": creator } });
    let file = Part::bytes(upload.bytes.clone()).file_name(upload.file_name.to_string()).mime_str(mime).map_err(failed)?;
    Ok(Form::new().text("request", request.to_string()).part("fileContent", file))
}
/// Large files need longer than an ordinary call: this allows for 100 KB a second.
fn upload_limit(bytes: usize) -> Duration {
    TIMEOUT + Duration::from_secs(bytes as u64 / 100_000)
}

/// Whether the operation is done. An error counts first, because a failed operation is also done.
fn finished(operation: &Value, path: &str) -> Result<bool, CloudError> {
    let path = Some(some_text(&operation["path"]).unwrap_or_else(|| path.into()));
    let error = &operation["error"];
    if !error.is_null() {
        let message = some_text(&error["message"]).unwrap_or_else(|| "Open Cloud reported an unspecified operation error.".into());
        return Err(CloudError::Operation { message, path, code: Some(error["code"].clone()).filter(Value::is_number), unconfirmed: false });
    }
    if operation["done"] != true {
        return Ok(false);
    }
    let asset = &operation["response"]["assetId"];
    if asset.is_number() || some_text(asset).is_some() {
        return Ok(true);
    }
    Err(CloudError::Operation { message: "Open Cloud operation completed without an asset ID.".into(), path, code: None, unconfirmed: true })
}

/// Creates an asset and waits for it. The create itself is never repeated, only the question whether it is done.
pub async fn create_asset(upload: &Upload<'_>, report: Report<'_>) -> Result<Value, CloudError> {
    let form = upload_form(upload, upload.creator.as_ref().unwrap_or(&json!({})), file_type(upload.file_name)?)?;
    report(Step::Sending);
    let operation = json_of(&exchange(api(Method::POST, "/assets/v1/assets", &[]).multipart(form), true, upload_limit(upload.bytes.len())).await?)?;
    let path = some_text(&operation["path"]);
    if finished(&operation, path.as_deref().unwrap_or("(unknown operation)"))? {
        return Ok(operation);
    }
    let Some(path) = path else { return other("Asset upload response did not include an operation path.") };
    report(Step::Accepted("open_cloud", path.clone()));
    resume_asset(&path).await
}

pub async fn resume_asset(path: &str) -> Result<Value, CloudError> {
    let id = path.replacen("operations/", "", 1);
    for poll in 0..MAX_POLLS {
        if poll > 0 {
            tokio::time::sleep(POLL_EVERY).await;
        }
        let operation = get(&format!("/assets/v1/operations/{id}"), &[]).await?;
        if finished(&operation, path)? {
            return Ok(operation);
        }
    }
    other(format!("Asset upload timed out after {}s. Operation ID: {id}", MAX_POLLS * POLL_EVERY.as_secs()))
}

// --- image uploads with a cookie ------------------------------------------------------------------

pub fn cookie() -> Option<String> {
    crate::env("ROBLOSECURITY")
}

/// `build` makes the request again when Roblox answers with the token it wants to see first.
async fn with_cookie(build: impl Fn() -> Result<RequestBuilder, CloudError>) -> Result<(StatusCode, String), CloudError> {
    static TOKEN: Mutex<Option<String>> = Mutex::new(None);
    let Some(cookie) = cookie() else { return other("ROBLOSECURITY cookie is not set.") };
    let mut retried = false;
    loop {
        let token = TOKEN.lock().unwrap_or_else(|p| p.into_inner()).clone();
        let mut request = build()?.header("cookie", format!(".ROBLOSECURITY={cookie}"));
        if let Some(token) = token {
            request = request.header("x-csrf-token", token);
        }
        let response = request.send().await.map_err(failed)?;
        let fresh = response.headers().get("x-csrf-token").and_then(|t| t.to_str().ok()).map(str::to_string);
        if let Some(fresh) = fresh.filter(|_| response.status() == 403 && !retried) {
            *TOKEN.lock().unwrap_or_else(|p| p.into_inner()) = Some(fresh);
            retried = true;
            continue;
        }
        return Ok((response.status(), response.text().await.map_err(failed)?));
    }
}

fn read_operation((status, body): (StatusCode, String), action: &str) -> Result<Value, CloudError> {
    if !status.is_success() {
        return Err(CloudError::Http { status: status.as_u16(), message: format!("{action} failed ({}): {body}", status.as_u16()), field: None, hint: None });
    }
    serde_json::from_str(&body).or_else(|_| other(format!("{action} returned malformed JSON: {body}")))
}

/// The new image's id, or `None` while Roblox still works on it.
fn image_of(operation: &Value) -> Result<Option<u64>, CloudError> {
    let ended = |message: String, unconfirmed| Err(CloudError::Operation { message, path: None, code: None, unconfirmed });
    let asset = &operation["response"]["assetId"];
    let refusal = some_text(&operation["error"]["message"]).or_else(|| some_text(&operation["response"]["message"]).filter(|_| asset.is_null())).or_else(|| some_text(&operation["message"]));
    if let Some(refusal) = refusal {
        return ended(format!("Image upload failed: {refusal}"), false);
    }
    match (asset, operation["done"] == true) {
        (Value::Null, true) => ended("Image upload completed without an asset ID.".into(), true),
        (Value::Null, false) => Ok(None),
        (asset, _) => id_of(asset).map(Some).ok_or_else(|| CloudError::Other(format!("Image upload returned an invalid asset ID: {}", crate::tools::shown(Some(asset), "")))),
    }
}

pub async fn upload_image(upload: &Upload<'_>, report: Report<'_>) -> Result<u64, CloudError> {
    let creator = match &upload.creator {
        Some(creator) => creator.clone(),
        None => {
            let (status, body) = with_cookie(|| Ok(web::client().get(web::at("https://users.roblox.com/v1/users/authenticated")).timeout(TIMEOUT))).await?;
            if !status.is_success() {
                return other(format!("Failed to resolve authenticated Roblox user ({}): {body}", status.as_u16()));
            }
            let id = serde_json::from_str::<Value>(&body).ok().and_then(|user| id_of(&user["id"]));
            let Some(id) = id else { return other("Authenticated Roblox user response did not include a valid user ID.") };
            json!({ "userId": id.to_string() })
        }
    };
    let upload = Upload { kind: "Image", bytes: upload.bytes.clone(), creator: None, ..*upload };
    let extension = extension(upload.file_name);
    let Some(mime) = image_type(&extension) else { return other(format!("Unsupported image format: .{extension}. Supported: png/jpg/jpeg/bmp/tga")) };
    report(Step::Sending);
    let sent = with_cookie(|| Ok(web::client().post(web::at(&format!("{API}/assets/user-auth/v1/assets"))).multipart(upload_form(&upload, &creator, mime)?).timeout(upload_limit(upload.bytes.len())))).await?;
    let operation = read_operation(sent, "Image upload")?;
    if let Some(id) = image_of(&operation)? {
        return Ok(id);
    }
    let id = operation["operationId"].as_str().map(str::to_string).or_else(|| operation["path"].as_str().and_then(|p| p.rsplit('/').next()).map(str::to_string)).filter(|id| !id.is_empty());
    let Some(id) = id else { return other("Image upload response did not include an operation ID.") };
    report(Step::Accepted("user_auth", id.clone()));
    resume_image(&id).await
}

pub async fn resume_image(id: &str) -> Result<u64, CloudError> {
    let url = web::at(&format!("{API}/assets/user-auth/v1/operations/{}", web::encode(id)));
    for poll in 0..MAX_POLLS {
        if poll > 0 {
            tokio::time::sleep(POLL_EVERY).await;
        }
        let operation = read_operation(with_cookie(|| Ok(web::client().get(&url).timeout(TIMEOUT))).await?, "Image upload status")?;
        if let Some(id) = image_of(&operation)? {
            return Ok(id);
        }
    }
    other(format!("Image upload timed out after {}s. Operation ID: {id}", MAX_POLLS * POLL_EVERY.as_secs()))
}

// --- reads ----------------------------------------------------------------------------------------

/// A thumbnail as PNG bytes, if Roblox has one ready.
pub async fn thumbnail(asset: &str, size: &str) -> Option<Vec<u8>> {
    let load = async {
        let list = web::client().get(web::at(&format!("https://thumbnails.roblox.com/v1/assets?assetIds={asset}&size={}&format=Png", web::encode(size)))).send().await.ok()?;
        let list: Value = serde_json::from_slice(&list.error_for_status().ok()?.bytes().await.ok()?).ok()?;
        let url = some_text(&list["data"][0]["imageUrl"]).filter(|_| list["data"][0]["state"] == "Completed")?;
        let image = web::client().get(web::at(&url)).send().await.ok()?.error_for_status().ok()?;
        Some(image.bytes().await.ok()?.to_vec())
    };
    tokio::time::timeout(TIMEOUT, load).await.ok()?
}

fn audio_type(bytes: &[u8]) -> Option<&'static str> {
    match bytes {
        [b'O', b'g', b'g', b'S', ..] => Some("audio/ogg"),
        [b'f', b'L', b'a', b'C', ..] => Some("audio/flac"),
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'A', b'V', b'E', ..] => Some("audio/wav"),
        [b'I', b'D', b'3', ..] => Some("audio/mpeg"),
        [0xff, second, _, ..] if second & 0xe0 == 0xe0 => Some("audio/mpeg"),
        _ => None,
    }
}

pub async fn download_audio(asset: u64, max_bytes: usize) -> Result<(Vec<u8>, &'static str), CloudError> {
    let Some(key) = api_key() else {
        return other("Open Cloud API key not configured. Set ROBLOX_OPEN_CLOUD_API_KEY with the legacy-asset:manage scope to download audio previews.");
    };
    let too_large = || other(format!("Audio asset exceeds the {max_bytes}-byte preview limit."));
    let load = async {
        let response = web::client().get(web::at(&format!("{API}/asset-delivery-api/v1/assetId/{asset}"))).header("x-api-key", key).send().await.map_err(failed)?;
        let status = response.status().as_u16();
        if !response.status().is_success() {
            let hint = if status == 403 { " The Open Cloud API key lacks the legacy-asset:manage scope required to download audio." } else { "" };
            return other(format!("Roblox asset delivery request failed ({status}).{hint}"));
        }
        let delivery = json_of(&response.bytes().await.map_err(failed)?)?;
        let Some(location) = some_text(&delivery["location"]) else {
            let reasons: Vec<String> = delivery["errors"].as_array().into_iter().flatten().filter_map(|e| some_text(&e["message"])).collect();
            return other(if reasons.is_empty() { "Roblox asset delivery returned no download location.".into() } else { reasons.join("; ") });
        };
        let trusted = reqwest::Url::parse(&location).is_ok_and(|url| {
            url.scheme() == "https" && url.host_str().is_some_and(|host| host == "contentdelivery.roblox.com" || host == "rbxcdn.com" || host.ends_with(".rbxcdn.com"))
        });
        if !trusted {
            return other("Roblox asset delivery returned an untrusted download location.");
        }
        let mut response = web::client().get(web::at(&location)).send().await.map_err(failed)?;
        if !response.status().is_success() {
            return other(format!("Roblox audio download failed ({}).", response.status().as_u16()));
        }
        if response.content_length().is_some_and(|size| size > max_bytes as u64) {
            return too_large();
        }
        let mut bytes = vec![];
        while let Some(chunk) = response.chunk().await.map_err(failed)? {
            bytes.extend_from_slice(&chunk);
            if bytes.len() > max_bytes {
                return too_large();
            }
        }
        if bytes.is_empty() {
            return other("Roblox audio download returned no bytes.");
        }
        match audio_type(&bytes) {
            Some(mime) => Ok((bytes, mime)),
            None => other("Downloaded asset is not a supported MP3, OGG, WAV, or FLAC audio file."),
        }
    };
    tokio::time::timeout(TIMEOUT, load).await.unwrap_or_else(|_| other("Audio preview download timed out."))
}
