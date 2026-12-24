//! get_roblox_skills: reads the skill documents that Roblox ships inside Studio's Assistant, and ponytail, which comes with this server.

use crate::bridge::{Obj, ToolError, obj, plain};
use crate::tools::{Reply, done, pick, text};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

const MAGIC: &[u8] = b"<roblox!\x89\xff\r\n\x1a\n";
/// Far above any real chunk; a damaged length must not reserve memory.
const MAX_CHUNK: usize = 256 * 1024 * 1024;
/// By DietrichGebert, MIT: assets/ponytail-LICENSE.txt
const PONYTAIL: &str = include_str!("../assets/ponytail.md");

/// Reads little-endian fields from the front of a slice.
struct Bytes<'a>(&'a [u8]);
impl<'a> Bytes<'a> {
    fn take(&mut self, length: usize) -> Result<&'a [u8], String> {
        let (head, rest) = self.0.split_at_checked(length).ok_or_else(|| format!("Invalid Assistant.rbxm: requested {length} bytes with {} remaining", self.0.len()))?;
        self.0 = rest;
        Ok(head)
    }
    fn number(&mut self) -> Result<usize, String> {
        let bytes = self.take(4)?;
        Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize)
    }
    fn string(&mut self) -> Result<String, String> {
        let length = self.number()?;
        self.take(length).map(|bytes| String::from_utf8_lossy(bytes).into_owned())
    }
}

fn unpack(packed: &[u8], length: usize) -> Result<Vec<u8>, String> {
    if length > MAX_CHUNK {
        return Err(format!("Invalid Assistant.rbxm: a chunk of {length} bytes"));
    }
    let bytes = if packed.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]) {
        let mut bytes = Vec::with_capacity(length);
        let decoder = ruzstd::decoding::StreamingDecoder::new(packed).map_err(|e| format!("Invalid Zstandard chunk: {e}"))?;
        decoder.take(length as u64 + 1).read_to_end(&mut bytes).map_err(|e| format!("Invalid Zstandard chunk: {e}"))?;
        bytes
    } else {
        lz4_flex::block::decompress(packed, length).map_err(|e| format!("Invalid LZ4 chunk: {e}"))?
    };
    if bytes.len() == length { Ok(bytes) } else { Err(format!("Invalid chunk: produced {} bytes, expected {length}", bytes.len())) }
}

/// The name and description at the top of a skill document.
fn front_matter(document: &str) -> Option<(String, String)> {
    let mut lines = document.lines();
    if lines.next()? != "---" {
        return None;
    }
    let (mut name, mut description, mut closed) = (String::new(), String::new(), false);
    for line in lines {
        if line == "---" {
            closed = true;
            break;
        }
        let Some((key, value)) = line.split_once(':') else { continue };
        let value = value.trim();
        let value = if value.starts_with('"') {
            serde_json::from_str(value).unwrap_or_else(|_| value.to_string())
        } else if let Some(quoted) = value.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')) {
            quoted.replace("''", "'")
        } else {
            value.to_string()
        };
        match key.trim().to_lowercase().as_str() {
            "name" => name = value.trim().into(),
            "description" => description = value.trim().into(),
            _ => {}
        }
    }
    (closed && !name.is_empty()).then_some((name, description))
}

fn entry(name: &str, source: &str, description: &str, document: &str, content: &str) -> Value {
    let hash: String = Sha256::digest(content).iter().map(|b| format!("{b:02x}")).collect();
    json!({
        "name": name, "sourceName": source, "description": description, "document": document, "hasCombinedDocument": document == "SKILL-combined",
        "content": content, "contentLength": content.len(), "contentSha256": hash,
    })
}
fn ponytail() -> Value {
    let (name, description) = front_matter(PONYTAIL).expect("the bundled skill has a name");
    entry(&name, &name, &description, "SKILL", PONYTAIL)
}

/// Only the names and values of StringValue objects matter; the rest of the model is skipped.
fn parse(model: &[u8]) -> Result<Vec<Value>, String> {
    if model.len() < 32 || !model.starts_with(MAGIC) {
        return Err("Invalid Assistant.rbxm: Roblox binary model header not found".into());
    }
    let mut file = Bytes(&model[32..]);
    let mut counts: BTreeMap<usize, usize> = BTreeMap::new();
    let mut strings: BTreeMap<(usize, bool), Vec<String>> = BTreeMap::new();
    loop {
        if file.0.is_empty() {
            return Err("Invalid Assistant.rbxm: END chunk not found".into());
        }
        let kind = file.take(4)?;
        let (packed, length) = (file.number()?, file.number()?);
        file.take(4)?;
        if kind == b"END\0" {
            break;
        }
        let content = if packed == 0 { file.take(length)?.to_vec() } else { unpack(file.take(packed)?, length)? };
        let mut chunk = Bytes(&content);
        if kind == b"INST" {
            let (class, name) = (chunk.number()?, chunk.string()?);
            chunk.take(1)?;
            if name == "StringValue" {
                counts.insert(class, chunk.number()?);
            }
        } else if kind == b"PROP" {
            let (class, name) = (chunk.number()?, chunk.string()?);
            let is_string = chunk.take(1)? == [1];
            if let Some(count) = counts.get(&class).filter(|_| is_string && (name == "Name" || name == "Value")) {
                strings.insert((class, name == "Name"), (0..*count).map(|_| chunk.string()).collect::<Result<_, _>>()?);
            }
        }
    }

    // The combined document replaces the plain one of the same skill.
    let mut skills: BTreeMap<String, Value> = BTreeMap::new();
    for class in counts.keys() {
        let (Some(names), Some(values)) = (strings.get(&(*class, true)), strings.get(&(*class, false))) else { continue };
        for (document, content) in names.iter().zip(values).filter(|(name, _)| *name == "SKILL" || *name == "SKILL-combined") {
            let Some((source, description)) = front_matter(content) else { continue };
            let combined = document == "SKILL-combined";
            let key = source.to_lowercase();
            if !combined && skills.get(&key).is_some_and(|s| s["hasCombinedDocument"] == true) {
                continue;
            }
            let name = if key.starts_with("rbx-") { source.clone() } else { format!("rbx-{source}") };
            skills.insert(key, entry(&name, &source, &description, document, content));
        }
    }
    let mut skills: Vec<Value> = skills.into_values().collect();
    skills.sort_by_key(|s| s["name"].as_str().unwrap_or("").to_lowercase());
    Ok(skills)
}

fn find_bundles(folder: &Path, depth: u32, found: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            if depth < 6 {
                find_bundles(&path, depth + 1, found);
            }
        } else if entry.file_name().eq_ignore_ascii_case("Assistant.rbxm") {
            found.push(path);
        }
    }
}

fn bundle_path() -> Result<PathBuf, String> {
    if let Some(path) = std::env::var_os("ROBLOX_STUDIO_ASSISTANT_BUNDLE").filter(|p| !p.is_empty()).map(PathBuf::from) {
        return if path.exists() { Ok(path) } else { Err(format!("ROBLOX_STUDIO_ASSISTANT_BUNDLE does not exist: {}", path.display())) };
    }
    let exe = crate::processes::newest_studio()?;
    let folder = exe.parent().unwrap_or(Path::new("."));
    let mut found = vec![];
    for root in ["BuiltInStandalonePlugins", "../Resources/BuiltInStandalonePlugins", "../../OTAPlugins"] {
        find_bundles(&folder.join(root), 0, &mut found);
    }
    let modified = |path: &PathBuf| path.metadata().and_then(|m| m.modified()).unwrap_or(SystemTime::UNIX_EPOCH);
    found.into_iter().max_by_key(modified).ok_or_else(|| {
        format!("Studio Assistant bundle not found for {}. Set ROBLOX_STUDIO_ASSISTANT_BUNDLE to the installed Assistant.rbxm path.", exe.display())
    })
}

type Loaded = (PathBuf, SystemTime, Arc<Vec<Value>>);

fn load() -> Result<(PathBuf, Arc<Vec<Value>>), String> {
    static CACHE: Mutex<Option<Loaded>> = Mutex::new(None);
    let path = bundle_path()?;
    let modified = path.metadata().and_then(|m| m.modified()).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut cache = CACHE.lock().unwrap_or_else(|p| p.into_inner());
    if let Some((_, _, skills)) = cache.as_ref().filter(|(p, m, _)| *p == path && *m == modified) {
        return Ok((path, skills.clone()));
    }
    let skills = Arc::new(parse(&std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?)?);
    if skills.is_empty() {
        return Err(format!("No built-in skill documents found in {}", path.display()));
    }
    *cache = Some((path.clone(), modified, skills.clone()));
    Ok((path, skills))
}

pub async fn tool(args: &Obj) -> Reply {
    let action = text(args, "action").unwrap_or("");
    if action != "list" && action != "get" {
        return plain("get_roblox_skills action must be \"list\" or \"get\"");
    }
    // Needs no Studio, unlike the others.
    if action == "get" && text(args, "name").is_some_and(|n| n.trim().eq_ignore_ascii_case("ponytail")) {
        return done(json!({ "action": action, "source": "bundled-with-server", "skill": ponytail() }));
    }
    let (path, skills) = tokio::task::spawn_blocking(load).await.map_err(|e| ToolError::Plain(e.to_string()))?.map_err(ToolError::Plain)?;
    let mut out = obj(json!({ "action": action, "source": "installed-studio-assistant" }));
    let version = path.components().filter_map(|c| c.as_os_str().to_str()).find(|part| part.strip_prefix("version-").is_some_and(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_alphanumeric())));
    out.extend(version.map(|v| ("studioVersion".to_string(), json!(v))));
    if action == "list" {
        let ponytail = ponytail();
        let rows = skills.iter().chain([&ponytail]).filter_map(Value::as_object).map(|s| pick(s, &["name", "sourceName", "description", "document", "hasCombinedDocument", "contentLength", "contentSha256"]));
        out.insert("count".into(), json!(skills.len() + 1));
        out.insert("skills".into(), Value::Array(rows.map(Value::Object).collect()));
        return done(out);
    }
    let Some(name) = text(args, "name").filter(|n| !n.trim().is_empty()) else { return plain("get_roblox_skills action=\"get\" requires a skill name from action=\"list\"") };
    let named = |s: &&Value, name: &str| ["name", "sourceName"].iter().any(|k| s[*k].as_str().is_some_and(|n| n.eq_ignore_ascii_case(name)));
    let Some(skill) = skills.iter().find(|s| named(s, name.trim())) else {
        let all: Vec<&str> = skills.iter().filter_map(|s| s["name"].as_str()).chain(["ponytail"]).collect();
        return plain(format!("Built-in Studio skill \"{name}\" was not found. Available skills: {}", all.join(", ")));
    };
    out.insert("skill".into(), skill.clone());
    done(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_model() {
        let string = |s: &str| [&(s.len() as u32).to_le_bytes()[..], s.as_bytes()].concat();
        let number = |n: u32| n.to_le_bytes().to_vec();
        let chunk = |kind: &[u8; 4], body: Vec<u8>, pack: bool| {
            let packed = if pack { lz4_flex::block::compress(&body) } else { vec![] };
            [&kind[..], &number(packed.len() as u32), &number(body.len() as u32), &[0; 4], if pack { &packed } else { &body }].concat()
        };
        let property = |name: &str, values: [&str; 2]| [number(7), string(name), vec![1], string(values[0]), string(values[1])].concat();
        let combined = "---\nname: \"build\"\ndescription: 'It''s big'\n---\nlong";
        let model = [
            MAGIC, &[0; 18],
            &chunk(b"INST", [number(7), string("StringValue"), vec![0], number(2), vec![0; 8]].concat(), false),
            &chunk(b"PROP", property("Name", ["SKILL-combined", "SKILL"]), true),
            &chunk(b"PROP", property("Value", [combined, "---\nname: build\n---\nshort"]), true),
            &chunk(b"END\0", vec![], false),
        ]
        .concat();
        let skills = parse(&model).unwrap();
        assert_eq!(skills.len(), 1);
        assert_eq!((&skills[0]["name"], &skills[0]["description"], &skills[0]["content"]), (&json!("rbx-build"), &json!("It's big"), &json!(combined)));
        assert!(ponytail()["description"].as_str().unwrap().starts_with("Lazy senior dev mode"));
        assert!(parse(&model[..model.len() - 16]).is_err() && parse(b"nope").is_err());
    }
}
