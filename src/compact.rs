//! Short text replies for --compact. Anything that is not exactly a known successful reply stays as JSON,
//! so a new field, warning or partial failure is never dropped.

use crate::bridge::Obj;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fmt::Write;

pub const TOOLS: [&str; 7] = [
    "get_project_structure", "search_objects", "grep_scripts", "get_script_source", "execute_luau", "eval_server_runtime", "eval_client_runtime",
];

pub fn project(tool: &str, value: &Value) -> Option<String> {
    let data = value.as_object()?;
    match tool {
        "get_project_structure" if data.get("type").is_some() => overview(data),
        "get_project_structure" => {
            let mut lines = vec![];
            tree(data, "", 0, &mut lines)?;
            Some(lines.join("\n"))
        }
        "search_objects" => search(data),
        "grep_scripts" => grep(data),
        "get_script_source" => source(data),
        "execute_luau" => {
            exact(data, "success:t message:s output:e returnValue:s", "")?;
            (data["message"] == "Code executed successfully").then(|| text(data, "returnValue")).filter(|v| !v.is_empty())
        }
        "eval_server_runtime" | "eval_client_runtime" => {
            exact(data, "ok:t bridge:s output:e result:s", "")?;
            (data["bridge"] == "ok").then(|| text(data, "result")).filter(|v| !v.is_empty())
        }
        _ => None,
    }
}

/// Succeeds only when every required field is present, every field is listed, and every type matches.
/// Types: s string, n number, b boolean, a array, l array of strings, t literal true, e empty array, * any.
fn exact(data: &Obj, required: &str, optional: &str) -> Option<()> {
    let is = |value: &Value, kind: &str| match kind {
        "s" => value.is_string(),
        "n" => value.is_number(),
        "b" => value.is_boolean(),
        "a" => value.is_array(),
        "l" => value.as_array().is_some_and(|a| a.iter().all(Value::is_string)),
        "t" => *value == true,
        "e" => value.as_array().is_some_and(Vec::is_empty),
        _ => true,
    };
    let (required, optional) = (split(required), split(optional));
    let ok = required.iter().all(|(key, _)| data.contains_key(*key))
        && data.iter().all(|(key, value)| required.iter().chain(&optional).any(|(k, kind)| k == key && is(value, kind)));
    ok.then_some(())
}
fn split(list: &str) -> Vec<(&str, &str)> {
    list.split_whitespace().filter_map(|field| field.split_once(':')).collect()
}

fn text(data: &Obj, key: &str) -> String {
    data.get(key).and_then(Value::as_str).unwrap_or("").into()
}
fn number(data: &Obj, key: &str) -> f64 {
    data.get(key).and_then(Value::as_f64).unwrap_or(0.0)
}
fn rows<'a>(data: &'a Obj, key: &str) -> impl Iterator<Item = &'a Value> {
    data.get(key).and_then(Value::as_array).into_iter().flatten()
}

fn label(path: &str, entry: &Obj) -> String {
    let class = text(entry, "className");
    let mut out = format!("{path} {class}");
    // A renamed service is addressed by class, not by its display name.
    if let Some(name) = entry.get("name").filter(|name| **name != class.as_str() && path == format!("game.{class}")) {
        let _ = write!(out, " {name}");
    }
    if entry.get("ambiguous") == Some(&json!(true)) {
        out.push_str(" [ambiguous]");
    }
    if entry.get("enabled") == Some(&json!(false)) {
        out.push_str(" [disabled]");
    }
    out
}

fn overview(data: &Obj) -> Option<String> {
    exact(data, "type:s timestamp:n note:s services:a", "")?;
    if data["type"] != "service_overview" || data["note"] != "Use path parameter to explore specific locations (e.g., 'game.ServerScriptService')" {
        return None;
    }
    let mut lines = vec![];
    for service in rows(data, "services") {
        let service = service.as_object()?;
        exact(service, "path:s name:s className:s childCount:n hasChildren:b", "ambiguous:b")?;
        lines.push(format!("{} ({})", label(&text(service, "path"), service), number(service, "childCount")));
    }
    Some(if lines.is_empty() { "No services.".into() } else { lines.join("\n") })
}

fn tree(node: &Obj, parent: &str, depth: usize, lines: &mut Vec<String>) -> Option<()> {
    exact(
        node,
        "path:s name:s className:s",
        "ambiguous:b children:a childCount:n hasMore:b childSummary:a note:s hasSource:b scriptType:s enabled:b visible:b guiType:s text:s requestedPath:s maxDepth:n scriptsOnly:b timestamp:n",
    )?;
    if let Some(note) = node.get("note") {
        let known = ["Max depth reached - use this path to explore further", "Use specific path to explore these objects"];
        known.contains(&note.as_str()?).then_some(())?;
    }
    let indent = "  ".repeat(depth);
    let mut summary = vec![];
    for class in rows(node, "childSummary") {
        let class = class.as_object()?;
        exact(class, "className:s count:n examples:l", "")?;
        summary.push(format!("{} {}", number(class, "count"), text(class, "className")));
    }
    let path = text(node, "path");
    let more = node["className"] == "MoreIndicator";
    if more {
        lines.push(indent + &text(node, "name"));
    } else {
        // Cut at the plugin's own separator, because names may contain dots.
        let suffix = path.strip_prefix(parent).filter(|s| s.starts_with(['.', '['])).unwrap_or(&path);
        let mut line = indent + &label(suffix, node);
        if node.get("hasMore") == Some(&json!(true)) && number(node, "childCount") != 0.0 {
            let _ = write!(line, " +{} children", number(node, "childCount"));
        }
        if node.get("visible") == Some(&json!(false)) {
            line.push_str(" [hidden]");
        }
        if let Some(shown) = node.get("text") {
            let _ = write!(line, " {shown}");
        }
        if node.contains_key("childSummary") {
            let _ = write!(line, " ({})", summary.join(", "));
        }
        lines.push(line);
    }
    for child in rows(node, "children") {
        let before = lines.len();
        tree(child.as_object()?, &path, depth + 1, lines)?;
        if more {
            // Checked like any other node, but a "more" marker prints only itself.
            lines.truncate(before);
        }
    }
    Some(())
}

fn search(data: &Obj) -> Option<String> {
    exact(data, "results:a count:n truncated:b maxResults:n path:s query:s searchType:s", "className:s propertyName:s")?;
    let mut lines = vec![];
    for hit in rows(data, "results") {
        let hit = hit.as_object()?;
        exact(hit, "path:s name:s className:s", "ambiguous:b")?;
        lines.push(label(&text(hit, "path"), hit));
    }
    if data["truncated"] == true {
        lines.push(format!("Truncated at {}. Narrow path or raise maxResults.", number(data, "count")));
    }
    Some(if lines.is_empty() { "No matches.".into() } else { lines.join("\n") })
}

fn grep(data: &Obj) -> Option<String> {
    exact(data, "pattern:s totalMatches:* scriptsSearched:n scriptsMatched:n truncated:b options:* results:a", "")?;
    let options = data["options"].as_object()?;
    exact(options, "filesOnly:b caseSensitive:b usePattern:b contextLines:n maxResults:n maxResultsPerScript:n", "")?;
    let total = match &data["totalMatches"] {
        Value::String(total) => total.clone(),
        total => total.as_f64()?.to_string(),
    };
    let mut head = format!("{total} {} in {}/{} scripts", if data["totalMatches"].as_f64() == Some(1.0) { "hit" } else { "hits" }, number(data, "scriptsMatched"), number(data, "scriptsSearched"));
    if data["truncated"] == true {
        head.push_str(" [truncated]");
    }
    let cap = number(options, "maxResultsPerScript");
    if cap != 0.0 {
        let _ = write!(head, " [limit {cap}/script]");
    }
    let mut lines = vec![head];
    for file in rows(data, "results") {
        let file = file.as_object()?;
        exact(file, "instancePath:s name:s className:s matches:a", "enabled:b ambiguous:b")?;
        lines.push(label(&text(file, "instancePath"), file));
        // Overlapping context must not print a line twice. The original keeps first-seen order; hits arrive in line order.
        let mut seen: Vec<(i64, String)> = vec![];
        let mut at: BTreeMap<i64, usize> = BTreeMap::new();
        let mut put = |line: i64, row: String, replace: bool| match at.get(&line) {
            Some(index) if replace => seen[*index].1 = row,
            Some(_) => {}
            None => {
                at.insert(line, seen.len());
                seen.push((line, row));
            }
        };
        for hit in rows(file, "matches") {
            let hit = hit.as_object()?;
            exact(hit, "line:n column:n text:s before:l after:l", "")?;
            let line = number(hit, "line") as i64;
            let before = rows(hit, "before").count() as i64;
            for (i, row) in rows(hit, "before").enumerate() {
                let n = line - before + i as i64;
                put(n, format!("{n}- {}", row.as_str()?), false);
            }
            put(line, format!("{line}:{} {}", number(hit, "column"), text(hit, "text")), true);
            for (i, row) in rows(hit, "after").enumerate() {
                let n = line + i as i64 + 1;
                put(n, format!("{n}- {}", row.as_str()?), true);
            }
        }
        lines.extend(seen.into_iter().map(|(_, row)| row));
    }
    Some(lines.join("\n"))
}

fn source(data: &Obj) -> Option<String> {
    exact(data, "path:s className:s lineCount:n source:s", "revision:s enabled:b truncated:b startLine:n endLine:n note:s")?;
    let mut out = format!("{} {} lines", label(&text(data, "path"), data), number(data, "lineCount"));
    let revision = text(data, "revision");
    if !revision.is_empty() {
        let _ = write!(out, " revision={revision}");
    }
    if data.contains_key("startLine") {
        let _ = write!(out, " ({}-{})", number(data, "startLine"), number(data, "endLine"));
    }
    if data.get("truncated") == Some(&json!(true)) {
        out.push_str(" [truncated]");
    }
    let note = text(data, "note");
    if !note.is_empty() {
        let _ = write!(out, "\n{note}");
    }
    // The plugin numbers lines as "N: "; one space less per line is all this saves.
    for line in data["source"].as_str()?.split('\n') {
        out.push('\n');
        match line.split_once(": ") {
            Some((n, rest)) if !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) => {
                let _ = write!(out, "{n}:{rest}");
            }
            _ => out.push_str(line),
        }
    }
    Some(out)
}
