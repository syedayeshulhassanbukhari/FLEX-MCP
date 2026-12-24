//! How a tool that must run in its caller's own session reaches Studio: through the bridge here, or through
//! the server that owns the port. Such tools use the caller's API key and files, which never leave its process.

use crate::App;
use crate::bridge::{Bridge, Obj, ToolError, obj, plain};
use serde_json::{Value, json};
use std::sync::Arc;

pub struct Ask<'a> {
    pub endpoint: &'a str,
    pub data: &'a Value,
    pub timeout_ms: u64,
    pub operation_id: Option<&'a str>,
    /// What identifies a retry when its data differs from the first attempt.
    pub identity: Option<&'a Value>,
}

impl App {
    async fn owner_json(self: &Arc<Self>, path: &str, body: Option<String>) -> Option<Result<(u16, Obj), ToolError>> {
        Some(match self.ask_owner(path, body).await? {
            Ok((status, text)) => match serde_json::from_str(&text) {
                Ok(Value::Object(body)) => Ok((status, body)),
                _ => plain(format!("The MCP server that owns port {} refused the call: {}", self.port, crate::tools::bounded(&text))),
            },
            Err(error) => Err(error),
        })
    }

    /// The connected Studios. When another process owns the port this is a copy of what it knows now.
    pub async fn studios(self: &Arc<Self>) -> Result<Arc<Bridge>, ToolError> {
        if !self.owns_port()
            && let Some(reply) = self.owner_json("/topology", None).await
        {
            let (status, topology) = reply?;
            return match status {
                200 => Ok(Bridge::copy_of(&topology)),
                _ => plain(format!("The MCP server that owns port {} refused the call: {}", self.port, crate::tools::shown(topology.get("message"), "no reason given"))),
            };
        }
        Ok(self.bridge.clone())
    }

    async fn through_owner(self: &Arc<Self>, ask: &Ask<'_>, peer: &str, submit: bool) -> Option<Result<Arc<Value>, ToolError>> {
        if self.owns_port() {
            return None;
        }
        let mut body = obj(json!({ "endpoint": ask.endpoint, "data": ask.data, "targetPeerId": peer, "timeoutMs": ask.timeout_ms, "submit": submit }));
        body.extend(ask.operation_id.map(|id| ("operationId".into(), json!(id))));
        body.extend(ask.identity.map(|identity| ("identity".into(), identity.clone())));
        Some(match self.owner_json("/proxy", Some(Value::Object(body).to_string())).await? {
            Ok((200, mut reply)) => Ok(Arc::new(reply.remove("response").unwrap_or(Value::Null))),
            Ok((_, mut reply)) => Err(match (reply.remove("error"), reply.remove("code"), reply.remove("details")) {
                (Some(Value::String(message)), Some(Value::String(code)), details) => ToolError::Request { code, message, details: obj(details.unwrap_or(Value::Null)) },
                (Some(Value::String(message)), ..) => ToolError::Plain(message),
                (error, ..) => ToolError::Raw(error.unwrap_or(Value::Null)),
            }),
            Err(error) => Err(error),
        })
    }

    pub async fn ask_studio(self: &Arc<Self>, ask: Ask<'_>, peer: &str) -> Result<Arc<Value>, ToolError> {
        match self.through_owner(&ask, peer, false).await {
            Some(reply) => reply,
            None => self.bridge.request(ask.endpoint, ask.data, peer, ask.timeout_ms, ask.operation_id, ask.identity, false).await,
        }
    }

    /// Hands a request over without waiting for Studio, and returns its status.
    pub async fn submit_to_studio(self: &Arc<Self>, ask: Ask<'_>, peer: &str) -> Result<Value, ToolError> {
        match self.through_owner(&ask, peer, true).await {
            Some(reply) => reply.map(Arc::unwrap_or_clone),
            None => {
                let id = self.bridge.submit(ask.endpoint, ask.data, peer, ask.timeout_ms, ask.operation_id, ask.identity)?;
                Ok(self.bridge.status(&id).unwrap_or(Value::Null))
            }
        }
    }

    pub async fn studio_status(self: &Arc<Self>, id: &str, wait_ms: u64) -> Result<Option<Value>, ToolError> {
        if !self.owns_port()
            && let Some(reply) = self.owner_json(&format!("/request-status?requestId={}&waitMs={wait_ms}", crate::web::encode(id)), None).await
        {
            return Ok(reply?.1.remove("status").filter(|status| !status.is_null()));
        }
        Ok(self.bridge.wait_status(id, wait_ms).await)
    }
}
