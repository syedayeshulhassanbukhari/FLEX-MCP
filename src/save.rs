//! save_place: saves the open place the way Ctrl+S in Studio does. Plugins cannot do that, so the key goes to Studio's window,
//! which needs neither the focus nor a visible window. It never publishes: only File > Publish does.

use crate::App;
use crate::bridge::{Obj, plain};
use crate::capture::Studio;
use crate::tools::{Reply, done, one_role, text};
use crate::window::{self, Saved};
use serde_json::json;
use std::sync::Arc;

pub async fn save_place(app: &Arc<App>, args: &Obj) -> Reply {
    let edit = one_role(&app.bridge, "edit", text(args, "instance_id"))?;
    if app.bridge.peers().iter().any(|p| p.instance == edit.instance && p.role != "edit") {
        return plain("Studio cannot save during a playtest. Stop the playtest, then save.");
    }
    let studio = Studio { app, instance: &edit.instance, role: "edit" };
    let _turn = app.captures.turn(&edit.instance).await;
    let on_roblox = edit.place_id.as_f64().is_some_and(|id| id > 0.0);
    match window::save(studio.place_name(), on_roblox).await {
        Ok(Saved::File { path, bytes }) => done(json!({ "success": true, "saved": true, "file": path, "bytes": bytes })),
        Ok(Saved::Asked) => done(json!({ "success": true, "saved": null, "placeId": edit.place_id, "message": "Studio was told to save this place to Roblox, without publishing. Studio does not report the result; manage_instance action=list_place_versions shows the new version." })),
        Err(error) => plain(format!("The place was not saved: {error}")),
    }
}
