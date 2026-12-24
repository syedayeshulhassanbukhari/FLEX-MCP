//! The AI apps that can start this server: where each one keeps its settings, and adding, replacing or removing our entry
//! there. Everything else in those files stays as it is, comments included.

use jsonc_parser::ParseOptions;
use jsonc_parser::cst::{CstInputValue, CstObject, CstObjectProp, CstRootNode};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};
use toml_edit::{Array, DocumentMut, Item, Table, TableLike, value};

type Result<T> = std::result::Result<T, String>;

const NAME: &str = "robloxstudio";
const INSTALL_PLUGIN: &str = "--auto-install-plugin";
/// What an entry may keep when it is replaced.
const OPTIONS: [&str; 2] = ["--compact", "--defer-tools"];
/// The npm package that starts this same program.
const NPM: &str = "flex-roblox-mcp";

/// How an app writes its list of servers.
#[derive(Clone, Copy, PartialEq)]
enum Shape {
    /// JSON: a list with this name, and what an entry needs besides `command` and `args`.
    Json(&'static str, &'static [(&'static str, &'static str)]),
    /// JSON: `mcp`, or `mcp.servers` since version 2, where the command and its arguments are one list.
    OpenCode { nested: bool },
    /// TOML: `[mcp_servers.<name>]`
    Codex,
}
use Shape::{Codex, Json, OpenCode};
const SERVERS: Shape = Json("mcpServers", &[]);

pub struct App {
    pub id: &'static str,
    pub name: &'static str,
    pub file: PathBuf,
    pub found: bool,
    shape: Shape,
}

#[derive(Debug, PartialEq)]
pub enum State {
    NotSet,
    /// Starts FLEX. True when the entry is switched off in the app.
    Flex { off: bool },
    /// Still starts the server that FLEX replaces, or another copy of FLEX.
    Other,
}

fn on_path(program: &str) -> bool {
    let endings: &[&str] = if cfg!(windows) { &["exe", "cmd"] } else { &[""] };
    std::env::var_os("PATH").is_some_and(|path| std::env::split_paths(&path).any(|dir| endings.iter().any(|e| dir.join(program).with_extension(e).is_file())))
}

/// Every app we know, whether it is on this computer or not.
pub fn all() -> Vec<App> {
    let home = std::env::home_dir().unwrap_or_default();
    let folder = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    let roaming = if cfg!(windows) { folder("APPDATA").unwrap_or_else(|| home.join("AppData/Roaming")) } else if cfg!(target_os = "macos") { home.join("Library/Application Support") } else { home.join(".config") };
    let code = roaming.join("Code/User");
    // Found when `sign` exists; most apps make that folder when they first start.
    let app = |id, name, shape, file: PathBuf, sign: PathBuf| App { id, name, shape, found: file.exists() || sign.exists(), file };
    let with = |mut app: App, program: &str| {
        app.found |= on_path(program);
        app
    };

    let claude = folder("CLAUDE_CONFIG_DIR").unwrap_or_else(|| home.clone()).join(".claude.json");
    let codex = folder("CODEX_HOME").unwrap_or_else(|| home.join(".codex"));
    let gemini = home.join(".gemini");
    let antigravity = if gemini.join("config").exists() { gemini.join("config") } else { gemini.join("antigravity") };
    let opencode = home.join(".config/opencode");
    let commented = opencode.join("opencode.jsonc");
    let opencode_file = if commented.exists() { commented } else { opencode.join("opencode.json") };
    let zed = if cfg!(windows) { roaming.join("Zed") } else { home.join(".config/zed") };
    let mut apps = vec![
        with(app("claude-code", "Claude Code", Json("mcpServers", &[("type", "\"stdio\"")]), claude, home.join(".claude")), "claude"),
        app("claude-desktop", "Claude Desktop", SERVERS, roaming.join("Claude/claude_desktop_config.json"), roaming.join("Claude")),
        with(app("codex", "Codex", Codex, codex.join("config.toml"), codex), "codex"),
        app("cursor", "Cursor", SERVERS, home.join(".cursor/mcp.json"), home.join(".cursor")),
        app("vscode", "VS Code", Json("servers", &[("type", "\"stdio\"")]), code.join("mcp.json"), code.clone()),
        app("vscode-insiders", "VS Code Insiders", Json("servers", &[("type", "\"stdio\"")]), roaming.join("Code - Insiders/User/mcp.json"), roaming.join("Code - Insiders/User")),
        app("antigravity", "Antigravity", SERVERS, antigravity.join("mcp_config.json"), gemini.join("antigravity")),
        with(app("gemini", "Gemini CLI", SERVERS, gemini.join("settings.json"), gemini.join("settings.json")), "gemini"),
        app("windsurf", "Windsurf", SERVERS, home.join(".codeium/windsurf/mcp_config.json"), roaming.join("Windsurf")),
        app("devin", "Devin Desktop", SERVERS, roaming.join("devin/mcp_config.json"), roaming.join("devin")),
        with(app("copilot", "Copilot CLI", Json("mcpServers", &[("type", "\"local\""), ("tools", "[\"*\"]")]), home.join(".copilot/mcp-config.json"), home.join(".copilot")), "copilot"),
        with(app("opencode", "OpenCode", OpenCode { nested: false }, opencode_file, opencode), "opencode"),
        app("zed", "Zed", Json("context_servers", &[]), zed.join("settings.json"), zed),
        app("cline", "Cline", SERVERS, code.join("globalStorage/saoudrizwan.claude-dev/settings/cline_mcp_settings.json"), code.join("globalStorage/saoudrizwan.claude-dev")),
        app("roo", "Roo Code", SERVERS, code.join("globalStorage/rooveterinaryinc.roo-cline/settings/mcp_settings.json"), code.join("globalStorage/rooveterinaryinc.roo-cline")),
        app("kiro", "Kiro", SERVERS, home.join(".kiro/settings/mcp.json"), home.join(".kiro")),
        app("lmstudio", "LM Studio", SERVERS, home.join(".lmstudio/mcp.json"), home.join(".lmstudio")),
        with(app("qwen", "Qwen Code", SERVERS, home.join(".qwen/settings.json"), home.join(".qwen")), "qwen"),
        app("junie", "JetBrains Junie", SERVERS, home.join(".junie/mcp/mcp.json"), home.join(".junie")),
        app("amazonq", "Amazon Q", SERVERS, home.join(".aws/amazonq/mcp.json"), home.join(".aws/amazonq")),
        with(app("kimi", "Kimi CLI", SERVERS, home.join(".kimi/mcp.json"), home.join(".kimi")), "kimi"),
        with(app("augment", "Augment", SERVERS, home.join(".augment/settings.json"), home.join(".augment")), "auggie"),
    ];
    // The Microsoft Store version of Claude Desktop has its own copy of the Roaming folder, and does not read the real one.
    let packages = folder("LOCALAPPDATA").map(|local| local.join("Packages")).and_then(|dir| std::fs::read_dir(dir).ok());
    let store = packages.into_iter().flatten().flatten().filter(|p| p.file_name().to_string_lossy().starts_with("Claude_")).map(|p| p.path().join("LocalCache/Roaming/Claude"));
    for own in store.filter(|own| own.exists()) {
        apps.insert(2, app("claude-desktop", "Claude Desktop (Store version)", SERVERS, own.join("claude_desktop_config.json"), own));
    }
    // PathBuf::join keeps the slashes it is given; on Windows they would look odd next to backslashes.
    for app in &mut apps {
        app.file = app.file.components().collect();
    }
    apps
}

/// The words of a command and its arguments. `cmd /c "npx -y package"` counts as four.
fn words(entry: &Value) -> Vec<String> {
    let parts = [&entry["command"], &entry["args"]].into_iter().flat_map(|v| v.as_array().map_or_else(|| vec![v], |list| list.iter().collect()));
    parts.filter_map(Value::as_str).flat_map(|part| part.split([' ', '"'])).filter(|w| !w.is_empty()).map(|w| w.to_lowercase().replace('\\', "/")).collect()
}
/// Whether the command starts a version of this server: ours, or the npm packages it replaces. A folder of that name, given to some other server, does not count.
fn starts_it(entry: &Value) -> bool {
    let words = words(entry);
    let package = |word: &str| {
        let name = ["@chrrxs/", "@boshyxd/"].iter().find_map(|scope| word.strip_prefix(scope)).unwrap_or(word);
        (name.starts_with("robloxstudio-mcp") || name.starts_with(NPM)) && !name.contains('/')
    };
    let file = |word: &str| word.ends_with("/robloxstudio-mcp.exe") || word.contains("/robloxstudio-mcp/dist/") || word.contains("/robloxstudio-mcp-inspector/dist/");
    words.iter().any(|w| package(w) || file(w)) || words.first().is_some_and(|w| w.ends_with("/robloxstudio-mcp"))
}
fn is_flex(entry: &Value, exe: &str) -> bool {
    let command = entry["command"].as_array().map_or(&entry["command"], |list| list.first().unwrap_or(&Value::Null));
    let same = |a: &str| if cfg!(windows) { a.replace('/', "\\").eq_ignore_ascii_case(&exe.replace('/', "\\")) } else { a == exe };
    command.as_str().is_some_and(same) || words(entry).iter().any(|w| w.starts_with(NPM))
}
fn is_ours(name: &str, entry: &Value) -> bool {
    [NAME, "robloxstudio-mcp"].iter().any(|n| name.eq_ignore_ascii_case(n)) || starts_it(entry)
}
fn state<'a>(entries: impl Iterator<Item = (String, Value)> + 'a, exe: &str) -> State {
    let ours: Vec<Value> = entries.filter(|(name, entry)| is_ours(name, entry)).map(|(_, entry)| entry).collect();
    match ours.iter().find(|entry| !is_flex(entry, exe)) {
        Some(_) => State::Other,
        None if ours.is_empty() => State::NotSet,
        None => State::Flex { off: ours.iter().all(|e| e["disabled"] == true || e["enabled"] == false) },
    }
}
fn arguments(old: &Value) -> Vec<String> {
    let words = words(old);
    std::iter::once(INSTALL_PLUGIN).chain(OPTIONS.into_iter().filter(|o| words.iter().any(|w| w == o))).map(Into::into).collect()
}

fn text(value: &str) -> CstInputValue {
    CstInputValue::String(value.into())
}
fn texts(values: impl IntoIterator<Item = String>) -> CstInputValue {
    CstInputValue::Array(values.into_iter().map(CstInputValue::String).collect())
}
fn read(prop: &CstObjectProp) -> (String, Value) {
    (prop.decoded_name().unwrap_or_default(), prop.value().and_then(|v| v.to_serde_value()).unwrap_or(Value::Null))
}

impl Shape {
    /// The parts of an entry that say what to start.
    fn command(self, exe: &str, old: &Value) -> Vec<(&'static str, CstInputValue)> {
        match self {
            OpenCode { .. } => vec![("command", texts(std::iter::once(exe.into()).chain(arguments(old))))],
            _ => vec![("command", text(exe)), ("args", texts(arguments(old)))],
        }
    }
    fn entry(self, exe: &str) -> CstInputValue {
        let mut parts: Vec<(String, CstInputValue)> = match self {
            Json(_, extra) => extra.iter().map(|(name, json)| (name.to_string(), if json.starts_with('[') { texts(["*".into()]) } else { text(json.trim_matches('"')) })).collect(),
            _ => vec![("type".into(), text("local"))],
        };
        parts.extend(self.command(exe, &Value::Null).into_iter().map(|(name, value)| (name.into(), value)));
        if matches!(self, OpenCode { .. }) {
            parts.push(("enabled".into(), CstInputValue::Bool(true)));
        }
        CstInputValue::Object(parts)
    }
}

/// Where a settings file lists its servers. Claude Code has one more list per project, and those win over the main one.
struct Lists {
    main: Option<CstObject>,
    projects: Vec<CstObject>,
}
fn open(root: &CstRootNode, shape: Shape, create: bool) -> Result<Lists> {
    let odd = |what: &str| format!("\"{what}\" in it is not a list of servers");
    if root.value().is_none() {
        root.set_value(CstInputValue::Object(vec![]));
    }
    let top = root.object_value().ok_or("it does not start with {")?;
    let inside = |object: &CstObject, name: &str| match object.get(name) {
        Some(prop) => prop.object_value().map(Some).ok_or_else(|| odd(name)),
        None if create => Ok(Some(object.object_value_or_set(name))),
        None => Ok(None),
    };
    let main = match shape {
        Json(list, _) => inside(&top, list)?,
        OpenCode { nested } => match inside(&top, "mcp")? {
            // The file itself shows which version wrote it: an entry has a type, a list of servers has none.
            Some(mcp) if nested || mcp.object_value("servers").is_some_and(|s| s.get("type").is_none()) => inside(&mcp, "servers")?,
            mcp => mcp,
        },
        Codex => None,
    };
    let projects = top.object_value("projects").filter(|_| shape == Json("mcpServers", &[("type", "\"stdio\"")]));
    let projects = projects.iter().flat_map(CstObject::properties).filter_map(|p| p.object_value()?.object_value("mcpServers")).collect();
    Ok(Lists { main, projects })
}
fn parse(text: &str) -> Result<CstRootNode> {
    CstRootNode::parse(text, &ParseOptions::default()).map_err(|e| format!("it has a mistake in it ({e})"))
}
fn parse_toml(text: &str) -> Result<DocumentMut> {
    // The message goes on for several lines and quotes the file, which may hold keys.
    text.parse::<DocumentMut>().map_err(|e| format!("it has a mistake in it ({})", e.message()))
}
fn read_toml(entry: &Item) -> Value {
    let list = |key: &str| entry.get(key).and_then(Item::as_array).map(|a| a.iter().filter_map(|v| v.as_str()).map(Value::from).collect::<Value>());
    serde_json::json!({ "command": entry.get("command").and_then(Item::as_str), "args": list("args"), "enabled": entry.get("enabled").and_then(Item::as_bool) })
}

fn look(text: &str, shape: Shape, exe: &str) -> Result<State> {
    if shape == Codex {
        let file = parse_toml(text)?;
        let servers = file.get("mcp_servers").and_then(Item::as_table_like);
        return Ok(state(servers.into_iter().flat_map(TableLike::iter).map(|(name, entry)| (name.into(), read_toml(entry))), exe));
    }
    let lists = open(&parse(text)?, shape, false)?;
    let inner = |list: &CstObject| state(list.properties().iter().map(read), exe);
    // A project without an entry uses the main one, so only a leftover matters there.
    if lists.projects.iter().any(|list| inner(list) == State::Other) { Ok(State::Other) } else { Ok(lists.main.as_ref().map_or(State::NotSet, inner)) }
}

/// The settings with FLEX in them, or without it. What the old entry had besides its command stays: environment, permissions, its name.
fn change(old: &str, shape: Shape, exe: &str, remove: bool) -> Result<String> {
    if shape == Codex {
        return change_toml(old, exe, remove);
    }
    let root = parse(old)?;
    let lists = open(&root, shape, !remove)?;
    let settle = |list: &CstObject, add: bool| {
        let mut ours = list.properties().into_iter().filter(|p| {
            let (name, entry) = read(p);
            if remove { is_flex(&entry, exe) } else { is_ours(&name, &entry) }
        });
        if remove {
            return ours.for_each(CstObjectProp::remove);
        }
        match ours.next() {
            None if add => drop(list.append(NAME, shape.entry(exe))),
            None => {}
            Some(prop) => {
                let entry = read(&prop).1;
                match prop.object_value() {
                    Some(_) if is_flex(&entry, exe) => {}
                    // An entry for a web address has nothing worth keeping.
                    Some(object) if entry.get("command").is_some() => {
                        for (name, value) in shape.command(exe, &entry) {
                            match object.get(name) {
                                Some(part) => part.set_value(value),
                                None => drop(object.append(name, value)),
                            }
                        }
                    }
                    _ => prop.set_value(shape.entry(exe)),
                }
            }
        }
        ours.for_each(CstObjectProp::remove);
    };
    lists.projects.iter().for_each(|list| settle(list, false));
    lists.main.iter().for_each(|list| settle(list, true));
    Ok(root.to_string())
}
fn change_toml(old: &str, exe: &str, remove: bool) -> Result<String> {
    let mut file = parse_toml(old)?;
    if !remove && file.get("mcp_servers").is_none() {
        let mut list = Table::new();
        list.set_implicit(true);
        file.insert("mcp_servers", Item::Table(list));
    }
    let Some(list) = file.get_mut("mcp_servers") else { return Ok(old.into()) };
    let servers = list.as_table_like_mut().ok_or("\"mcp_servers\" in it is not a list of servers")?;
    let wanted = |name: &str, entry: &Value| if remove { is_flex(entry, exe) } else { is_ours(name, entry) };
    let mut ours: Vec<(String, Value)> = servers.iter().map(|(name, entry)| (name.to_string(), read_toml(entry))).filter(|(name, entry)| wanted(name, entry)).collect();
    if !remove {
        let (name, entry) = if ours.is_empty() { (NAME.into(), Value::Null) } else { ours.remove(0) };
        if !is_flex(&entry, exe) {
            if servers.get(&name).is_none_or(|e| e.get("command").is_none()) {
                servers.insert(&name, Item::Table(Table::new()));
            }
            let parts = servers.get_mut(&name).and_then(Item::as_table_like_mut).ok_or("its entry is not a table")?;
            parts.insert("command", value(exe));
            parts.insert("args", value(arguments(&entry).into_iter().collect::<Array>()));
        }
    }
    for (name, _) in ours {
        servers.remove(&name);
    }
    Ok(file.to_string())
}

/// Claude Code changes its file often while it runs, and holds this folder during each change.
struct Lock(PathBuf);
impl Lock {
    fn take(file: &Path) -> Result<Self> {
        let folder = PathBuf::from(format!("{}.lock", file.display()));
        for _ in 0..60 {
            match std::fs::create_dir(&folder) {
                Ok(()) => return Ok(Self(folder)),
                Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => return Err(format!("{}: {e}", folder.display())),
                Err(_) => {}
            }
            // Left behind by a Claude Code that crashed: a live one renews it all the time.
            let age = std::fs::metadata(&folder).and_then(|m| m.modified()).ok().and_then(|t| SystemTime::now().duration_since(t).ok());
            if age.is_some_and(|age| age > Duration::from_secs(15)) {
                let _ = std::fs::remove_dir(&folder);
            } else {
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        Err("Claude Code is changing it right now".into())
    }
}
impl Drop for Lock {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir(&self.0);
    }
}

fn load(file: &Path) -> Result<Option<String>> {
    match std::fs::read(file) {
        Ok(bytes) => String::from_utf8(bytes).map(Some).map_err(|_| "it is not saved as UTF-8 text".into()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

impl App {
    pub fn state(&self, exe: &Path) -> Result<State> {
        load(&self.file)?.map_or(Ok(State::NotSet), |old| look(old.trim_start_matches('\u{feff}'), self.shape, &exe.to_string_lossy()))
    }

    /// Adds FLEX, or removes it. Returns the backup, or `None` when nothing had to change or there was no file before.
    pub fn apply(&self, exe: &Path, remove: bool) -> Result<Option<PathBuf>> {
        let exe = exe.to_string_lossy();
        // Some of these files are links to another folder; the link must stay one.
        let file = if self.file.is_symlink() { std::fs::canonicalize(&self.file).map_err(|e| format!("it is a link that leads nowhere ({e})"))? } else { self.file.clone() };
        let folder = file.parent().unwrap_or(Path::new("."));
        if !remove {
            std::fs::create_dir_all(folder).map_err(|e| e.to_string())?;
        }
        let _lock = if self.id == "claude-code" && file.exists() { Some(Lock::take(&file)?) } else { None };
        let before = load(&file)?;
        let whole = before.as_deref().unwrap_or("");
        let old = whole.trim_start_matches('\u{feff}');
        let mark = &whole[..whole.len() - old.len()];
        let shape = match self.shape {
            OpenCode { .. } if !remove && !old.contains("\"mcp\"") => OpenCode { nested: opencode_2() },
            shape => shape,
        };
        if remove && before.is_none() || !remove && matches!(look(old, shape, &exe)?, State::Flex { .. }) {
            return Ok(None);
        }
        let new = change(old, shape, &exe, remove)?;
        if new == old {
            return Ok(None);
        }
        // Never write what we cannot read back as intended.
        match look(&new, shape, &exe)? {
            State::Flex { .. } if !remove => {}
            State::NotSet | State::Other if remove => {}
            _ => return Err("its layout is unusual".into()),
        }
        let backup = before.is_some().then(|| {
            (1..).map(|n| PathBuf::from(format!("{}.before-flex-{n}", file.display()))).find(|p| !p.exists()).expect("a free name")
        });
        if let Some(backup) = &backup {
            std::fs::copy(&file, backup).map_err(|e| format!("no backup could be made: {e}"))?;
        }
        let staged = folder.join(format!(".flex-{}.tmp", crate::bridge::random_hex(4)));
        let write = || {
            let failed = |e: std::io::Error| e.to_string();
            // The copy brings the file's permissions along.
            if before.is_some() {
                std::fs::copy(&file, &staged).map_err(failed)?;
            }
            std::fs::write(&staged, format!("{mark}{new}")).map_err(failed)?;
            if load(&file)? != before {
                return Err("another program changed it at the same moment. Run this again".into());
            }
            std::fs::rename(&staged, &file).map_err(failed)
        };
        write().inspect_err(|_| {
            for left in [Some(&staged), backup.as_ref()].into_iter().flatten() {
                let _ = std::fs::remove_file(left);
            }
        })?;
        Ok(backup)
    }

    /// What to paste by hand when the file cannot be changed.
    pub fn snippet(&self, exe: &Path) -> String {
        change("", self.shape, &exe.to_string_lossy(), false).unwrap_or_default()
    }
}

/// Only asked when its settings file does not show it.
fn opencode_2() -> bool {
    let mut command = if cfg!(windows) { std::process::Command::new("cmd") } else { std::process::Command::new("opencode") };
    if cfg!(windows) {
        command.args(["/d", "/c", "opencode"]);
    }
    command.arg("--version").stdin(std::process::Stdio::null()).output().is_ok_and(|out| out.stdout.trim_ascii().starts_with(b"2."))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const EXE: &str = "C:\\My Home\\.robloxstudio-mcp\\robloxstudio-mcp.exe";
    const CLAUDE: Shape = Json("mcpServers", &[("type", "\"stdio\"")]);
    fn add(old: &str, shape: Shape) -> String {
        let new = change(old, shape, EXE, false).unwrap();
        assert_eq!(look(&new, shape, EXE), Ok(State::Flex { off: false }), "{new}");
        assert_eq!(change(&new, shape, EXE, false).unwrap(), new, "a second run changes nothing");
        new
    }
    fn json_of(text: &str) -> Value {
        parse(text).unwrap().to_serde_value().unwrap()
    }

    #[test]
    fn knows_its_own_entries() {
        let entry = |command: &str, args: &[&str]| json!({ "command": command, "args": args });
        for (command, args) in [
            ("npx", &["-y", "@chrrxs/robloxstudio-mcp@latest", "--auto-install-plugin"][..]),
            ("cmd", &["/c", "npx", "-y", "@boshyxd/robloxstudio-mcp"]),
            ("cmd", &["/c", "npx -y robloxstudio-mcp-inspector@latest"]),
            ("node", &["C:\\x\\node_modules\\@chrrxs\\robloxstudio-mcp\\dist\\index.js"]),
            ("D:\\FLEX\\target\\release\\robloxstudio-mcp.exe", &[]),
            ("/home/me/.robloxstudio-mcp/robloxstudio-mcp", &[]),
            ("npx", &["-y", "flex-roblox-mcp"]),
        ] {
            assert!(starts_it(&entry(command, args)), "{command} {args:?}");
        }
        for (command, args) in [
            ("node", &["--env-file=C:\\Users\\me\\.robloxstudio-mcp\\.env", "board.js"][..]),
            ("npx", &["@modelcontextprotocol/server-filesystem", "D:\\repos\\robloxstudio-mcp"]),
            ("cmd.exe", &["/c", "%LOCALAPPDATA%\\Roblox\\mcp.bat"]),
        ] {
            assert!(!is_ours("Roblox_Studio", &entry(command, args)), "{command} {args:?}");
        }
        assert!(is_ours("RobloxStudio", &Value::Null) && !is_ours("roblox", &Value::Null));
    }

    #[test]
    fn adds_to_every_kind_of_file() {
        let args = json!(["--auto-install-plugin"]);
        assert_eq!(json_of(&add("", SERVERS)), json!({ "mcpServers": { NAME: { "command": EXE, "args": args } } }));
        assert_eq!(json_of(&add("{}", CLAUDE))["mcpServers"][NAME], json!({ "type": "stdio", "command": EXE, "args": args }));
        assert_eq!(json_of(&add("{\"mcpServers\": {}}", Json("mcpServers", &[("type", "\"local\""), ("tools", "[\"*\"]")])))["mcpServers"][NAME], json!({ "type": "local", "tools": ["*"], "command": EXE, "args": args }));
        let entry = json!({ "type": "local", "command": [EXE, "--auto-install-plugin"], "enabled": true });
        assert_eq!(json_of(&add("{ \"$schema\": \"x\" }", OpenCode { nested: false })), json!({ "$schema": "x", "mcp": { NAME: entry } }));
        assert_eq!(json_of(&add("{}", OpenCode { nested: true })), json!({ "mcp": { "servers": { NAME: entry } } }));
        assert_eq!(json_of(&add("{\"mcp\":{\"servers\":{}}}", OpenCode { nested: false })), json!({ "mcp": { "servers": { NAME: entry } } }));
        assert_eq!(add("", Codex), format!("[mcp_servers.robloxstudio]\ncommand = '{EXE}'\nargs = [\"--auto-install-plugin\"]\n"));
    }

    #[test]
    fn leaves_the_rest_alone() {
        let old = "// mine\r\n{\r\n\t\"servers\": {\r\n\t\t/* board */ \"board\": { \"url\": \"https://b\", },\r\n\t},\r\n\t\"inputs\": [1.50, \"\\u00e9\"], // end\r\n}\r\n";
        let new = add(old, Json("servers", &[("type", "\"stdio\"")]));
        for part in ["// mine\r\n{\r\n\t\"servers\": {\r\n\t\t/* board */ \"board\": { \"url\": \"https://b\", },\r\n\t\t\"robloxstudio\": {", "\"inputs\": [1.50, \"\\u00e9\"], // end\r\n}\r\n"] {
            assert!(new.contains(part), "{new}");
        }
        assert!(!new.replace("\r\n", "").contains('\n'));
        assert_eq!(json_of(&change(&new, Json("servers", &[]), EXE, true).unwrap()), json_of(old));

        let old = "model = \"x\" # mine\n\n[mcp_servers.board]\nurl = \"https://b\"\n\n[tui]\na = 1\n";
        let new = add(old, Codex);
        assert!(new.contains("model = \"x\" # mine") && new.contains("[mcp_servers.board]\nurl = \"https://b\"") && new.contains("[tui]\na = 1"));
        assert_eq!(change(&new, Codex, EXE, true).unwrap().replace('\n', ""), old.replace('\n', ""));
    }

    #[test]
    fn replaces_the_original() {
        let node = json!({ "command": "cmd", "args": ["/c", "npx", "@chrrxs/robloxstudio-mcp@latest", "--compact"], "env": { "A": "1" }, "alwaysAllow": ["x"] });
        let old = json!({ "mcpServers": { "a": { "command": "a" }, "robloxstudio-mcp": node, "RobloxStudio": { "url": "http://x" }, "Roblox_Studio": { "command": "mcp.bat" } }, "projects": { "D:/A": { "mcpServers": { "robloxstudio": node } }, "d:/a": { "mcpServers": {} } } });
        assert_eq!(look(&old.to_string(), CLAUDE, EXE), Ok(State::Other));
        let flex = json!({ "command": EXE, "args": ["--auto-install-plugin", "--compact"], "env": { "A": "1" }, "alwaysAllow": ["x"] });
        // The name stays: permissions that were given to its tools depend on it.
        let expected = json!({ "mcpServers": { "a": { "command": "a" }, "robloxstudio-mcp": flex, "Roblox_Studio": { "command": "mcp.bat" } }, "projects": { "D:/A": { "mcpServers": { "robloxstudio": flex } }, "d:/a": { "mcpServers": {} } } });
        assert_eq!(json_of(&add(&old.to_string(), CLAUDE)), expected);
        // Only one project still has it.
        let mut half = expected.clone();
        half["projects"]["D:/A"]["mcpServers"]["robloxstudio"] = node;
        assert_eq!(look(&half.to_string(), CLAUDE, EXE), Ok(State::Other));
        assert_eq!(json_of(&add(&half.to_string(), CLAUDE)), expected);
        assert_eq!(json_of(&add(&json!({ "mcpServers": { NAME: { "url": "http://x" } } }).to_string(), SERVERS))["mcpServers"][NAME], json!({ "command": EXE, "args": ["--auto-install-plugin"] }));

        let new = add("[mcp_servers.robloxstudio-mcp]\ncommand = \"npx\" # old\nargs = [\"@chrrxs/robloxstudio-mcp\", \"--defer-tools\"]\n[mcp_servers.robloxstudio-mcp.env]\nA = \"1\"\n[mcp_servers.robloxstudio]\nurl = \"x\"\n", Codex);
        assert!(new.contains("--defer-tools") && new.contains("A = \"1\"") && !new.contains("npx") && !new.contains("url"), "{new}");
        assert!(add("mcp_servers = { robloxstudio = { command = \"npx\", args = [] } }\n", Codex).starts_with("mcp_servers = {"));
    }

    #[test]
    fn reports_what_it_cannot_change() {
        for (text, shape) in [("{ \"mcpServers\": ", SERVERS), ("[]", SERVERS), ("{ \"mcpServers\": [] }", SERVERS), ("a = ", Codex), ("mcp_servers = 1", Codex)] {
            assert!(change(text, shape, EXE, false).is_err(), "{text}");
        }
        assert_eq!(look(&json!({ "mcpServers": { NAME: { "command": EXE, "disabled": true } } }).to_string(), SERVERS, EXE), Ok(State::Flex { off: true }));
        assert_eq!(look("{}", SERVERS, EXE), Ok(State::NotSet));
    }
}
