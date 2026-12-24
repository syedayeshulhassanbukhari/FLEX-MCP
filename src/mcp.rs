//! The MCP protocol: catalog, argument validation, result shape and the JSON-RPC methods.

use crate::App;
use crate::bridge::{Obj, ToolError, obj};
use crate::tools::{self, Outcome, bounded};
use serde_json::{Value, json};
use std::sync::{Arc, LazyLock, Mutex};

const PROTOCOLS: [&str; 5] = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05", "2024-10-07"];
const GUIDE_URI: &str = "robloxstudio://tool-guides";

/// The names, descriptions and schemas the original server lists.
static CATALOG: LazyLock<Value> = LazyLock::new(|| serde_json::from_str(include_str!("../assets/catalog.json")).expect("the bundled catalog is valid JSON"));

/// Tools listed at once with --defer-tools. The rest are added by load_tool.
const COMMON: [&str; 22] = [
    "get_connected_instances", "get_place_info", "get_request_status", "search_objects", "get_project_structure",
    "get_instance_properties", "get_attributes", "grep_scripts", "get_script_source", "set_script_source",
    "edit_script_lines", "insert_script_lines", "delete_script_lines", "set_properties", "selection", "execute_luau",
    "solo_playtest", "eval_server_runtime", "eval_client_runtime", "get_runtime_logs", "capture_screenshot", "get_roblox_docs",
];

const INTERNAL_KEYS: [&str; 12] = [
    "bundleModifiedAt", "bundlePath", "bundleSha256", "connectedAt", "debug", "diagnostics", "internal", "lastActivity",
    "transportPeerId", "pluginVariant", "pluginVersion", "serverVersion",
];

fn tools() -> impl Iterator<Item = &'static Value> {
    CATALOG["tools"].as_array().into_iter().flatten()
}
pub fn tool(name: &str) -> Option<&'static Value> {
    tools().find(|t| t["name"] == name)
}

/// How one client sees the catalog. Never shared between clients.
#[derive(Default)]
pub struct Session {
    pub compact: bool,
    pub defer: bool,
    loaded: Mutex<Vec<String>>,
}

impl Session {
    pub fn new(compact: bool, defer: bool) -> Self {
        Self { compact, defer, loaded: Mutex::default() }
    }
    fn loaded(&self) -> Vec<String> {
        self.loaded.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }
    fn deferred(&self, name: &str) -> bool {
        self.defer && !COMMON.contains(&name)
    }
    fn offers(&self, name: &str) -> bool {
        tool(name).is_some() && (!self.deferred(name) || self.loaded().iter().any(|l| l == name))
    }
    fn list(&self) -> String {
        if !self.compact && !self.defer {
            static ALL: LazyLock<String> = LazyLock::new(|| json!({ "tools": CATALOG["tools"] }).to_string());
            return ALL.clone();
        }
        let show = |tool: &Value| {
            let mut tool = tool.clone();
            if self.compact && crate::compact::TOOLS.contains(&tool["name"].as_str().unwrap_or(""))
                && let Some(fields) = tool.as_object_mut()
            {
                fields.shift_remove("outputSchema");
            }
            tool
        };
        let mut list: Vec<Value> = tools().filter(|t| !self.deferred(t["name"].as_str().unwrap_or(""))).map(show).collect();
        if self.defer {
            let names: Vec<&Value> = tools().map(|t| &t["name"]).filter(|n| self.deferred(n.as_str().unwrap_or(""))).collect();
            list.push(json!({
                "name": "load_tool", "description": "Use to add a specialized tool to this session without running it.",
                "inputSchema": { "type": "object", "additionalProperties": false, "required": ["name"], "properties": { "name": { "type": "string", "enum": names, "description": "Tool to expose." } } },
                "annotations": { "readOnlyHint": true, "destructiveHint": false, "idempotentHint": true, "openWorldHint": false },
            }));
            list.extend(self.loaded().iter().filter_map(|name| tool(name)).map(show));
        }
        json!({ "tools": list }).to_string()
    }
}

// --- validation -----------------------------------------------------------------------------------

/// Checks `value` against the JSON Schema keywords the tools use and words errors as Ajv does.
fn validate(schema: &Value, value: &Value, path: &str, errors: &mut Vec<String>) {
    let mut fail = |message: String| errors.push(format!("{path} {message}"));
    let number = value.as_f64();
    if let Some(kind) = schema["type"].as_str() {
        let ok = match kind {
            "string" => value.is_string(),
            "number" => value.is_number(),
            "integer" => number.is_some_and(|n| n.fract() == 0.0),
            "boolean" => value.is_boolean(),
            "array" => value.is_array(),
            "object" => value.is_object(),
            _ => true,
        };
        if !ok {
            fail(format!("must be {kind}"));
        }
    }
    if let Some(n) = number {
        let mut limit = |key: &str, sign: &str, ok: fn(f64, f64) -> bool| {
            if let Some(bound) = schema[key].as_f64().filter(|bound| !ok(n, *bound)) {
                fail(format!("must be {sign} {bound}"));
            }
        };
        limit("maximum", "<=", |n, b| n <= b);
        limit("minimum", ">=", |n, b| n >= b);
        limit("exclusiveMinimum", ">", |n, b| n > b);
    }
    if let Some(text) = value.as_str() {
        let length = text.chars().count() as u64;
        if let Some(max) = schema["maxLength"].as_u64().filter(|max| length > *max) {
            fail(format!("must NOT have more than {max} characters"));
        }
        if let Some(min) = schema["minLength"].as_u64().filter(|min| length < *min) {
            fail(format!("must NOT have fewer than {min} characters"));
        }
        let misses = |pattern: &&str| !regex_lite::Regex::new(pattern).is_ok_and(|p| p.is_match(text));
        if let Some(pattern) = schema["pattern"].as_str().filter(misses) {
            fail(format!("must match pattern \"{pattern}\""));
        }
    }
    if schema["enum"].as_array().is_some_and(|allowed| !allowed.contains(value)) {
        fail("must be equal to one of the allowed values".into());
    }
    if let Some(options) = schema["oneOf"].as_array() {
        let (mut misses, mut matches) = (vec![], 0);
        // Like Ajv, stop at the second match and keep the errors of the misses before it.
        for option in options {
            let before = misses.len();
            validate(option, value, path, &mut misses);
            matches += usize::from(misses.len() == before);
            if matches == 2 {
                break;
            }
        }
        if matches != 1 {
            errors.append(&mut misses);
            errors.push(format!("{path} must match exactly one schema in oneOf"));
        }
    }
    if let Some(items) = value.as_array() {
        if let Some(max) = schema["maxItems"].as_u64().filter(|max| items.len() as u64 > *max) {
            errors.push(format!("{path} must NOT have more than {max} items"));
        }
        if schema["items"].is_object() {
            for (i, item) in items.iter().enumerate() {
                validate(&schema["items"], item, &format!("{path}/{i}"), errors);
            }
        }
    }
    if let Some(fields) = value.as_object() {
        for key in schema["required"].as_array().into_iter().flatten().filter_map(Value::as_str) {
            if !fields.contains_key(key) {
                errors.push(format!("{path} must have required property '{key}'"));
            }
        }
        for key in fields.keys().filter(|_| schema["propertyNames"].is_object()) {
            let before = errors.len();
            validate(&schema["propertyNames"], &json!(key), path, errors);
            if errors.len() > before {
                errors.push(format!("{path} property name must be valid"));
            }
        }
        let child = |key: &str| format!("{path}/{}", key.replace('~', "~0").replace('/', "~1"));
        let known = schema["properties"].as_object();
        for (key, field) in fields.iter().filter(|(key, _)| !known.is_some_and(|k| k.contains_key(*key))) {
            if schema["additionalProperties"].is_object() {
                validate(&schema["additionalProperties"], field, &child(key), errors);
            } else if schema["additionalProperties"] == false {
                errors.push(format!("{path} must NOT have additional properties"));
            }
        }
        for (key, property) in known.into_iter().flatten() {
            if let Some(field) = fields.get(key) {
                validate(property, field, &child(key), errors);
            }
        }
    }
}

// --- results --------------------------------------------------------------------------------------

pub fn error_body(error: &ToolError) -> Obj {
    match error {
        ToolError::Routing { code, message, data } => {
            let rename = |list: &Value, names: &[(&str, &str)]| -> Value {
                let row = |item: &Value| names.iter().filter_map(|(from, to)| Some(((*to).to_string(), item.get(*from)?.clone()))).collect::<Obj>();
                list.as_array().into_iter().flatten().map(row).map(Value::Object).collect()
            };
            obj(json!({
                "error": code, "message": message, "count": data["count"],
                "instances": rename(&data["instances"], &[("id", "instance_id"), ("multiplayerGroupId", "multiplayer_group_id"), ("placeId", "place_id"), ("placeName", "place_name"), ("peers", "peers")]),
                "multiplayer_groups": rename(&data["multiplayerGroups"], &[("id", "multiplayer_group_id"), ("controllerInstanceId", "controller_instance_id"), ("instances", "instances")]),
            }))
        }
        ToolError::Request { code, message, details } => {
            let mut body = obj(json!({ "error": code, "message": bounded(message) }));
            body.extend(details.clone());
            body
        }
        ToolError::Raw(value) if !value.is_string() => obj(json!({ "error": "tool_failed", "message": "Tool execution failed." })),
        other => obj(json!({ "error": "tool_failed", "message": bounded(&other.message()) })),
    }
}

pub fn reports_failure(value: &Value) -> bool {
    value.get("success") == Some(&Value::Bool(false)) || value.get("error").and_then(Value::as_str).is_some_and(|e| !e.is_empty())
}

/// The object as JSON without the server's own metadata keys. Written directly to avoid copying large replies.
fn public_json(fields: &Obj) -> String {
    let mut out = String::from("{");
    for (key, value) in fields.iter().filter(|(key, _)| !INTERNAL_KEYS.contains(&key.as_str())) {
        if out.len() > 1 {
            out.push(',');
        }
        out.push_str(&json!(key).to_string());
        out.push(':');
        out.push_str(&serde_json::to_string(value).unwrap_or_else(|_| "null".into()));
    }
    out.push('}');
    out
}
fn text_result(text: &str, error: bool) -> String {
    let flag = if error { r#","isError":true"# } else { "" };
    format!(r#"{{"content":[{{"type":"text","text":{}}}]{flag}}}"#, json!(text))
}

/// An MCP `result` as JSON text. `compact` names the tool whose reply may be shortened for the agent.
fn shape(reply: Result<Outcome, ToolError>, compact: Option<&str>) -> String {
    let (value, failed) = match reply {
        Ok(Outcome::Mcp(result)) => {
            let whole = result["isError"] != true && result["content"].as_array().is_some_and(|c| c.len() == 1);
            return match compact.filter(|_| whole).and_then(|name| crate::compact::project(name, &result["structuredContent"])) {
                Some(text) => text_result(&text, false),
                None => result.to_string(),
            };
        }
        Ok(Outcome::Json(value)) => {
            let failed = reports_failure(&value);
            (value, failed)
        }
        Ok(Outcome::Failed(value)) => (Arc::new(value), true),
        Err(error) => (Arc::new(Value::Object(error_body(&error))), true),
    };
    let Some(fields) = value.as_object() else { return text_result(&value.to_string(), failed) };
    if let Some(text) = compact.filter(|_| !failed).and_then(|name| crate::compact::project(name, &value)) {
        return text_result(&text, false);
    }
    let body = public_json(fields);
    let flag = if failed { r#","isError":true"# } else { "" };
    format!(r#"{{"content":[{{"type":"text","text":{}}}],"structuredContent":{body}{flag}}}"#, json!(body))
}

/// The reply of `POST /mcp/<tool>`: a status and a plain JSON body.
pub fn plain_reply(reply: Result<Outcome, ToolError>) -> (u16, String) {
    match reply {
        Ok(Outcome::Json(value)) => (200, value.as_object().map_or_else(|| text_result(&value.to_string(), false), public_json)),
        Ok(Outcome::Failed(value)) => (200, value.to_string()),
        Ok(Outcome::Mcp(mut result)) => {
            let status = if result["isError"] == true { 500 } else { 200 };
            let only_json = result["content"].as_array().is_some_and(|c| c.len() == 1);
            if only_json && result["structuredContent"].is_object() {
                return (status, result["structuredContent"].take().to_string());
            }
            (status, result.to_string())
        }
        Err(error) => (if matches!(error, ToolError::Routing { .. }) { 400 } else { 500 }, Value::Object(error_body(&error)).to_string()),
    }
}

// --- JSON-RPC -------------------------------------------------------------------------------------

type RpcError = Value;

fn rpc_error<T>(code: i32, message: impl Into<String>) -> Result<T, RpcError> {
    Err(json!({ "code": code, "message": message.into() }))
}

/// Answers one request. `None` for a notification. `notify` sends a notification to the same client.
pub async fn handle(app: &Arc<App>, session: &Session, message: Value, notify: impl Fn(String)) -> Option<String> {
    let mut message = obj(message);
    let id = message.get("id").cloned()?;
    let method = message.get("method").and_then(Value::as_str)?.to_string();
    let params = message.remove("params").unwrap_or(Value::Null);
    Some(match dispatch(app, session, &method, params, notify).await {
        Ok(result) => format!(r#"{{"result":{result},"jsonrpc":"2.0","id":{id}}}"#),
        Err(error) => format!(r#"{{"jsonrpc":"2.0","id":{id},"error":{error}}}"#),
    })
}

async fn dispatch(app: &Arc<App>, session: &Session, method: &str, mut params: Value, notify: impl Fn(String)) -> Result<String, RpcError> {
    Ok(match method {
        "initialize" => {
            let asked = params["protocolVersion"].as_str().unwrap_or("");
            let version = PROTOCOLS.iter().find(|v| **v == asked).unwrap_or(&PROTOCOLS[0]);
            let deferred = if session.defer { " For specialized tools, call load_tool with a listed name, then call the newly available tool." } else { "" };
            json!({
                "protocolVersion": version,
                "capabilities": { "resources": { "listChanged": true }, "tools": { "listChanged": true } },
                "serverInfo": { "name": "robloxstudio-mcp", "version": env!("CARGO_PKG_VERSION") },
                "instructions": format!("{}{deferred}", CATALOG["instructions"].as_str().unwrap_or("")),
            })
            .to_string()
        }
        "ping" => "{}".into(),
        "tools/list" => session.list(),
        "resources/list" => json!({ "resources": CATALOG["resources"] }).to_string(),
        "resources/templates/list" => json!({ "resourceTemplates": CATALOG["resourceTemplates"] }).to_string(),
        "resources/read" => {
            let uri = params["uri"].as_str().unwrap_or("").to_string();
            if uri == GUIDE_URI {
                json!({ "contents": [{ "uri": uri, "mimeType": "text/markdown", "text": include_str!("../assets/guide.md") }] }).to_string()
            } else if crate::docs::is_page(&uri) {
                match crate::docs::resource(&uri).await {
                    Ok(page) => json!({ "contents": [{ "uri": uri, "mimeType": "text/markdown", "text": page }] }).to_string(),
                    Err((code, message)) => return rpc_error(code, message),
                }
            } else {
                return Err(json!({ "code": -32602, "message": format!("Resource not found: {uri}"), "data": { "uri": uri } }));
            }
        }
        "tools/call" => {
            let name = params["name"].as_str().unwrap_or("").to_string();
            let mut args = match params["arguments"].take() {
                Value::Null => Obj::new(),
                Value::Object(args) => args,
                _ => return rpc_error(-32602, "Invalid tools/call request: params.arguments must be an object"),
            };
            if session.defer && name == "load_tool" {
                return Ok(load_tool(session, &args, notify));
            }
            if !session.offers(&name) {
                return rpc_error(-32602, format!("Tool {name} not found"));
            }
            if let Some(schema) = tool(&name) {
                let mut errors = vec![];
                // The schema cannot say "instancePath or scripts": the API takes no anyOf at the top.
                if ["get_script_source", "edit_script_lines"].contains(&name.as_str()) && !["instancePath", "scripts"].iter().any(|k| args.contains_key(*k)) {
                    errors.push("data must have required property 'instancePath'".to_string());
                }
                let args = Value::Object(args.clone());
                validate(&schema["inputSchema"], &args, "data", &mut errors);
                if !errors.is_empty() {
                    return Ok(text_result(&format!("Input validation error: Invalid arguments for tool {name}: {}", errors.join(", ")), true));
                }
            }
            let reply = if app.owns_port() || !tools::may_forward(app, &name, &mut args) {
                tools::run(app, &name, args).await
            } else {
                match app.forward("tools/call", json!({ "name": name, "arguments": args })).await {
                    Some(reply) => reply.map(Outcome::Mcp),
                    // The owner had gone before it received anything, and this server took its place.
                    None => tools::run(app, &name, args).await,
                }
            };
            shape(reply, session.compact.then_some(name.as_str()))
        }
        _ => return rpc_error(-32601, "Method not found"),
    })
}

fn load_tool(session: &Session, args: &Obj, notify: impl Fn(String)) -> String {
    let Some(name) = args.get("name").and_then(Value::as_str).filter(|n| tool(n).is_some() && session.deferred(n)) else {
        return text_result("Input validation error: Invalid arguments for tool load_tool: data/name must be equal to one of the allowed values", true);
    };
    let mut loaded = session.loaded.lock().unwrap_or_else(|p| p.into_inner());
    if !loaded.iter().any(|l| l == name) {
        loaded.push(name.into());
        notify(json!({ "jsonrpc": "2.0", "method": "notifications/tools/list_changed" }).to_string());
    }
    text_result(&format!("{name} available."), false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_has_the_listed_tools() {
        for name in COMMON.iter().chain(&crate::compact::TOOLS) {
            assert!(tool(name).is_some(), "{name} is not in the catalog");
        }
        let mut errors = vec![];
        let schema = json!({ "propertyNames": { "pattern": "^[a-z]+$" }, "additionalProperties": { "pattern": "^(server|client-[0-9]+)$" } });
        validate(&schema, &json!({ "A": "server", "b": "client-x" }), "data", &mut errors);
        assert_eq!(errors, ["data must match pattern \"^[a-z]+$\"", "data property name must be valid", "data/b must match pattern \"^(server|client-[0-9]+)$\""]);
    }
}
