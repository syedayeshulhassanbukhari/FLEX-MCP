//! The settings file, the shared auth token and the bundled Studio plugin.

use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const PLUGIN: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/MCPPlugin.rbxmx"));

/// Only this one place: a .env in the current folder could belong to a downloaded project and name programs to run.
pub fn env_path() -> PathBuf {
    let home = || std::env::home_dir().unwrap_or_default().join(".robloxstudio-mcp").join(".env");
    std::env::var_os("ROBLOX_STUDIO_ENV_FILE").map_or_else(home, PathBuf::from)
}
/// Where the setup puts this program, and where the AI apps start it.
pub fn installed() -> PathBuf {
    std::env::home_dir().unwrap_or_default().join(".robloxstudio-mcp").join(format!("robloxstudio-mcp{}", std::env::consts::EXE_SUFFIX))
}
pub fn env_file() -> HashMap<String, String> {
    let path = env_path();
    match std::fs::read_to_string(&path) {
        Ok(text) => settings(&text),
        Err(error) => {
            if error.kind() != std::io::ErrorKind::NotFound {
                eprintln!("[settings] Cannot read {}: {error}", path.display());
            }
            HashMap::new()
        }
    }
}
/// Lines of NAME=value. A value may stand in quotes; without them " #" starts a comment.
pub fn settings(text: &str) -> HashMap<String, String> {
    let setting = |line: &str| {
        let line = line.trim();
        let (name, value) = line.strip_prefix("export ").unwrap_or(line).split_once('=').filter(|_| !line.starts_with('#'))?;
        let value = value.trim();
        let quoted = ['"', '\''].iter().find_map(|q| value.strip_prefix(*q)?.split_once(*q)).map(|(inner, _)| inner);
        let plain = || value.split_once(" #").map_or(value, |(value, _)| value).trim_end();
        Some((name.trim().to_string(), quoted.unwrap_or_else(plain).to_string()))
    };
    text.trim_start_matches('\u{feff}').lines().filter_map(setting).collect()
}

/// Writes settings into the file and leaves everything else in it as it is. An empty value removes the setting.
pub fn save(changes: &[(String, String)]) -> Result<(), String> {
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
    let _guard = ONE_AT_A_TIME.lock().unwrap_or_else(|p| p.into_inner());
    let path = env_path();
    let fail = |e: std::io::Error| format!("Cannot save {}: {e}", path.display());
    let old = std::fs::read_to_string(&path).or_else(|e| if e.kind() == std::io::ErrorKind::NotFound { Ok(String::new()) } else { Err(fail(e)) })?;
    let folder = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(folder).map_err(fail)?;
    // Renamed into place, so a crash cannot leave half a file behind.
    let staged = folder.join(format!(".env.{}.tmp", crate::bridge::random_hex(4)));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let written = options.open(&staged).and_then(|mut file| file.write_all(changed(&old, changes).as_bytes())).and_then(|()| std::fs::rename(&staged, &path));
    written.map_err(|e| {
        let _ = std::fs::remove_file(&staged);
        fail(e)
    })
}
/// A setting keeps its line; a new one goes below its commented-out example, or else to the end.
fn changed(old: &str, changes: &[(String, String)]) -> String {
    let mut lines: Vec<String> = old.lines().map(Into::into).collect();
    for (name, value) in changes {
        let sets = |line: &str| settings(line).contains_key(name);
        let example = || lines.iter().position(|l| sets(l.trim_start().trim_start_matches('#'))).map(|at| at + 1);
        let at = lines.iter().position(|l| sets(l)).or_else(example).unwrap_or(lines.len());
        lines.retain(|l| !sets(l));
        if !value.is_empty() {
            lines.insert(at, format!("{name}=\"{value}\""));
        }
    }
    lines.iter().map(|line| format!("{line}\n")).collect()
}

/// The token every session on this machine shares, and a hint that says where it comes from.
pub fn auth_token() -> (Option<String>, String) {
    if crate::env("ROBLOX_STUDIO_NO_AUTH").is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true")) {
        eprintln!("WARNING: ROBLOX_STUDIO_NO_AUTH is set - tool endpoints accept unauthenticated requests.");
        return (None, String::new());
    }
    if let Some(token) = crate::env("ROBLOX_STUDIO_AUTH_TOKEN") {
        return (Some(token), "The token comes from ROBLOX_STUDIO_AUTH_TOKEN.".into());
    }
    let shared = std::env::home_dir().ok_or_else(|| std::io::Error::other("no home folder")).and_then(|home| {
        let file = home.join(".robloxstudio-mcp").join("auth-token");
        Ok((shared_token(&file)?, file))
    });
    match shared {
        Ok((token, file)) => (Some(token), format!("The token is in {}.", file.display())),
        Err(error) => {
            // Still protected, but other sessions cannot authenticate to this one.
            eprintln!("[auth] Could not read or create the auth token file ({error}). Using a token only this process knows; set ROBLOX_STUDIO_AUTH_TOKEN to share one.");
            (Some(crate::bridge::random_hex(32)), "The token file could not be read; set ROBLOX_STUDIO_AUTH_TOKEN.".into())
        }
    }
}

fn shared_token(file: &Path) -> std::io::Result<String> {
    if !file.exists() {
        let folder = file.parent().expect("the token file has a folder");
        std::fs::create_dir_all(folder)?;
        // Published with a hard link: it appears complete, and never replaces a token another process made first.
        let staged = folder.join(format!("auth-token.{}.tmp", crate::bridge::random_hex(8)));
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        writeln!(options.open(&staged)?, "{}", crate::bridge::random_hex(32))?;
        let linked = std::fs::hard_link(&staged, file);
        let _ = std::fs::remove_file(&staged);
        linked.or_else(|e| if file.exists() { Ok(()) } else { Err(e) })?;
    }
    let token = std::fs::read_to_string(file)?.trim().to_string();
    if token.is_empty() { Err(std::io::Error::other("the auth token file is empty")) } else { Ok(token) }
}

fn plugins_folder() -> Result<PathBuf, String> {
    if let Some(folder) = crate::env("MCP_PLUGINS_DIR") {
        return Ok(folder.into());
    }
    if cfg!(windows) {
        return crate::env("LOCALAPPDATA").map(|d| Path::new(&d).join("Roblox").join("Plugins")).ok_or_else(|| "LOCALAPPDATA is not set; set MCP_PLUGINS_DIR".into());
    }
    std::env::home_dir().map(|h| h.join("Documents/Roblox/Plugins")).ok_or_else(|| "no home folder; set MCP_PLUGINS_DIR".into())
}

fn plugin_file() -> Result<PathBuf, String> {
    Ok(plugins_folder()?.join("MCPPlugin.rbxmx"))
}
/// Where the plugin is, and whether it is the one of this server. `None` when there is none.
pub fn plugin_state() -> Result<(PathBuf, Option<bool>), String> {
    let file = plugin_file()?;
    let same = std::fs::read(&file).ok().map(|installed| installed == PLUGIN);
    Ok((file, same))
}

/// Installs the plugin that matches this server, and removes the inspector edition, which would conflict with it. Returns what to tell the user.
pub fn install_plugin() -> Result<String, String> {
    let file = plugin_file()?;
    let folder = file.parent().unwrap_or(Path::new("."));
    let fail = |e: std::io::Error| format!("{}: {e}", file.display());
    let other = folder.join("MCPInspectorPlugin.rbxmx");
    if other.exists() {
        std::fs::remove_file(&other).map_err(fail)?;
        eprintln!("[install-plugin] Removed {}", other.display());
    }
    if std::fs::read(&file).is_ok_and(|installed| installed == PLUGIN) {
        return Ok(format!("{} is up to date", file.display()));
    }
    std::fs::create_dir_all(folder).map_err(fail)?;
    // Renamed into place, so Studio never loads half a file.
    let staged = folder.join(format!("MCPPlugin.{}.tmp", crate::bridge::random_hex(4)));
    std::fs::write(&staged, PLUGIN).and_then(|()| std::fs::rename(&staged, &file)).map_err(|e| {
        let _ = std::fs::remove_file(&staged);
        fail(e)
    })?;
    Ok(format!("Installed {}. Restart Studio to load it.", file.display()))
}

#[cfg(test)]
mod tests {
    #[test]
    fn reads_settings() {
        let file = "\u{feff}# keys\r\nA=1\r\n export B = two words # note\nC=\"x # y\" # z\nD='C:\\dir\\a.exe'\n#E=5\nF=\nG=a=b#c\nnonsense\n";
        let mut found: Vec<_> = super::settings(file).into_iter().collect();
        found.sort();
        let expected = [("A", "1"), ("B", "two words"), ("C", "x # y"), ("D", "C:\\dir\\a.exe"), ("F", ""), ("G", "a=b#c")];
        assert_eq!(found, expected.map(|(name, value)| (name.to_string(), value.to_string())));
    }

    #[test]
    fn changes_settings() {
        let change = |old: &str, name: &str, value: &str| super::changed(old, &[(name.into(), value.into())]);
        assert_eq!(change("# keys\r\n#A=\r\nB=1\r\n", "A", "x # y"), "# keys\n#A=\nA=\"x # y\"\nB=1\n");
        assert_eq!(change("A=1\n# note\nexport A = 2\nB=3", "A", "4"), "A=\"4\"\n# note\nB=3\n");
        assert_eq!(change("A=1\nAB=2\n#A=3\n", "A", ""), "AB=2\n#A=3\n");
        assert_eq!(change("", "A", "it's"), "A=\"it's\"\n");
        assert_eq!(super::settings(&change("", "A", "it's # 1"))["A"], "it's # 1");
    }
}
