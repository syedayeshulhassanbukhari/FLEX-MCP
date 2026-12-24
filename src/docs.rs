//! get_roblox_docs and the robloxdocs:// resources: engine reference pages as markdown.

use crate::bridge::{Obj, ToolError, now_ms, plain};
use crate::tools::{Outcome, Reply, text};
use regex_lite::Regex;
use serde_json::json;
use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

const CATEGORIES: [&str; 5] = ["classes", "enums", "datatypes", "libraries", "globals"];
const BASE: &str = "https://create.roblox.com/docs/reference/engine";
const DAY_MS: u64 = 24 * 60 * 60 * 1000;
/// Longer pages are cut, so the caller can ask for one section instead.
const MAX_CHARS: usize = 50_000;

/// Fetched pages by URL. `None` is a page that does not exist, remembered for five minutes.
static CACHE: LazyLock<Mutex<HashMap<String, (u64, Option<String>)>>> = LazyLock::new(Mutex::default);

fn page_url(category: &str, name: &str) -> String {
    format!("{BASE}/{category}/{}.md", crate::web::encode(name))
}

/// `Ok(None)` when the page does not exist.
async fn fetch(url: &str, accept: &str) -> Result<Option<String>, String> {
    let cached = CACHE.lock().unwrap_or_else(|p| p.into_inner()).get(url).cloned();
    if let Some((at, page)) = cached
        && now_ms().saturating_sub(at) < if page.is_some() { DAY_MS } else { 5 * 60_000 }
    {
        return Ok(page);
    }
    let response = crate::web::client().get(url).header("accept", accept).timeout(Duration::from_secs(15)).send().await.map_err(|e| e.without_url().to_string())?;
    let page = match response.status().as_u16() {
        404 => None,
        200..300 => Some(response.text().await.map_err(|e| e.without_url().to_string())?),
        status => return Err(format!("HTTP {status}")),
    };
    let mut cache = CACHE.lock().unwrap_or_else(|p| p.into_inner());
    // shortcut: a full cache is emptied, evict one by one if sessions ever read this many pages
    if cache.len() >= 200 {
        cache.clear();
    }
    cache.insert(url.into(), (now_ms(), page.clone()));
    Ok(page)
}

fn plain_name(name: &str) -> String {
    name.chars().filter(char::is_ascii_alphanumeric).map(|c| c.to_ascii_lowercase()).collect()
}

fn edit_distance(a: &str, b: &str) -> usize {
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, x) in a.bytes().enumerate() {
        let mut diagonal = std::mem::replace(&mut row[0], i + 1);
        for (j, y) in b.bytes().enumerate() {
            let above = row[j + 1];
            row[j + 1] = (above + 1).min(row[j] + 1).min(diagonal + usize::from(x != y));
            diagonal = above;
        }
    }
    row[b.len()]
}

/// How well a page name answers one spelling of the request. An exact match scores 2.
fn similarity(wanted: &str, page: &str) -> f64 {
    if wanted == page {
        return 2.0;
    }
    let ratio = 1.0 - edit_distance(wanted, page) as f64 / wanted.len().max(page.len()).max(1) as f64;
    let prefix = if wanted.starts_with(page) || page.starts_with(wanted) { 0.15 } else { 0.0 };
    let contains = if wanted.contains(page) || page.contains(wanted) { 0.05 } else { 0.0 };
    ratio + prefix + contains
}

/// The five pages whose names are closest to a request that matched none.
async fn recommend(category: &str, name: &str) -> Result<String, String> {
    static ROUTE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"reference/engine/(classes|enums|datatypes|libraries|globals)/([A-Za-z0-9_]+)").unwrap());
    let index = fetch(BASE, "text/html").await?.ok_or("HTTP 404")?;
    let mut spellings = vec![plain_name(name)];
    spellings.extend(name.split(|c: char| "./:#".contains(c) || c.is_whitespace()).map(plain_name).filter(|part| part != "enum"));
    spellings.retain(|s| !s.is_empty());
    let mut pages: Vec<(f64, &str, &str)> = vec![];
    for route in ROUTE.captures_iter(&index) {
        let (_, [kind, page]) = route.extract();
        if pages.iter().any(|(_, k, p)| (*k, *p) == (kind, page)) {
            continue;
        }
        let best = spellings.iter().map(|s| similarity(s, &plain_name(page))).fold(f64::NEG_INFINITY, f64::max);
        pages.push((best + if kind == category { 0.08 } else { 0.0 }, kind, page));
    }
    if pages.is_empty() {
        return Err("Roblox docs index did not contain any engine reference pages".into());
    }
    pages.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.2.to_lowercase().cmp(&b.2.to_lowercase())));
    let lines = pages.iter().take(5).map(|(_, kind, page)| format!("\n- [{kind}/{page}]({}) — retry with `name=\"{page}\", doc_type=\"{kind}\"`", page_url(kind, page)));
    Ok(format!("# No exact Roblox documentation page found\n\nThe lookup `{category}/{name}` did not resolve. Recommended pages:\n{}", lines.collect::<String>()))
}

/// The title when the line is a `## ` heading.
fn heading(line: &str) -> Option<&str> {
    line.strip_prefix("##").filter(|rest| rest.starts_with(char::is_whitespace)).map(str::trim).filter(|title| !title.is_empty())
}
fn sections(page: &str) -> String {
    page.split('\n').filter_map(heading).collect::<Vec<_>>().join(", ")
}
/// One `## ` section, up to the next heading of the same or a higher level.
fn section<'a>(page: &'a str, wanted: &str) -> Option<&'a str> {
    let wanted = wanted.trim().to_lowercase();
    let (mut at, mut start) = (0, None);
    for line in page.split_inclusive('\n') {
        match start {
            None if heading(line).is_some_and(|title| title.to_lowercase() == wanted) => start = Some(at),
            Some(start) if line.starts_with("# ") || line.starts_with("## ") => return Some(page[start..at].trim_end()),
            _ => {}
        }
        at += line.len();
    }
    start.map(|start| page[start..].trim_end())
}

pub async fn read(category: &str, name: &str, wanted: Option<&str>) -> Result<String, String> {
    let page = fetch(&page_url(category, name), "text/markdown, text/plain").await.map_err(|e| format!("Failed to fetch Roblox docs for {category}/{name}: {e}"))?;
    let Some(page) = page else {
        return recommend(category, name).await.map_err(|_| {
            format!("No Roblox documentation found for {category}/{name}. Names are case-sensitive PascalCase (e.g. \"ProximityPrompt\", \"TweenService\"). Valid categories: {}.", CATEGORIES.join(", "))
        });
    };
    if let Some(wanted) = wanted.filter(|s| !s.is_empty()) {
        return section(&page, wanted).map(str::to_string).ok_or_else(|| {
            let all = sections(&page);
            format!("Section \"{wanted}\" not found in {category}/{name}. Available sections: {}", if all.is_empty() { "(none)" } else { &all })
        });
    }
    let length = page.encode_utf16().count();
    if length <= MAX_CHARS {
        return Ok(page);
    }
    let head: String = page.chars().take(MAX_CHARS).collect();
    Ok(format!("{head}\n\n---\n[Truncated at {MAX_CHARS} of {length} characters. Re-request with the \"section\" parameter to read one section in full. Available sections: {}]", sections(&page)))
}

pub async fn tool(args: &Obj) -> Reply {
    let Some(name) = text(args, "name").filter(|n| !n.is_empty()) else { return plain("get_roblox_docs requires a name (e.g. \"ProximityPrompt\")") };
    let category = text(args, "doc_type").unwrap_or("classes");
    if !CATEGORIES.contains(&category) {
        return plain(format!("Invalid doc_type \"{category}\". Valid categories: {}", CATEGORIES.join(", ")));
    }
    let page = read(category, name.trim(), text(args, "section")).await.map_err(ToolError::Plain)?;
    Ok(Outcome::Mcp(json!({ "content": [{ "type": "text", "text": page }] })))
}

/// Whether this address names a page of a known category.
pub fn is_page(uri: &str) -> bool {
    address(uri).is_some()
}

/// The page behind a robloxdocs:// address, whole. Fails with a JSON-RPC error code and message.
pub async fn resource(uri: &str) -> Result<String, (i32, String)> {
    let Some((category, name)) = address(uri) else { return Err((-32602, format!("Resource {uri} not found"))) };
    match fetch(&page_url(category, &name), "text/markdown, text/plain").await {
        Ok(Some(page)) => Ok(page),
        Ok(None) => Err((-32602, format!("Resource {uri} not found. Names are case-sensitive PascalCase; valid categories: {}.", CATEGORIES.join(", ")))),
        Err(error) => {
            eprintln!("[resource:{uri}] {error}");
            Err((-32603, format!("Failed to read {uri}.")))
        }
    }
}
/// The category and page name of a robloxdocs:// address.
fn address(uri: &str) -> Option<(&str, String)> {
    let (category, name) = uri.strip_prefix("robloxdocs://")?.split_once('/')?;
    (CATEGORIES.contains(&category) && !name.is_empty() && !name.contains('/')).then(|| (category, crate::web::decode(name)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_sections() {
        let page = "# Part\nintro\n## Properties\na\n### Size\nb\n\n## Methods\nc\n# Next\nd";
        assert_eq!(sections(page), "Properties, Methods");
        assert_eq!(section(page, " properties "), Some("## Properties\na\n### Size\nb"));
        assert_eq!(section(page, "Methods"), Some("## Methods\nc"));
        assert_eq!(section(page, "Size"), None);
    }

    #[test]
    fn scores_names() {
        assert_eq!(edit_distance("kitten", "sitting"), 3);
        assert_eq!(similarity("part", "part"), 2.0);
        assert!(similarity("tweenservce", "tweenservice") > similarity("tweenservce", "teamservice"));
        assert_eq!(address("robloxdocs://enums/Key%20Code"), Some(("enums", "Key Code".into())));
        assert_eq!(address("robloxdocs://nope/Part"), None);
    }
}
