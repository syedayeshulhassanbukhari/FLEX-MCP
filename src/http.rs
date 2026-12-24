//! The local HTTP server that Studio and other MCP sessions talk to.

use crate::App;
use crate::bridge::{Bridge, DEFAULT_TIMEOUT_MS, Delivery, MAX_FRAME_BYTES, MAX_WAIT_MS, Next, Obj, Peer, ToolError, is_client, now_ms, obj, parse, valid_operation_id};
use crate::mcp;
use axum::Router;
use axum::body::{Body, Bytes, to_bytes};
use axum::extract::ws::rejection::WebSocketUpgradeRejection;
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{FromRequest, Path, Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::{self, Next as Continue};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Notify;

const BODY_LIMIT: usize = 50 * 1024 * 1024;
const PING_EVERY: Duration = Duration::from_secs(10);
const PONG_TIMEOUT_MS: u64 = 30_000;
/// What a forwarding session of the original server may ask of this server.
const FEATURES: [&str; 7] = ["submit", "identity", "status_wait", "script_preconditions", "simulation_reads", "atomic_properties", "micro_profiler_transfer"];

type Shared = State<Arc<App>>;

fn reply(status: u16, body: impl Into<Body>) -> Response {
    let status = StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    (status, [(header::CONTENT_TYPE, "application/json")], body.into()).into_response()
}
fn send(status: u16, body: Value) -> Response {
    reply(status, body.to_string())
}
fn ok(body: Value) -> Response {
    send(200, body)
}

/// A JSON object body of at most 50 MiB.
struct Json(Obj);
impl<S: Send + Sync> FromRequest<S> for Json {
    type Rejection = Response;
    async fn from_request(request: Request, _: &S) -> Result<Self, Response> {
        let bytes: Bytes = to_bytes(request.into_body(), BODY_LIMIT).await.map_err(|_| {
            send(413, json!({
                "error": format!("HTTP request body exceeds {BODY_LIMIT} bytes at http_receive; queued; not_executed"), "code": "request_too_large",
                "details": { "limitBytes": BODY_LIMIT, "stage": "queued", "outcome": "not_executed", "transportStage": "http_receive" },
            }))
        })?;
        if bytes.is_empty() {
            return Ok(Self(Obj::new()));
        }
        match parse(&bytes) {
            Ok(Value::Object(body)) => Ok(Self(body)),
            _ => Err(send(400, json!({ "error": "invalid_json", "message": "The request body must be a JSON object." }))),
        }
    }
}

pub fn router(app: Arc<App>) -> Router {
    let private = Router::new()
        .route("/mcp", post(rpc))
        .route("/mcp/{tool}", post(direct))
        .route("/proxy", post(proxy))
        .route("/topology", get(topology))
        .route("/request-status", get(request_status))
        .route("/unregister-instance-id", post(unregister_instance))
        .route("/create-multiplayer-group", post(create_group))
        .route("/remove-multiplayer-group", post(remove_group))
        .route("/broker/yield", post(async || ok(json!({ "yielding": false, "reason": "mcp_client_attached" }))))
        .layer(middleware::from_fn_with_state(app.clone(), authorize));
    Router::new()
        .route("/health", get(health))
        .route("/status", get(health))
        .route("/ready", post(ready))
        .route("/disconnect", post(disconnect))
        .route("/settings", post(settings))
        .route("/check", post(check))
        .route("/studio", get(studio))
        .route("/events", get(async || websocket_required()))
        .route("/response", post(async || websocket_required()))
        .merge(private)
        .layer(middleware::from_fn_with_state(app.clone(), check_origin))
        .with_state(app)
}

/// Studio never sends an Origin header; a request that has one comes from a web page.
async fn check_origin(State(app): Shared, request: Request, next: Continue) -> Response {
    let Some(origin) = request.headers().get(header::ORIGIN).filter(|o| !o.is_empty()).cloned() else { return next.run(request).await };
    if !app.origins.iter().any(|allowed| allowed.as_bytes() == origin.as_bytes()) {
        let shown = String::from_utf8_lossy(origin.as_bytes());
        return send(403, json!({ "error": "forbidden_origin", "message": format!("Cross-origin requests are not allowed from {shown}. Set ROBLOX_STUDIO_ALLOWED_ORIGINS to allowlist specific origins.") }));
    }
    let mut response = if request.method() == Method::OPTIONS { StatusCode::NO_CONTENT.into_response() } else { next.run(request).await };
    let headers = response.headers_mut();
    headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin);
    headers.insert(header::VARY, HeaderValue::from_static("Origin"));
    headers.insert(header::ACCESS_CONTROL_ALLOW_METHODS, HeaderValue::from_static("GET, POST, DELETE, OPTIONS"));
    headers.insert(header::ACCESS_CONTROL_ALLOW_HEADERS, HeaderValue::from_static("Content-Type, Authorization, X-MCP-Auth, Mcp-Protocol-Version, Mcp-Method, Mcp-Name"));
    response
}

/// Takes the same time wherever the first wrong byte is.
fn same_secret(given: &str, expected: &str) -> bool {
    given.len() == expected.len() && given.bytes().zip(expected.bytes()).fold(0, |diff, (a, b)| diff | (a ^ b)) == 0
}

/// A Studio has no auth token. It shows the secret that it received when it registered.
fn proves(app: &App, headers: &HeaderMap, peer: &str) -> bool {
    let given = headers.get("x-studio-token").and_then(|t| t.to_str().ok()).unwrap_or("");
    app.bridge.token(peer).is_some_and(|token| same_secret(given, &token))
}

async fn authorize(State(app): Shared, request: Request, next: Continue) -> Response {
    let given = |headers: &HeaderMap| {
        let text = |name: &str| headers.get(name).and_then(|v| v.to_str().ok()).map(str::to_string);
        text("x-mcp-auth").filter(|t| !t.is_empty()).or_else(|| text("authorization")?.strip_prefix("Bearer ").map(str::to_string))
    };
    let allowed = app.token.as_ref().is_none_or(|token| given(request.headers()).is_some_and(|g| same_secret(&g, token)));
    if allowed {
        return next.run(request).await;
    }
    send(401, json!({
        "error": "unauthorized",
        "message": format!("Missing or invalid auth token. Send it as \"X-MCP-Auth: <token>\" or \"Authorization: Bearer <token>\". {}", app.token_hint),
    }))
}

fn websocket_required() -> Response {
    let mut response = send(426, json!({ "error": "studio_websocket_required", "protocolVersion": 1 }));
    response.headers_mut().insert(header::UPGRADE, HeaderValue::from_static("websocket"));
    response
}

// --- information ----------------------------------------------------------------------------------

async fn health(State(app): Shared) -> Response {
    let peers = app.bridge.peers();
    let instances = app.bridge.instances_json(false, false);
    // Peer ids stay private: this endpoint needs no token.
    let rejections: Vec<Obj> = app.bridge.rejections().into_iter().map(|mut r| {
        r.shift_remove("peerId");
        r
    }).collect();
    let capabilities = if cfg!(windows) {
        json!({ "studioLifecycle": { "protocolVersion": 3, "endpoint": "/mcp/manage_instance", "hostPlatform": "windows", "windowsInteropAvailable": true, "processIdentity": { "supported": true, "launcher": "windows-retained" } } })
    } else {
        json!({})
    };
    ok(json!({
        "status": "ok", "service": "robloxstudio-mcp", "serverName": "robloxstudio-mcp", "implementation": "rust",
        "version": crate::VERSION, "serverVersion": crate::VERSION, "capabilities": capabilities,
        "pluginConnected": !peers.is_empty(), "instanceCount": instances.as_array().map_or(0, Vec::len), "peerCount": peers.len(),
        "instances": instances, "peers": peers.iter().map(|p| p.json(false, false)).collect::<Vec<_>>(),
        "multiplayerGroups": app.bridge.groups().iter().map(crate::bridge::Group::json).collect::<Vec<_>>(),
        "mcpServerActive": true, "uptime": now_ms().saturating_sub(app.started), "pendingRequests": app.bridge.pending_count(),
        "activeWebSockets": app.bridge.socket_count(), "studioSocketCapacity": 64, "streamableHttp": true, "versionRejections": rejections,
    }))
}

async fn topology(State(app): Shared) -> Response {
    ok(json!({
        "peers": app.bridge.peers().iter().map(|p| p.json(true, true)).collect::<Vec<_>>(),
        "instances": app.bridge.instances_json(true, true),
        "multiplayerGroups": app.bridge.groups().iter().map(crate::bridge::Group::json).collect::<Vec<_>>(),
        "serverVersion": crate::VERSION, "proxyFeatures": FEATURES, "versionRejections": app.bridge.rejections(),
    }))
}

async fn request_status(State(app): Shared, Query(query): Query<Vec<(String, String)>>) -> Response {
    let find = |key: &str| query.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str());
    let Some(id) = find("requestId").filter(|id| !id.is_empty() && id.len() <= 1024) else { return send(400, json!({ "error": "invalid_request_id" })) };
    let Some(wait) = find("waitMs").map_or(Some(0), |w| w.parse().ok()).filter(|w| *w <= MAX_WAIT_MS) else {
        return send(400, json!({ "error": format!("waitMs must be an integer between 0 and {MAX_WAIT_MS}") }));
    };
    ok(json!({ "status": app.bridge.wait_status(id, wait).await }))
}

// --- registration ---------------------------------------------------------------------------------

async fn ready(State(app): Shared, Json(body): Json) -> Response {
    let text = |key: &str| body.get(key).and_then(Value::as_str).map(str::to_string);
    let is_text = |key: &str| body.get(key).and_then(Value::as_str).is_some_and(|v| !v.is_empty());
    let request: Obj = [
        ("peerId", 's'), ("transportPeerId", 's'), ("instanceId", 's'), ("multiplayerGroupId", 's'), ("role", 's'), ("placeId", 'n'), ("placeName", 's'),
        ("placeKey", 's'), ("dataModelName", 's'), ("isRunning", 'b'), ("pluginVersion", 's'), ("pluginVariant", 's'), ("timestamp", 'n'),
    ]
    .into_iter()
    .filter_map(|(key, kind)| {
        let value = body.get(key).filter(|v| match kind { 's' => v.is_string(), 'n' => v.is_number(), _ => v.is_boolean() })?;
        Some((key.to_string(), value.clone()))
    })
    .collect();
    let refuse = |status: u16, error: &str, message: String, extra: Value| {
        let mut out = obj(json!({ "success": false, "error": error, "message": message }));
        out.extend(obj(extra));
        out.insert("request".into(), Value::Object(request.clone()));
        send(status, Value::Object(out))
    };
    let missing: Vec<&str> = ["peerId", "transportPeerId", "instanceId", "role", "placeId", "placeName", "dataModelName", "isRunning", "pluginVersion", "pluginVariant", "timestamp"]
        .into_iter()
        .filter(|key| match *key {
            "placeName" | "dataModelName" | "placeId" | "timestamp" | "isRunning" => !request.contains_key(*key),
            _ => !is_text(key),
        })
        .collect();
    if !missing.is_empty() {
        return refuse(400, "missing_ready_fields", format!("/ready missing required field(s): {}", missing.join(", ")), json!({ "missingFields": missing }));
    }
    if body.contains_key("multiplayerGroupId") && !is_text("multiplayerGroupId") {
        return refuse(400, "invalid_multiplayer_group_id", "multiplayerGroupId must be a non-empty string when provided.".into(), json!({}));
    }
    let get = |key: &str| text(key).unwrap_or_default();
    let (id, transport, role, version) = (get("peerId"), get("transportPeerId"), get("role"), get("pluginVersion"));
    if version != crate::VERSION {
        let mut rejection = request.clone();
        rejection.retain(|key, _| ["peerId", "instanceId", "role", "placeId", "placeName", "dataModelName", "pluginVersion", "pluginVariant"].contains(&key.as_str()));
        if app.bridge.record_rejection(rejection, app.port) {
            eprintln!("[plugin-version-rejected] Studio plugin v{version} does not match MCP server v{} for {}/{role}", crate::VERSION, get("instanceId"));
        }
        return refuse(426, "plugin_version_mismatch", format!("Studio plugin v{version} does not match MCP server v{}.", crate::VERSION), json!({ "pluginVersion": version, "serverVersion": crate::VERSION }));
    }
    let client = role == "client" || (is_client(&role) && !role.starts_with("client-0"));
    let proxied = transport != id;
    if proxied != client || (!client && role != "edit" && role != "server") {
        return refuse(400, "invalid_peer_topology", "Transport Peers must use the edit or server role; client Peers must use a distinct server transport Peer.".into(), json!({}));
    }
    let group = text("multiplayerGroupId");
    if proxied {
        let owner = app.bridge.peer(&transport).filter(|o| o.transport == transport && o.role == "server");
        if !owner.is_some_and(|o| o.instance == get("instanceId") || (group.is_some() && o.group == group)) {
            return refuse(409, "transport_peer_unavailable", "A client Peer requires a registered server transport Peer in the same Instance or explicit MultiplayerGroup.".into(), json!({}));
        }
    }
    let peer = Peer {
        id: id.clone(), transport, instance: get("instanceId"), group, role, place_id: body["placeId"].clone(), place_name: get("placeName"),
        place_key: text("placeKey"), data_model_name: get("dataModelName"), is_running: body["isRunning"] == true, plugin_version: version,
        plugin_variant: get("pluginVariant"), last_activity: 0, connected_at: 0,
    };
    let peer = match app.bridge.register(peer) {
        Ok(peer) => peer,
        Err(error) => return refuse(409, error.code, error.message, json!({ "existing": error.existing })),
    };
    let mut out = obj(json!({ "success": true, "assignedRole": peer.role, "peerId": peer.id, "instanceId": peer.instance }));
    out.extend(peer.group.map(|g| ("multiplayerGroupId".into(), json!(g))));
    out.insert("serverVersion".into(), json!(crate::VERSION));
    if !proxied {
        let Some(token) = app.bridge.issue_token(&id) else {
            app.bridge.unregister(&id);
            return send(503, json!({ "success": false, "error": "studio_session_capacity_reached" }));
        };
        out.insert("protocolVersion".into(), json!(1));
        out.insert("transportToken".into(), json!(token));
    }
    ok(Value::Object(out))
}

fn named(body: &Obj, key: &str) -> Option<String> {
    body.get(key).and_then(Value::as_str).filter(|v| !v.is_empty()).map(str::to_string)
}

async fn disconnect(State(app): Shared, Json(body): Json) -> Response {
    if let Some(id) = named(&body, "peerId") {
        app.bridge.unregister(&id);
    }
    ok(json!({ "success": true }))
}
/// The panel of a connected Studio, in edit mode: nothing else may see or change the settings.
fn from_panel(app: &App, headers: &HeaderMap, body: &Obj) -> Result<(), Response> {
    let id = named(body, "peerId").unwrap_or_default();
    if app.bridge.peer(&id).is_some_and(|p| p.role == "edit") && proves(app, headers, &id) {
        return Ok(());
    }
    Err(send(401, json!({ "error": "unauthorized", "message": "This Studio is not connected. Press Disconnect and Connect, then try again." })))
}
/// The Keys page of the Studio panel: saves a change, if there is one, and answers with what is set.
async fn settings(State(app): Shared, headers: HeaderMap, Json(body): Json) -> Response {
    if let Err(refused) = from_panel(&app, &headers, &body) {
        return refused;
    }
    match crate::services::save(&body) {
        Ok(()) => ok(crate::services::list()),
        Err(message) => send(400, json!({ "error": "invalid_setting", "message": message })),
    }
}
/// "Check my setup" in the Studio panel.
async fn check(State(app): Shared, headers: HeaderMap, Json(body): Json) -> Response {
    if let Err(refused) = from_panel(&app, &headers, &body) {
        return refused;
    }
    ok(json!({ "checks": crate::check::all(named(&body, "panel").as_deref()).await }))
}
async fn unregister_instance(State(app): Shared, Json(body): Json) -> Response {
    let Some(id) = named(&body, "instanceId") else { return send(400, json!({ "error": "instanceId is required" })) };
    let removed: Vec<Value> = app.bridge.unregister_instance(&id).iter().map(|p| p.json(true, false)).collect();
    ok(json!({ "success": true, "removed": removed }))
}
async fn create_group(State(app): Shared, Json(body): Json) -> Response {
    let (Some(group), Some(controller)) = (named(&body, "groupId"), named(&body, "controllerInstanceId")) else {
        return send(400, json!({ "error": "groupId and controllerInstanceId are required" }));
    };
    match app.bridge.create_group(&group, &controller) {
        Ok(group) => ok(json!({ "success": true, "group": group.json() })),
        Err(message) => send(500, json!({ "success": false, "error": message })),
    }
}
async fn remove_group(State(app): Shared, Json(body): Json) -> Response {
    let Some(id) = named(&body, "groupId") else { return send(400, json!({ "error": "groupId is required" })) };
    match app.bridge.remove_group(&id) {
        Ok(None) => ok(json!({ "success": true })),
        Ok(Some(group)) => ok(json!({ "success": true, "removed": group.json() })),
        Err(()) => send(409, json!({ "success": false, "error": "multiplayer_group_in_use", "message": format!("Multiplayer Group \"{id}\" still has connected runtime peers and cannot be removed."), "groupId": id })),
    }
}

// --- calls ----------------------------------------------------------------------------------------

async fn rpc(State(app): Shared, Json(message): Json) -> Response {
    match mcp::handle(&app, &mcp::Session::default(), Value::Object(message), |_| {}).await {
        Some(line) => reply(200, line),
        None => StatusCode::ACCEPTED.into_response(),
    }
}

async fn direct(State(app): Shared, Path(tool): Path<String>, Json(args): Json) -> Response {
    if mcp::tool(&tool).is_none() {
        return send(404, json!({ "error": "unknown_tool", "message": format!("Tool {tool} not found") }));
    }
    let (status, body) = mcp::plain_reply(crate::tools::run(&app, &tool, args).await);
    reply(status, body)
}

/// One Studio request for another session. It ends when that session disconnects, unless it was submitted.
async fn proxy(State(app): Shared, Json(mut body): Json) -> Response {
    let bad = |error: &str| send(400, json!({ "error": error }));
    let (Some(endpoint), Some(target)) = (named(&body, "endpoint"), named(&body, "targetPeerId")) else { return bad("endpoint and targetPeerId are required") };
    let timeout = match body.get("timeoutMs") {
        None => DEFAULT_TIMEOUT_MS,
        Some(ms) => match ms.as_u64().filter(|ms| (1..=MAX_WAIT_MS).contains(ms)) {
            Some(ms) => ms,
            None => return bad("timeoutMs must be an integer between 1 and 300000"),
        },
    };
    let operation = body.get("operationId").map(|id| id.as_str().unwrap_or("").to_string());
    if operation.as_ref().is_some_and(|id| !valid_operation_id(id)) {
        return bad("operationId must be a non-empty string of at most 128 characters");
    }
    if body.get("submit").is_some_and(|s| !s.is_boolean()) {
        return bad("submit must be a boolean");
    }
    let data = body.remove("data").unwrap_or(json!({}));
    let (identity, operation) = (body.get("identity"), operation.as_deref());
    let result = if body.get("submit") == Some(&json!(true)) {
        app.bridge.submit(&endpoint, &data, &target, timeout, operation, identity).map(|id| Arc::new(app.bridge.status(&id).unwrap_or(Value::Null)))
    } else {
        app.bridge.request(&endpoint, &data, &target, timeout, operation, identity, true).await
    };
    match result {
        Ok(response) => reply(200, format!(r#"{{"response":{response}}}"#)),
        Err(ToolError::Request { code, message, details }) => send(500, json!({ "error": message, "code": code, "details": details })),
        Err(ToolError::Raw(error)) => send(500, json!({ "error": error })),
        Err(error) => send(500, json!({ "error": error.message() })),
    }
}

// --- the Studio socket ----------------------------------------------------------------------------

async fn studio(State(app): Shared, Query(query): Query<Vec<(String, String)>>, headers: HeaderMap, upgrade: Result<WebSocketUpgrade, WebSocketUpgradeRejection>) -> Response {
    let Ok(upgrade) = upgrade else { return websocket_required() };
    let only = |key: &str| {
        let mut values = query.iter().filter(|(k, _)| k == key).map(|(_, v)| v.clone());
        values.next().filter(|v| !v.is_empty() && values.next().is_none())
    };
    let refuse = |status: u16, error: &str| send(status, json!({ "error": error }));
    if only("protocolVersion").as_deref() != Some("1") {
        return refuse(426, "studio_protocol_mismatch");
    }
    let Some(id) = only("peerId") else { return refuse(400, "missing_peer_id") };
    let Some(peer) = app.bridge.peer(&id) else { return refuse(404, "unknown_peer") };
    if peer.transport != id {
        return refuse(403, "peer_has_no_socket");
    }
    if !proves(&app, &headers, &id) {
        return refuse(401, "invalid_studio_token");
    }
    let Some((generation, wake)) = app.bridge.open_socket(&id) else { return refuse(503, "studio_socket_capacity_reached") };
    let failed = app.clone();
    let failed_id = id.clone();
    upgrade
        .max_message_size(MAX_FRAME_BYTES)
        .max_frame_size(MAX_FRAME_BYTES)
        .on_failed_upgrade(move |_| failed.bridge.close_socket(&failed_id, generation))
        .on_upgrade(move |socket| async move {
            serve_studio(&app.bridge, &id, generation, &wake, socket).await;
            app.bridge.close_socket(&id, generation);
        })
}

async fn serve_studio(bridge: &Bridge, id: &str, generation: u64, wake: &Notify, socket: WebSocket) {
    let (mut sink, mut stream) = socket.split();
    let write = async {
        let mut delivery = Delivery::default();
        delivery.status_due = true;
        let mut tick = tokio::time::interval_at(tokio::time::Instant::now() + PING_EVERY, PING_EVERY);
        loop {
            loop {
                match bridge.next_frame(id, generation, &mut delivery) {
                    Next::Send(frame) => sink.send(Message::Text(frame.into())).await?,
                    Next::Idle => break,
                    Next::Close(code, reason) => return sink.send(Message::Close(Some(CloseFrame { code, reason: reason.into() }))).await,
                }
            }
            tokio::select! {
                () = wake.notified() => delivery.status_due = true,
                _ = tick.tick() => {
                    if bridge.unanswered_for(id) > PONG_TIMEOUT_MS {
                        bridge.request_close(id, generation, 1001, "pong_timeout");
                        continue;
                    }
                    delivery.status_due = true;
                    delivery.heartbeat_due = true;
                    sink.send(Message::Ping(Bytes::new())).await?;
                }
            }
        }
    };
    let read = async {
        while let Some(Ok(message)) = stream.next().await {
            match message {
                Message::Text(text) => {
                    if let Err((code, reason)) = bridge.receive(id, generation, &text) {
                        bridge.request_close(id, generation, code, reason);
                    }
                }
                Message::Binary(_) => bridge.request_close(id, generation, 1003, "text_only"),
                Message::Pong(_) => bridge.pong(id, generation),
                Message::Ping(_) => {}
                Message::Close(_) => break,
            }
        }
    };
    // Both run at once, so a large frame in one direction never blocks the other.
    tokio::select! {
        result = write => { let _: Result<(), axum::Error> = result; }
        () = read => {}
    }
}
