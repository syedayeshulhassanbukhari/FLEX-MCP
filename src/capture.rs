//! Pictures of the Studio viewport: screenshots, frame sequences and one picture for each simulated device.

use crate::App;
use crate::assets::with_media;
use crate::bridge::{Bridge, DEFAULT_TIMEOUT_MS, Obj, ToolError, obj, plain};
use crate::images::{Image, Rect, contact_sheet, decode_base64, decode_png};
use crate::simulation::{device_settings, device_target, read_device, set_device, stop_simulation};
use crate::tools::{Reply, current, done, one_role, pick, text, truthy, viewport};
use crate::window::{self, Grab, Identity, Markers, find_viewport, save_marker_frame};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};
use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// Images much larger than this close the connection of some MCP clients.
pub const MAX_IMAGE: usize = 6_000_000;
const MAX_MATRIX: usize = 8_000_000;
const MAX_MATRIX_ENTRIES: usize = 6;
const MAX_FRAMES: u64 = 16;
const MAX_INTERVAL_MS: u64 = 5_000;
const MAX_SEQUENCE_MS: u64 = 20_000;
const MAX_PIXELS: u64 = 32 * 1024 * 1024;
/// Studio's panels can move without the window or viewport changing size, so a known place is trusted only briefly.
const KNOWN_PLACE: Duration = Duration::from_secs(60);

/// Where the viewport is inside the Studio window.
#[derive(Clone)]
struct Place {
    rect: Rect,
    identity: Identity,
    window: (u32, u32),
    viewport: (f64, f64),
    found: Instant,
}

#[derive(Default)]
pub struct Captures {
    /// One capture at a time for each Studio: markers and a resized simulator must not show up in another picture.
    turns: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    places: Mutex<HashMap<String, Place>>,
}

impl Captures {
    pub async fn turn(&self, instance: &str) -> tokio::sync::OwnedMutexGuard<()> {
        let turn = lock(&self.turns).entry(instance.into()).or_default().clone();
        turn.lock_owned().await
    }
}
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|p| p.into_inner())
}

enum Pixels {
    Raw(Image),
    /// Already a PNG file, made by Studio.
    Png(Vec<u8>),
}

struct Shot {
    pixels: Pixels,
    width: u32,
    height: u32,
    /// The viewport's own size, which differs when Studio made the picture smaller before sending it.
    native: (u32, u32),
    source: Option<String>,
    /// How the picture was made, when that is worth knowing.
    note: String,
    /// The screen of a simulated device that this picture covers.
    device: Option<(u32, u32)>,
    no_fast_path: Option<Value>,
}

struct Failed {
    error: String,
    no_fast_path: Option<Value>,
}

/// One tool's view of one Studio.
#[derive(Clone, Copy)]
pub struct Studio<'a> {
    pub app: &'a Arc<App>,
    pub instance: &'a str,
    pub role: &'a str,
}

impl Studio<'_> {
    async fn ask(&self, endpoint: &str, data: Value, role: &str) -> Result<Obj, ToolError> {
        let bridge = &self.app.bridge;
        let peer = one_role(bridge, role, Some(self.instance))?;
        let reply = bridge.request(endpoint, &data, &peer.id, DEFAULT_TIMEOUT_MS, None, None, false).await?;
        Ok(obj(Arc::unwrap_or_clone(reply)))
    }

    /// Moves the edit camera for a picture, or back to where the user had it. The caller holds this Studio's turn.
    async fn look(&self, view: Obj) -> Result<Obj, ToolError> {
        let peer = one_role(&self.app.bridge, "edit", Some(self.instance))?;
        let reply = self.app.bridge.request("/api/camera-view", &Value::Object(view), &peer.id, DEFAULT_TIMEOUT_MS, None, None, false).await?;
        let reply = obj(Arc::unwrap_or_clone(current(reply)?));
        error_of(&reply).map_or(Ok(reply), plain)
    }

    /// The name that Studio's window title starts with.
    pub fn place_name(&self) -> Option<String> {
        let peers: Vec<_> = self.app.bridge.peers().into_iter().filter(|p| p.instance == self.instance).collect();
        let peer = peers.iter().find(|p| p.role == "edit").or(peers.first())?;
        [&peer.data_model_name, &peer.place_name].into_iter().find(|name| !name.is_empty()).cloned()
    }

    // --- markers ------------------------------------------------------------------------------

    pub async fn markers(&self, action: &str, id: Option<&str>) -> Result<Obj, ToolError> {
        let mut data = json!({ "action": action });
        if let Some(id) = id {
            data["captureId"] = json!(id);
        }
        self.ask("/api/capture-markers", data, self.role).await
    }

    /// Always runs after a successful "prepare": it gives the user their simulator settings back.
    pub async fn finish_markers(&self, id: &str, expired: &str) -> Result<(), String> {
        let restored = self.markers("finish", Some(id)).await;
        let problem = match &restored {
            Ok(reply) => match error_of(reply) {
                None if truthy(reply.get("stale")) || !truthy(reply.get("success")) => return Err(expired.into()),
                error => error,
            },
            Err(error) => Some(error.message()),
        };
        problem.map_or(Ok(()), |error| Err(format!("could not restore the Studio viewport: {error}")))
    }

    async fn window_shot(&self) -> Result<Shot, String> {
        if let Some(reason) = window::unavailable() {
            return Err(reason);
        }
        let key = format!("{}|{}", self.instance, self.role);
        let prepared = self.markers("prepare", None).await.map_err(|e| format!("host capture failed: {}", e.message()));
        let result = match &prepared {
            Err(error) => Err(error.clone()),
            Ok(reply) => match (error_of(reply), text(reply, "captureId").filter(|id| !id.is_empty()), size_of_viewport(reply)) {
                (None, Some(id), Some(size)) => {
                    if truthy(reply.get("viewportChanged")) {
                        lock(&self.app.captures.places).remove(&key);
                    }
                    self.window_picture(&key, id, size).await
                }
                (error, ..) => Err(error.unwrap_or_else(|| "the Studio plugin could not prepare host capture (update the plugin)".into())),
            },
        };
        let result = match prepared.as_ref().ok().and_then(|reply| text(reply, "captureId")).filter(|id| !id.is_empty()) {
            Some(id) => self.finish_markers(id, "the host capture transaction expired or lost ownership; retry the capture").await.and(result),
            None => result,
        };
        if result.is_err() {
            lock(&self.app.captures.places).remove(&key);
        }
        result
    }

    async fn window_picture(&self, key: &str, id: &str, viewport: (f64, f64)) -> Result<Shot, String> {
        let captures = &self.app.captures;
        let query = self.markers("query", Some(id)).await.map_err(|e| format!("viewport markers unavailable: {}", e.message()))?;
        if let (Some(error), _) | (None, Some(error)) = (error_of(&query), size_of_viewport(&query).is_none().then(|| "the Studio plugin did not report a viewport size (update the plugin to a build with /api/capture-markers)".to_string())) {
            return Err(error);
        }
        let title = self.place_name();
        let known = lock(&captures.places).get(key).cloned().filter(|p| p.found.elapsed() < KNOWN_PLACE && p.viewport == viewport);
        if let Some(place) = known {
            let now = window::grab(title.clone(), Some(place.identity)).await?;
            if (now.image.width, now.image.height) == place.window {
                return Ok(cropped(&now, place.rect, viewport));
            }
            lock(&captures.places).remove(key);
        }

        // Markers on, look, markers off, look again.
        let shown = self.markers("show", Some(id)).await.map_err(|e| e.message()).and_then(|r| error_of(&r).map_or(Ok(r), Err));
        let shown = Value::Object(shown.map_err(|e| format!("could not draw viewport markers: {e}"))?);
        let marked = window::grab(title.clone(), None).await;
        let hidden = self.markers("hide", Some(id)).await.map_err(|e| format!("host capture failed: {}", e.message()))?;
        if let Some(error) = error_of(&hidden) {
            return Err(format!("could not hide viewport markers: {error}"));
        }
        let marked = marked?;
        let rect = tokio::task::block_in_place(|| locate(&marked.image, &Markers::shown(&shown, viewport), "window"))?;
        let clean = window::grab(title, Some(marked.identity)).await?;
        let size = (clean.image.width, clean.image.height);
        if size != (marked.image.width, marked.image.height) {
            return Err("the Studio window was resized while locating the viewport; retry the capture".into());
        }
        lock(&captures.places).insert(key.into(), Place { rect, identity: marked.identity, window: size, viewport, found: Instant::now() });
        Ok(cropped(&clean, rect, viewport))
    }

    // --- pictures -----------------------------------------------------------------------------

    /// One picture, from Studio itself or else from its window. The caller holds this Studio's turn.
    async fn shoot(&self, png: bool, roblox_ui: bool) -> Result<Result<Shot, Failed>, ToolError> {
        if roblox_ui {
            return Ok(self.window_shot().await.map_err(|error| Failed { error: format!("Roblox's own UI can only be read from Studio's window: {error}"), no_fast_path: None }));
        }
        // It must run where Studio renders: the edit window when idle, the client during a playtest.
        let mut reply = self.ask("/api/capture-studio", json!({ "encoding": if png { "png" } else { "rgba8" } }), self.role).await?;
        // Older plugins do not know this endpoint, and Studio can have the feature switched off.
        let missing = reply.contains_key("unavailable") || error_of(&reply).is_some_and(|e| e.contains("/api/capture-studio"));
        let no_fast_path = if missing { reply.get("unavailable").or(reply.get("error")).cloned() } else { None };
        if missing {
            reply = self.shoot_slowly().await?;
            reply.entry("source").or_insert(json!("CaptureService"));
        }

        let from = text(&reply, "source").unwrap_or("capture").to_string();
        let mut shot = tokio::task::block_in_place(|| read_shot(&reply));
        let blank = shot.as_ref().is_ok_and(|(_, blank)| *blank);
        let reason = match &shot {
            Err(error) => Some(format!("Studio's capture failed ({error})")),
            Ok(_) if blank => Some(format!("Studio's {from} returned a blank (single-colour) frame")),
            Ok(_) => None,
        };
        if let Some(reason) = reason {
            match self.window_shot().await {
                Ok(mut picture) => {
                    picture.note = format!(" Captured from the Studio window through the host OS because {reason}.");
                    shot = Ok((picture, false));
                }
                Err(also) => match &mut shot {
                    Ok((shot, _)) => shot.note = format!(" Warning: {reason} and host window capture also failed ({also}), so this image may be blank."),
                    Err(error) => *error = format!("{error} Host window capture also failed: {also}."),
                },
            }
        }
        Ok(match shot {
            Err(error) => {
                let scoped = self.role.starts_with("client-") && error.contains("Failed to load texture, unexpected format") && in_multiplayer_test(&self.app.bridge, self.instance);
                let error = if scoped { format!("Screenshot capture reached the multiplayer client, but Roblox returned a temporary screenshot texture that the edit peer cannot read in StudioTestService multiplayer sessions. Regular solo_playtest capture works because the temporary rbxtemp:// handle is readable from the edit process; multiplayer client handles appear to be scoped to the client process. Raw error: {error}") } else { error };
                Err(Failed { error, no_fast_path })
            }
            Ok((shot, _)) => match tokio::task::block_in_place(|| on_device_screen(shot, &reply)) {
                Ok(shot) => Ok(Shot { no_fast_path, ..shot }),
                Err(error) => Err(Failed { error: format!("Could not resample the screenshot to the simulated device screen: {error}"), no_fast_path }),
            },
        })
    }

    async fn shoot_slowly(&self) -> Result<Obj, ToolError> {
        if !self.role.starts_with("client-") {
            return self.ask("/api/capture-screenshot", json!({}), "edit").await;
        }
        // A running game can take the picture but not read it; the edit window can read it by its id.
        let begun = self.ask("/api/capture-begin", json!({}), self.role).await?;
        if let Some(error) = error_of(&begun) {
            return Ok(obj(json!({ "error": error })));
        }
        let Some(content) = text(&begun, "contentId").filter(|id| !id.is_empty()) else {
            return Ok(obj(json!({ "error": "Screenshot capture failed: no content id returned from client." })));
        };
        let mut reply = self.ask("/api/capture-read", json!({ "contentId": content }), "edit").await?;
        // Only the client knows the size of its simulated screen.
        if error_of(&reply).is_none() && ["screenWidth", "screenHeight"].iter().all(|k| truthy(begun.get(*k))) {
            reply.extend(["screenWidth", "screenHeight"].map(|k| (k.to_string(), begun[k].clone())));
        }
        Ok(reply)
    }

    async fn image(&self, png: bool, quality: Option<f64>, max_bytes: usize) -> Result<Result<Encoded, Failed>, ToolError> {
        let _turn = self.app.captures.turn(self.instance).await;
        Ok(self.shoot(png, false).await?.and_then(|shot| {
            let no_fast_path = shot.no_fast_path.clone();
            tokio::task::block_in_place(|| encode(shot, png, quality, max_bytes)).map_err(|error| Failed { error, no_fast_path })
        }))
    }
}

pub fn error_of(reply: &Obj) -> Option<String> {
    text(reply, "error").filter(|e| !e.is_empty()).map(str::to_string)
}
pub fn size_of_viewport(reply: &Obj) -> Option<(f64, f64)> {
    let side = |key: &str| reply.get(key).and_then(Value::as_f64).filter(|n| *n >= 1.0);
    Some((side("viewportWidth")?, side("viewportHeight")?))
}
fn in_multiplayer_test(bridge: &Bridge, instance: &str) -> bool {
    bridge.groups().iter().any(|group| group.instances.iter().any(|id| id == instance))
}

/// The viewport's place in a picture with markers. A picture that cannot be read is kept for a look at it.
pub fn locate(image: &Image, markers: &Markers, label: &str) -> Result<Rect, String> {
    find_viewport(image, markers).map_err(|error| match save_marker_frame(image, label) {
        Some(file) => format!("{error}; marker frame saved to {}", file.display()),
        None => error,
    })
}

fn cropped(grab: &Grab, rect: Rect, viewport: (f64, f64)) -> Shot {
    let (width, height) = (viewport.0 as u32, viewport.1 as u32);
    let image = tokio::task::block_in_place(|| grab.image.crop(rect, width, height));
    Shot { pixels: Pixels::Raw(image), width, height, native: (width, height), source: Some("host-window".into()), note: String::new(), device: None, no_fast_path: None }
}

fn pixels_of(shot: &Shot) -> Result<Cow<'_, Image>, String> {
    Ok(match &shot.pixels {
        Pixels::Raw(image) => Cow::Borrowed(image),
        Pixels::Png(file) => Cow::Owned(decode_png(file, MAX_PIXELS)?),
    })
}

/// The picture in Studio's reply, and whether it is all one color.
fn read_shot(reply: &Obj) -> Result<(Shot, bool), String> {
    if let Some(error) = error_of(reply) {
        return Err(error);
    }
    let side = |key: &str| reply.get(key).and_then(Value::as_f64).filter(|n| *n >= 1.0 && *n <= 65_535.0).map(|n| n as u32);
    let (Some(width), Some(height)) = (side("width"), side("height")) else { return Err("Screenshot response missing dimensions.".into()) };
    let Some(data) = text(reply, "data").filter(|d| !d.is_empty()) else { return Err("Screenshot response missing image data.".into()) };
    let undecodable = |e: String| format!("Could not decode Studio's screenshot: {e}");
    let pixels = if reply.get("encoding") == Some(&json!("png")) {
        Pixels::Png(decode_base64(data).map_err(undecodable)?)
    } else {
        let rgba = STANDARD.decode(data).map_err(|e| undecodable(e.to_string()))?;
        let expected = width as usize * height as usize * 4;
        if rgba.len() != expected {
            return Err(undecodable(format!("raw capture is {} bytes, expected {expected} for {width}x{height}", rgba.len())));
        }
        Pixels::Raw(Image { width, height, rgba })
    };
    let native = (side("nativeWidth").unwrap_or(width), side("nativeHeight").unwrap_or(height));
    let shot = Shot { pixels, width, height, native, source: text(reply, "source").map(str::to_string), note: String::new(), device: None, no_fast_path: None };
    let blank = pixels_of(&shot).map_err(undecodable)?.is_blank();
    Ok((shot, blank))
}

/// Under the Device Simulator, Studio squeezes the device's whole screen into the viewport. This undoes that, so that
/// a position in the picture is a position on the device.
fn on_device_screen(shot: Shot, reply: &Obj) -> Result<Shot, String> {
    let side = |key: &str| reply.get(key).and_then(Value::as_f64).filter(|n| *n >= 1.0 && *n <= 16_384.0);
    let (Some(screen_w), Some(screen_h)) = (side("screenWidth"), side("screenHeight")) else { return Ok(shot) };
    if shot.source.as_deref() == Some("host-window") {
        return Ok(shot);
    }
    let scaled = |screen: f64, sent: u32, native: u32| ((screen * f64::from(sent) / f64::from(native)).round() as u32).max(1);
    let (width, height) = (scaled(screen_w, shot.width, shot.native.0), scaled(screen_h, shot.height, shot.native.1));
    if u64::from(width) * u64::from(height) > MAX_PIXELS {
        return Err(format!("the {width}x{height} screen is too large"));
    }
    let image = {
        let image = pixels_of(&shot)?;
        image.crop(Rect { x: 0, y: 0, width: image.width, height: image.height }, width, height)
    };
    let screen = (screen_w as u32, screen_h as u32);
    Ok(Shot { pixels: Pixels::Raw(image), width, height, native: screen, device: Some(screen), ..shot })
}

// --- encoding -------------------------------------------------------------------------------------

struct Encoded {
    width: u32,
    height: u32,
    png: bool,
    quality: u8,
    data: Vec<u8>,
    note: String,
    message: String,
    source: Option<String>,
    no_fast_path: Option<Value>,
}

impl Encoded {
    fn format(&self) -> &'static str {
        if self.png { "png" } else { "jpeg" }
    }
    fn mime(&self) -> &'static str {
        if self.png { "image/png" } else { "image/jpeg" }
    }
    fn content(&self) -> Value {
        json!({ "type": "image", "data": STANDARD.encode(&self.data), "mimeType": self.mime() })
    }
    /// Adds the format, its type and the JPEG quality to a reply.
    fn describe(&self, body: &mut Obj) {
        body.extend(obj(json!({ "format": self.format(), "mimeType": self.mime() })));
        if !self.png {
            body.insert("quality".into(), json!(self.quality));
        }
    }
}

/// At most `max` bytes: a JPEG loses quality until it fits, a PNG is refused because the caller wanted it lossless.
fn encode(shot: Shot, png: bool, quality: Option<f64>, max: usize) -> Result<Encoded, String> {
    let asked = quality.map_or(92, |q| q.floor().clamp(1.0, 100.0) as u8);
    let mb = |bytes: usize| format!("{:.1}MB", bytes as f64 / 1_048_576.0);
    let (width, height) = (shot.width, shot.height);
    let (mut used, mut note) = (asked, String::new());
    let data = if png {
        let file = match shot.pixels {
            Pixels::Png(file) => file,
            Pixels::Raw(image) => image.to_png()?,
        };
        if file.len() > max {
            return Err(format!("PNG screenshot is {}, over the ~{} inline image limit. Use the default jpeg format (optionally with a \"quality\" value) or make the Studio window smaller for a lossless capture.", mb(file.len()), mb(max)));
        }
        file
    } else {
        let image = pixels_of(&shot)?;
        let mut file = image.to_jpeg(used)?;
        while file.len() > max && used > 25 {
            used = used.saturating_sub(20).max(25);
            file = image.to_jpeg(used)?;
        }
        if file.len() > max {
            return Err(format!("JPEG screenshot is still {} at q{used}, over the {} inline budget. Make the Studio window smaller or capture fewer images per call.", mb(file.len()), mb(max)));
        }
        if used != asked {
            note = format!(" — auto-reduced to q{used} to fit the inline size limit; enlarge the Studio window or capture a smaller region for finer detail");
        }
        file
    };
    // The picture's pixels are the coordinates that simulate_mouse_input takes, or the message says how to convert.
    let kind = if png { "png".to_string() } else { format!("jpeg q{used}") };
    let (native_w, native_h) = shot.native;
    let mut message = if shot.native != (width, height) {
        let (x, y) = (f64::from(native_w) / f64::from(width), f64::from(native_h) / f64::from(height));
        format!("Screenshot {width}x{height}px ({kind}){note}, downscaled from the {native_w}x{native_h} viewport to fit transport limits. For simulate_mouse_input, multiply x read off this image by {x:.4} and y by {y:.4} to get viewport pixel coordinates ((0,0) at the top-left).")
    } else {
        format!("Screenshot {width}x{height}px ({kind}){note}. For simulate_mouse_input, x/y are pixel coordinates in this exact image with (0,0) at the top-left; it is not downscaled, so use coordinates as you read them off the image.")
    };
    if let Some((w, h)) = shot.device {
        message += &format!(" Device Simulator: the image covers the full {w}x{h} device screen (safe-area insets included), the same space simulate_mouse_input uses, so coordinates read off it work directly.");
    }
    message += &shot.note;
    Ok(Encoded { width, height, png, quality: used, data, note, message, source: shot.source, no_fast_path: shot.no_fast_path })
}

// --- tools ----------------------------------------------------------------------------------------

fn failed(error: String, no_fast_path: Option<Value>) -> Reply {
    let mut body = obj(json!({ "error": error }));
    body.extend(no_fast_path.map(|reason| ("studioFastPathUnavailable".into(), reason)));
    done(body)
}

/// A whole number from `min` to `max`, or the fallback when the caller gave none.
fn whole(args: &Obj, key: &str, min: u64, max: u64, fallback: u64) -> Result<u64, ToolError> {
    let Some(value) = args.get(key) else { return Ok(fallback) };
    let number = value.as_f64().filter(|n| n.fract() == 0.0 && *n >= min as f64 && *n <= max as f64);
    number.map(|n| n as u64).ok_or_else(|| ToolError::Plain(format!("{key} must be an integer from {min} to {max}")))
}

pub async fn screenshot(app: &Arc<App>, args: &Obj) -> Reply {
    let frames = whole(args, "frames", 1, MAX_FRAMES, 1)?;
    let interval = whole(args, "interval_ms", 0, MAX_INTERVAL_MS, 500)?;
    if (frames - 1) * interval > MAX_SEQUENCE_MS {
        return plain(format!("frames x interval_ms spans {}ms; keep (frames - 1) * interval_ms within {MAX_SEQUENCE_MS}ms", (frames - 1) * interval));
    }
    let (png, quality, grid) = (text(args, "format") == Some("png"), args.get("quality").and_then(Value::as_f64), truthy(args.get("grid")));
    let (instance, client) = viewport(&app.bridge, text(args, "instance_id"))?;
    let studio = Studio { app, instance: &instance, role: client.as_deref().unwrap_or("edit") };
    let view = args.get("view").and_then(Value::as_object).map(|view| pick(view, &["path", "side", "from", "to"]));
    if let Some(view) = &view {
        if client.is_some() {
            return plain("view works while the place is edited. In a playtest, move the camera with execute_luau and target=client-1.");
        }
        if !view.contains_key("path") && !(view.contains_key("from") && view.contains_key("to")) {
            return plain("view needs the path of an object, or from and to as [x, y, z]");
        }
    }

    let turn = app.captures.turn(&instance).await;
    let view = match view {
        Some(view) => Some(studio.look(view).await?),
        None => None,
    };
    let taken = take(&studio, (png && !grid, truthy(args.get("roblox_ui"))), if frames == 1 && !grid { None } else { Some((frames, interval)) }).await;
    let mut seen = Obj::new();
    if let Some(mut view) = view {
        // Whatever happened to the picture, the user gets the camera back.
        let back = studio.look(obj(json!({ "back": true }))).await;
        view.shift_remove("success");
        if let Err(error) = back {
            view.insert("cameraNotPutBack".into(), json!(error.message()));
        }
        seen.insert("view".into(), Value::Object(view));
    }
    drop(turn);
    let mut shots = match taken? {
        Ok(shots) => shots,
        Err(failure) => return failed(failure.error, failure.no_fast_path),
    };

    if frames == 1 && !grid {
        let shot = shots.remove(0).0;
        let no_fast_path = shot.no_fast_path.clone();
        let image = match tokio::task::block_in_place(|| encode(shot, png, quality, MAX_IMAGE)) {
            Ok(image) => image,
            Err(error) => return failed(error, no_fast_path),
        };
        let mut body = obj(json!({ "width": image.width, "height": image.height }));
        image.describe(&mut body);
        let message = if seen.is_empty() { image.message.clone() } else { format!("Screenshot {}x{}px. The camera moved only for this picture, so its coordinates do not fit simulate_mouse_input.{}", image.width, image.height, image.note) };
        body.insert("message".into(), json!(message));
        body.extend(seen);
        body.extend(image.source.as_ref().map(|source| ("source".into(), json!(source))));
        body.extend(image.no_fast_path.clone().map(|reason| ("studioFastPathUnavailable".into(), reason)));
        return with_media(body.into(), vec![image.content()]);
    }

    let timeline: Vec<Value> = (1..).zip(&shots).map(|(frame, (shot, at))| {
        let mut entry = json!({ "frame": frame, "atMs": at, "width": shot.width, "height": shot.height });
        if let Some(source) = &shot.source {
            entry["source"] = json!(source);
        }
        entry
    }).collect();
    let mut notes: Vec<String> = vec![];
    for (shot, _) in &mut shots {
        let note = std::mem::take(&mut shot.note);
        if !notes.contains(&note) {
            notes.push(note);
        }
    }
    let notes = notes.concat();
    let no_fast_path = shots.iter().find_map(|(shot, _)| shot.no_fast_path.clone());
    let mut body = obj(json!({ "frames": timeline }));
    body.extend(seen);

    if grid {
        let (sheet, image) = match tokio::task::block_in_place(|| sheet_of(&shots, png, quality)) {
            Ok(made) => made,
            Err(error) => return failed(error, None),
        };
        body.insert("grid".into(), sheet);
        image.describe(&mut body);
        let grid = &body["grid"];
        let message = format!("Contact sheet of {frames} frames {interval}ms apart: {}x{} tiles of {}x{}px, numbered left to right then top to bottom{}. Tiles are scaled, so take simulate_mouse_input coordinates from a single-frame capture, not from this sheet.{notes}", grid["columns"], grid["rows"], grid["tileWidth"], grid["tileHeight"], image.note);
        body.insert("message".into(), json!(message));
        body.extend(no_fast_path.map(|reason| ("studioFastPathUnavailable".into(), reason)));
        return with_media(body.into(), vec![image.content()]);
    }

    // Separate pictures share one limit.
    let budget = MAX_IMAGE / frames as usize;
    let mut images = vec![];
    for (index, (shot, _)) in (1..).zip(shots) {
        match tokio::task::block_in_place(|| encode(shot, png, quality, budget)) {
            Ok(image) => images.push(image),
            Err(error) => return failed(format!("frame {index} of {frames}: {error} Pass grid: true to get one contact sheet instead."), None),
        }
    }
    body.extend(obj(json!({
        "format": images[0].format(), "mimeType": images[0].mime(),
        "message": format!("{frames} frames {interval}ms apart follow in order. Frame 1: {}{notes}", images[0].message),
    })));
    body.extend(no_fast_path.map(|reason| ("studioFastPathUnavailable".into(), reason)));
    with_media(body.into(), images.iter().map(Encoded::content).collect())
}

/// One picture, or a sequence of them with the time of each.
async fn take(studio: &Studio<'_>, (png, roblox_ui): (bool, bool), sequence: Option<(u64, u64)>) -> Result<Result<Vec<(Shot, u64)>, Failed>, ToolError> {
    let Some((frames, interval)) = sequence else {
        return Ok(studio.shoot(png, roblox_ui).await?.map(|shot| vec![(shot, 0)]));
    };
    let mut shots = vec![];
    let started = Instant::now();
    for index in 0..frames {
        tokio::time::sleep((Duration::from_millis(index * interval)).saturating_sub(started.elapsed())).await;
        let at = started.elapsed().as_millis() as u64;
        match studio.shoot(png, roblox_ui).await? {
            Ok(shot) => shots.push((shot, at)),
            Err(failure) => return Ok(Err(Failed { error: format!("frame {} of {frames}: {}", index + 1, failure.error), ..failure })),
        }
    }
    Ok(Ok(shots))
}

fn sheet_of(shots: &[(Shot, u64)], png: bool, quality: Option<f64>) -> Result<(Value, Encoded), String> {
    let images = shots.iter().map(|(shot, _)| pixels_of(shot)).collect::<Result<Vec<_>, _>>();
    let sheet = contact_sheet(&images.map_err(|e| format!("Could not compose the contact sheet: {e}"))?);
    let (width, height) = (sheet.image.width, sheet.image.height);
    let about = json!({ "columns": sheet.columns, "rows": sheet.rows, "width": width, "height": height, "tileWidth": sheet.tile.0, "tileHeight": sheet.tile.1 });
    let shot = Shot { pixels: Pixels::Raw(sheet.image), width, height, native: (width, height), source: None, note: String::new(), device: None, no_fast_path: None };
    Ok((about, encode(shot, png, quality, MAX_IMAGE)?))
}

/// Settings that bring back the simulator state before the captures. Custom devices cannot be selected again.
fn restoring(before: &Value) -> Result<Obj, ToolError> {
    let Some(active) = before["activeDeviceId"].as_str().filter(|id| before["isSimulating"] == true && *id != "default") else { return Ok(stop_simulation()) };
    let id_of = |device: &Value| ["DeviceId", "deviceId", "Id", "id"].iter().find_map(|k| device.get(*k).filter(|v| !v.is_null()).cloned());
    let built_in = before["devices"].as_array().into_iter().flatten().any(|d| id_of(d) == Some(json!(active)) && d["IsCustom"] != true);
    if !built_in {
        return plain(format!("capture_device_matrix cannot safely restore active custom device \"{active}\". Switch the simulator to default or a built-in preset first, or pass restoreAfter=false only if you intentionally accept changing the simulator state."));
    }
    let mut state = obj(before.clone());
    state.insert("deviceId".into(), json!(active));
    state.retain(|_, value| !value.is_null());
    Ok(obj(json!({ "settings": device_settings(&state)? })))
}

pub async fn device_matrix(app: &Arc<App>, args: &Obj) -> Reply {
    let Some(entries) = args.get("entries").and_then(Value::as_array).filter(|e| !e.is_empty()) else { return plain("capture_device_matrix requires a non-empty entries array") };
    if entries.len() > MAX_MATRIX_ENTRIES {
        return plain(format!("capture_device_matrix supports at most {MAX_MATRIX_ENTRIES} entries per call; split larger matrices into multiple calls"));
    }
    let mut wanted = vec![];
    for (index, entry) in entries.iter().enumerate() {
        let Some(entry) = entry.as_object() else { return plain(format!("entries[{index}] must be an object")) };
        if entry.get("label").is_some_and(|label| !label.is_string()) {
            return plain(format!("entries[{index}].label must be a string when provided"));
        }
        wanted.push((device_settings(entry)?, text(entry, "label")));
    }
    let bridge = &app.bridge;
    let (instance, role) = device_target(bridge, args, "capture_device_matrix")?;
    if role.starts_with("client-") && in_multiplayer_test(bridge, &instance) {
        return plain("capture_device_matrix does not support StudioTestService multiplayer client targets because Roblox scopes temporary screenshot textures per client process");
    }
    let settle = args.get("settleSeconds").and_then(Value::as_f64).map_or(300, |s| (s * 1000.0).max(0.0) as u64);
    let restore = args.get("restoreAfter") != Some(&json!(false));
    let before = read_device(bridge, &instance, &role, restore, None).await?;
    let back = if restore { Some(restoring(&before)?) } else { None };
    let mut shown_before = before;
    if let Some(fields) = shown_before.as_object_mut() {
        fields.shift_remove("devices");
    }

    let studio = Studio { app, instance: &instance, role: &role };
    let (png, quality) = (text(args, "format") == Some("png"), args.get("quality").and_then(Value::as_f64));
    let (mut summaries, mut content, mut failures, mut budget) = (vec![], vec![], vec![], MAX_MATRIX);
    let count = wanted.len();
    for (index, (settings, label)) in wanted.into_iter().enumerate() {
        let name = label.map_or_else(|| format!("entry-{}", index + 1), str::to_string);
        let mut shown_settings = settings.clone();
        shown_settings.extend(label.map(|label| ("label".into(), json!(label))));
        let mut summary = json!({ "index": index, "label": name, "settings": shown_settings });
        let result = async {
            summary["applied"] = set_device(bridge, &instance, &role, obj(json!({ "settings": settings }))).await.map_err(|e| e.message())?;
            tokio::time::sleep(Duration::from_millis(settle)).await;
            studio.image(png, quality, (budget / (count - index)).max(1)).await.map_err(|e| e.message())?.map_err(|failure| failure.error)
        };
        let result: Result<Encoded, String> = result.await;
        let line = match &result {
            Ok(image) => {
                budget -= image.data.len();
                let mut picture = obj(json!({ "width": image.width, "height": image.height, "format": image.format() }));
                if !image.png {
                    picture.insert("quality".into(), json!(image.quality));
                }
                picture.insert("mimeType".into(), json!(image.mime()));
                summary["screenshot"] = picture.into();
                &image.message
            }
            Err(error) => {
                summary["error"] = json!(error);
                failures.push(format!("{name}: {error}"));
                error
            }
        };
        content.push(json!({ "type": "text", "text": format!("capture_device_matrix {}/{count} {name}: {line}", index + 1) }));
        content.extend(result.iter().map(Encoded::content));
        summaries.push(summary);
    }
    let mut summary = obj(json!({ "target": role, "role": role, "restoreAfter": restore, "before": shown_before, "entries": summaries }));
    if let Some(back) = back {
        match set_device(bridge, &instance, &role, back).await {
            Ok(state) => summary.insert("restore".into(), state),
            Err(error) => {
                failures.push(format!("restore: {}", error.message()));
                summary.insert("restoreError".into(), json!(error.message()))
            }
        };
    }
    if !failures.is_empty() {
        return plain(format!("capture_device_matrix failed for {}. Partial result: {}", failures.join("; "), Value::Object(summary)));
    }
    with_media(summary.into(), content)
}
