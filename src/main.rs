//! Roblox Studio MCP server. One process owns the Studio port; every other session forwards its calls to it.

mod analysis;
mod apps;
mod assets;
mod blender;
mod bridge;
mod capture;
mod check;
mod cloud;
mod compact;
mod docs;
mod experience;
mod generate;
mod http;
mod images;
mod installer;
mod launches;
mod libmp;
mod mcp;
mod monetization;
mod playtest;
mod processes;
mod profiler;
mod rbxm;
mod save;
mod services;
mod setup;
mod simulation;
mod skills;
mod studio;
mod tools;
mod video;
mod web;
mod window;

use bridge::{Bridge, ToolError, now_ms, obj, parse, plain};
use http_body_util::{BodyExt, Full};
use hyper::body::Bytes;
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio::task::{AbortHandle, JoinSet};

/// The version of the plugin in assets/, which both sides compare before they connect. Our own is in Cargo.toml.
pub const VERSION: &str = "3.7.0";
const RETRY_BIND: Duration = Duration::from_secs(5);

pub struct App {
    pub bridge: Arc<Bridge>,
    pub host: String,
    pub port: u16,
    pub token: Option<String>,
    pub token_hint: String,
    pub origins: Vec<String>,
    pub started: u64,
    /// How long a call may take before it answers "pending", because MCP clients give up on their own.
    pub budget_ms: u64,
    install_plugin: bool,
    owner: AtomicBool,
    binding: tokio::sync::Mutex<()>,
    jobs: Mutex<Vec<Arc<tools::Job>>>,
    uploads: generate::Uploads,
    captures: capture::Captures,
    launches: launches::Launches,
    videos: video::Videos,
}

enum Unreachable {
    /// Nothing was sent.
    Refused,
    /// The connection ended after the request may have arrived.
    Lost(String),
}

impl App {
    pub fn jobs(&self) -> MutexGuard<'_, Vec<Arc<tools::Job>>> {
        self.jobs.lock().unwrap_or_else(|p| p.into_inner())
    }
    pub fn owns_port(&self) -> bool {
        self.owner.load(Ordering::Acquire)
    }

    /// Takes the Studio port if it is free. True when this process owns it.
    async fn claim_port(self: &Arc<Self>) -> bool {
        let _one_at_a_time = self.binding.lock().await;
        if self.owns_port() {
            return true;
        }
        let bind = || TcpListener::bind((self.host.as_str(), self.port));
        let mut listener = bind().await;
        if listener.is_err() {
            // An older Node server whose client has gone gives the port away when asked.
            let asked = self.exchange("/broker/yield", Some("{}".into())).await;
            let answer: Value = asked.ok().and_then(|(_, body)| serde_json::from_str(&body).ok()).unwrap_or(Value::Null);
            if answer["yielding"] == true {
                let until = now_ms() + answer["drainMs"].as_u64().unwrap_or(0) + 3_000;
                while listener.is_err() && now_ms() < until {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    listener = bind().await;
                }
            }
        }
        let Ok(listener) = listener else { return false };
        let router = http::router(self.clone());
        tokio::spawn(async move { axum::serve(listener, router).await });
        self.owner.store(true, Ordering::Release);
        eprintln!("HTTP server listening on {}:{} for the Studio plugin", self.host, self.port);
        if self.install_plugin {
            let done = setup::install_plugin().unwrap_or_else(|e| format!("Auto-install skipped: {e}"));
            eprintln!("[install-plugin] {done}");
        }
        true
    }

    /// One HTTP exchange with the server that owns the port: a POST with a JSON body, or a GET without one.
    /// Dropping this future closes the connection.
    async fn exchange(&self, path: &str, body: Option<String>) -> Result<(u16, String), Unreachable> {
        let host = if matches!(self.host.as_str(), "0.0.0.0" | "::") { "127.0.0.1" } else { &self.host };
        let stream = TcpStream::connect((host, self.port)).await.map_err(|_| Unreachable::Refused)?;
        let lost = |e: hyper::Error| Unreachable::Lost(e.to_string());
        let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream)).await.map_err(lost)?;
        let mut tasks = JoinSet::new();
        tasks.spawn(connection);
        let request = hyper::Request::builder()
            .method(if body.is_some() { "POST" } else { "GET" })
            .uri(path)
            .header("host", format!("{host}:{}", self.port))
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream")
            .header("mcp-protocol-version", "2025-06-18")
            .header("x-mcp-auth", self.token.as_deref().unwrap_or(""))
            .body(Full::new(Bytes::from(body.unwrap_or_default())))
            .map_err(|e| Unreachable::Lost(e.to_string()))?;
        let response = sender.send_request(request).await.map_err(lost)?;
        let status = response.status().as_u16();
        let bytes = response.into_body().collect().await.map_err(lost)?.to_bytes();
        Ok((status, String::from_utf8_lossy(&bytes).into_owned()))
    }

    /// `None` when the owner had already gone and this process now owns the port, so nothing was sent.
    async fn ask_owner(self: &Arc<Self>, path: &str, body: Option<String>) -> Option<Result<(u16, String), ToolError>> {
        let mut sent = self.exchange(path, body.clone()).await;
        if matches!(sent, Err(Unreachable::Refused)) {
            if self.claim_port().await {
                return None;
            }
            sent = self.exchange(path, body).await;
        }
        let port = self.port;
        Some(match sent {
            Ok(answer) => Ok(answer),
            Err(Unreachable::Refused) => plain(format!("Nothing accepts connections on port {port}, and this server could not take it over.")),
            Err(Unreachable::Lost(e)) => plain(format!("The MCP server that owns port {port} closed the connection ({e}). The call may have run; check before repeating it.")),
        })
    }

    /// Runs one MCP method in the server that owns the port. `None` when it had already gone and this
    /// process now owns the port, so nothing was sent and the caller should run the method itself.
    pub async fn forward(self: &Arc<Self>, method: &str, params: Value) -> Option<Result<Value, ToolError>> {
        let body = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params }).to_string();
        let text = match self.ask_owner("/mcp", Some(body)).await? {
            Ok((_, text)) => text,
            Err(error) => return Some(Err(error)),
        };
        let port = self.port;
        // The Node server answers with an event stream, this one with plain JSON.
        let json = text.lines().find_map(|line| line.strip_prefix("data:")).unwrap_or(&text);
        let mut reply = obj(serde_json::from_str(json.trim()).unwrap_or(Value::Null));
        Some(match (reply.remove("result"), reply.remove("error")) {
            (Some(result), _) => Ok(result),
            (None, Some(error)) if error.is_object() => Err(ToolError::Raw(error)),
            _ => plain(format!("The MCP server that owns port {port} refused the call: {}", tools::bounded(&text))),
        })
    }
}

/// A setting from the environment, or else from the .env file. An empty one counts as missing.
/// The file is read each time, so what the Studio panel saves works at once in every session.
pub fn env(name: &str) -> Option<String> {
    let given = |value: String| Some(value.trim().to_string()).filter(|v| !v.is_empty());
    std::env::var(name).ok().and_then(given).or_else(|| setup::env_file().remove(name).and_then(given))
}

#[tokio::main]
async fn main() {
    let flag = |name: &str| std::env::args().any(|a| a == name);
    if flag("--version") {
        return println!("{}", env!("CARGO_PKG_VERSION"));
    }
    if flag("--install-plugin") {
        let done = setup::install_plugin();
        eprintln!("[install-plugin] {}", done.as_ref().unwrap_or_else(|e| e));
        std::process::exit(done.is_err().into());
    }
    if let Some(code) = installer::run().await {
        std::process::exit(code);
    }
    processes::keep_stdio_private();
    let host = env("ROBLOX_STUDIO_HOST").unwrap_or_else(|| "127.0.0.1".into());
    if !["127.0.0.1", "localhost", "::1"].contains(&host.as_str()) {
        eprintln!("WARNING: ROBLOX_STUDIO_HOST={host} exposes the MCP bridge beyond this machine. Anyone who can reach the port and knows the auth token can control Roblox Studio.");
    }
    let (token, token_hint) = setup::auth_token();
    let app = Arc::new(App {
        bridge: Bridge::new(),
        host,
        port: env("ROBLOX_STUDIO_PORT").and_then(|p| p.parse().ok()).unwrap_or(58741),
        token,
        token_hint,
        origins: env("ROBLOX_STUDIO_ALLOWED_ORIGINS").map_or_else(Vec::new, |o| o.split(',').map(|o| o.trim().to_string()).filter(|o| !o.is_empty()).collect()),
        started: now_ms(),
        budget_ms: env("ROBLOX_STUDIO_MCP_RESPONSE_BUDGET_MS").and_then(|b| b.parse::<f64>().ok()).filter(|b| *b > 0.0).map_or(25_000, |b| (b as u64).clamp(1_000, 3_600_000)),
        install_plugin: flag("--auto-install-plugin"),
        owner: AtomicBool::new(false),
        binding: tokio::sync::Mutex::default(),
        jobs: Mutex::default(),
        uploads: generate::Uploads::default(),
        captures: capture::Captures::default(),
        launches: launches::Launches::default(),
        videos: video::Videos::default(),
    });
    if !app.claim_port().await {
        eprintln!("Port {} is in use: forwarding calls to the server that owns it", app.port);
    }
    let background = app.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(RETRY_BIND).await;
            if background.owns_port() {
                background.bridge.drop_stale_peers();
            } else {
                background.claim_port().await;
            }
        }
    });
    serve_stdio(app, Arc::new(mcp::Session::new(flag("--compact"), flag("--defer-tools")))).await;
}

/// Answers newline-delimited JSON-RPC until the client closes stdin.
async fn serve_stdio(app: Arc<App>, session: Arc<mcp::Session>) {
    let (out, mut lines) = mpsc::unbounded_channel::<String>();
    let writer = tokio::spawn(async move {
        let mut stdout = tokio::io::stdout();
        while let Some(line) = lines.recv().await {
            if stdout.write_all(format!("{line}\n").as_bytes()).await.is_err() || stdout.flush().await.is_err() {
                break;
            }
        }
    });
    let running: Arc<Mutex<HashMap<String, AbortHandle>>> = Arc::default();
    // Bytes, because text that is not valid UTF-8 must not end the server.
    let mut input = BufReader::new(tokio::io::stdin()).split(b'\n');
    while let Ok(Some(line)) = input.next_segment().await {
        if line.trim_ascii().is_empty() {
            continue;
        }
        let message: Value = match parse(&line) {
            Ok(message) => message,
            Err(error) => {
                let _ = out.send(json!({ "jsonrpc": "2.0", "id": null, "error": { "code": -32700, "message": format!("Parse error: {error}") } }).to_string());
                continue;
            }
        };
        if message["method"] == "notifications/cancelled" {
            // A cancelled call gets no reply. Tools that write to Studio still finish.
            if let Some(task) = running.lock().unwrap().remove(&message["params"]["requestId"].to_string()) {
                task.abort();
            }
            continue;
        }
        let key = message["id"].to_string();
        let (app, session, out, finished, id) = (app.clone(), session.clone(), out.clone(), running.clone(), key.clone());
        // Held until the task is listed, so a quick task cannot finish before that.
        let mut list = running.lock().unwrap();
        let task = tokio::spawn(async move {
            let reply = mcp::handle(&app, &session, message, |line| drop(out.send(line))).await;
            finished.lock().unwrap().remove(&id);
            if let Some(reply) = reply {
                let _ = out.send(reply);
            }
        });
        list.insert(key, task.abort_handle());
    }
    // Give replies that are already queued a moment to leave, then stop.
    drop(out);
    let _ = tokio::time::timeout(Duration::from_millis(200), writer).await;
    std::process::exit(0);
}
