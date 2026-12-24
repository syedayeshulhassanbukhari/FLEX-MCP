//! The setup. A double-click on the program starts it; so do the flags --setup, --list, --remove and --check.
//! AI apps start the same program without a terminal, and then it is the server.

use crate::apps::{self, App, State};
use crate::{check, setup};
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

const EXAMPLE: &str = include_str!("../.env.example");
/// The licences of what is inside the program go wherever it goes.
const LICENSES: &str = concat!(include_str!("../LICENSE"), "\n\n", include_str!("../assets/libmp-LICENSES.txt"), "\n\n", include_str!("../assets/ponytail-LICENSE.txt"));
const HELP: &str = "FLEX MCP connects AI apps to Roblox Studio.

  --setup [apps]   install FLEX and add it to your AI apps, or only to the ones you name
  --yes            do not ask anything
  --list           show the AI apps on this PC and whether they use FLEX
  --check          check settings, keys, plugin and apps
  --remove [apps]  take FLEX out of your AI apps again
  --install-plugin only install the Studio plugin
  --version

Example: --setup cursor codex
Your AI app starts the server itself, with --auto-install-plugin (optional: --compact, --defer-tools).";

/// Does what the flags ask for and returns the exit code, or `None` when this start is the server's.
pub async fn run() -> Option<i32> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let flag = |name: &str| args.iter().any(|a| a == name);
    let terminal = std::io::stdin().is_terminal() && std::io::stdout().is_terminal();
    let clicked = args.is_empty() && terminal;
    let names: Vec<&str> = args.iter().filter(|a| !a.starts_with('-')).map(String::as_str).collect();
    let done = if flag("--help") || flag("-h") {
        println!("{HELP}");
        Ok(true)
    } else if flag("--list") {
        list();
        Ok(true)
    } else if flag("--check") {
        Ok(report().await)
    } else if flag("--remove") {
        remove(&names)
    } else if flag("--setup") || clicked {
        install(&names, terminal && !flag("--yes"))
    } else {
        return None;
    };
    let done = done.unwrap_or_else(|error| {
        println!("\n{error}");
        false
    });
    if clicked {
        // The window would close before anyone could read it.
        ask("\nPress Enter to close this window.");
    }
    Some(i32::from(!done))
}

fn ask(question: &str) -> String {
    print!("{question} ");
    let _ = std::io::stdout().flush();
    let mut answer = String::new();
    // Closed input counts as "no", never as Enter.
    if !std::io::stdin().read_line(&mut answer).is_ok_and(|read| read > 0) { "n".into() } else { answer.trim().to_lowercase() }
}

/// The apps with these names, or every app that is on this PC. "claude" means both Claude Code and Claude Desktop.
fn choose(names: &[&str]) -> Result<Vec<App>, String> {
    let fits = |app: &App, name: &str| app.id == name || app.id.strip_prefix(name).is_some_and(|rest| rest.starts_with('-'));
    let all = apps::all();
    if let Some(unknown) = names.iter().find(|name| !all.iter().any(|app| fits(app, &name.to_lowercase()))) {
        let mut ids: Vec<&str> = all.iter().map(|a| a.id).collect();
        ids.dedup();
        return Err(format!("There is no app named \"{unknown}\". Known names: {}", ids.join(", ")));
    }
    let named = |app: &App| names.iter().any(|name| fits(app, &name.to_lowercase()));
    // With the Store version, Claude Desktop is there twice, and only the one that is installed counts.
    let elsewhere: Vec<&str> = all.iter().filter(|a| a.found).map(|a| a.id).collect();
    let used: Vec<bool> = all.iter().map(|app| if names.is_empty() { app.found } else { named(app) && (app.found || !elsewhere.contains(&app.id)) }).collect();
    Ok(all.into_iter().zip(used).filter_map(|(app, used)| used.then_some(app)).collect())
}

fn describe(app: &App, exe: &Path) -> String {
    match app.state(exe) {
        Ok(State::Flex { off: false }) => "uses FLEX".into(),
        Ok(State::Flex { off: true }) => "has FLEX, switched off in the app".into(),
        Ok(State::Other) => "still starts the original server or another copy".into(),
        Ok(State::NotSet) => "not set up".into(),
        Err(e) => format!("its settings file cannot be used: {e}"),
    }
}

fn list() {
    let exe = setup::installed();
    let (found, other): (Vec<App>, Vec<App>) = apps::all().into_iter().partition(|a| a.found);
    println!("On this PC:");
    for app in &found {
        println!("  {:<16} {:<32} {}", app.id, app.name, describe(app, &exe));
    }
    println!("\nNot found, but known: {}", other.iter().map(|a| a.id).collect::<Vec<_>>().join(", "));
    println!("Any other app: command {}, argument --auto-install-plugin", exe.display());
}

async fn report() -> bool {
    println!("Checking your setup...\n");
    let checks = check::run(None).await;
    for c in &checks {
        let mark = match c.state {
            "bad" => "[FIX] ",
            "warn" => "[LOOK]",
            "ok" => "[ OK ]",
            _ => "[    ]",
        };
        println!("{mark} {}: {}", c.title, c.text);
        if !c.fix.is_empty() {
            println!("       -> {}", c.fix.replace('\n', "\n          "));
        }
    }
    let count = |state: &str| checks.iter().filter(|c| c.state == state).count();
    println!("\n{}", if count("bad") + count("warn") == 0 { "Everything is fine.".into() } else { format!("{} to fix, {} to look at.", count("bad"), count("warn")) });
    count("bad") == 0
}

/// Copies this program to its own folder. Windows does not overwrite a running program, but it can be renamed.
fn install_program() -> Result<(PathBuf, &'static str), String> {
    let (from, to) = (std::env::current_exe().map_err(|e| e.to_string())?, setup::installed());
    let fail = |e: std::io::Error| format!("The program could not be copied to {}: {e}", to.display());
    let folder = to.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(folder).map_err(fail)?;
    let same = |a: &Path, b: &Path| std::fs::canonicalize(a).ok().zip(std::fs::canonicalize(b).ok()).is_some_and(|(a, b)| a == b);
    if same(&from, &to) || std::fs::read(&from).ok().zip(std::fs::read(&to).ok()).is_some_and(|(a, b)| a == b) {
        return Ok((to, "up to date"));
    }
    let staged = to.with_extension("new");
    std::fs::copy(&from, &staged).map_err(fail)?;
    // Copies that are still running cannot be deleted; the next setup gets them.
    for old in std::fs::read_dir(folder).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "old")) {
        let _ = std::fs::remove_file(old);
    }
    let before = to.exists();
    if before {
        std::fs::rename(&to, folder.join(format!("robloxstudio-mcp.{}.old", crate::bridge::random_hex(4)))).map_err(fail)?;
    }
    std::fs::rename(&staged, &to).map_err(fail)?;
    Ok((to, if before { "updated" } else { "installed" }))
}

fn install(names: &[&str], asks: bool) -> Result<bool, String> {
    println!("FLEX MCP {} setup\n", env!("CARGO_PKG_VERSION"));
    let mut chosen = choose(names)?;
    let exe = setup::installed();
    if chosen.is_empty() {
        println!("No AI app was found on this PC. FLEX is installed anyway; run this again after you installed one.");
    } else if asks && names.is_empty() {
        println!("AI apps on this PC:");
        for (index, app) in chosen.iter().enumerate() {
            println!("  {:>2}  {:<32} {}", index + 1, app.name, describe(app, &exe));
        }
        let answer = ask("\nPress Enter to add FLEX to all of them, or type the numbers you want, like 1 3.\nType n to stop.\n>");
        if !answer.is_empty() {
            let picked: Option<Vec<usize>> = answer.split([' ', ',']).filter(|n| !n.is_empty()).map(|n| n.parse().ok().filter(|n| (1..=chosen.len()).contains(n))).collect();
            let picked = picked.filter(|p| !p.is_empty()).ok_or("Stopped. Nothing was changed.")?;
            let mut index = 0;
            chosen.retain(|_| {
                index += 1;
                picked.contains(&index)
            });
        }
        println!();
    }

    let (exe, done) = install_program()?;
    println!("Program    {done}: {}", exe.display());
    let _ = std::fs::write(exe.with_file_name("LICENSES.txt"), LICENSES);
    let settings = setup::env_path();
    if settings.exists() {
        println!("Settings   kept: {}", settings.display());
    } else {
        let written = settings.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| std::fs::write(&settings, EXAMPLE));
        println!("Settings   {}: {}", written.map_or_else(|e| format!("could not be created ({e})"), |()| "created".into()), settings.display());
    }
    let plugin = setup::install_plugin();
    println!("Plugin     {}", plugin.as_ref().unwrap_or_else(|e| e));

    println!("\nAI apps");
    let mut failed = false;
    let mut changed = vec![];
    for app in &chosen {
        let before = app.state(&exe);
        match app.apply(&exe, false) {
            Ok(None) if matches!(before, Ok(State::Flex { .. })) => println!("  {:<32} already uses FLEX", app.name),
            Ok(backup) => {
                println!("  {:<32} {}: {}", app.name, if before == Ok(State::Other) { "switched to FLEX" } else { "FLEX added" }, app.file.display());
                if let Some(backup) = backup {
                    println!("  {:<32} backup: {}", "", backup.display());
                }
                changed.push(app.name);
            }
            Err(e) => {
                failed = true;
                println!("  {:<32} NOT changed: {e}.\n    Add this yourself to {}:\n{}\n", app.name, app.file.display(), app.snippet(&exe));
            }
        }
    }
    if asks && cfg!(windows) && !has_ffmpeg() && ask("\nFFmpeg is missing. Only recording video needs it. Install it now with winget? [y/N]").starts_with('y') {
        let done = Command::new("winget").args(["install", "--id", "Gyan.FFmpeg", "--exact", "--source", "winget"]).status();
        println!("{}", if done.is_ok_and(|s| s.success()) { "FFmpeg is installed." } else { "FFmpeg was not installed. You can do it later: winget install Gyan.FFmpeg" });
    }
    println!("\nNow restart Roblox Studio{}.", if changed.is_empty() { String::new() } else { format!(" and {}", changed.join(", ")) });
    println!("Keys: in Studio, Plugins > FLEX MCP > Keys. Check my setup is on the Home page there.");
    Ok(!failed && plugin.is_ok())
}

fn has_ffmpeg() -> bool {
    Command::new(crate::video::program()).arg("-version").stdin(std::process::Stdio::null()).output().is_ok()
}

fn remove(names: &[&str]) -> Result<bool, String> {
    let exe = setup::installed();
    let mut fine = true;
    for app in choose(names)? {
        match app.apply(&exe, true) {
            Ok(None) => {}
            Ok(Some(backup)) => println!("{}: FLEX removed. Backup: {}", app.name, backup.display()),
            Err(e) => {
                fine = false;
                println!("{}: NOT changed: {e}. Remove it yourself from {}", app.name, app.file.display());
            }
        }
    }
    if names.is_empty() {
        if let Ok((file, Some(true))) = setup::plugin_state() {
            fine &= std::fs::remove_file(&file).inspect_err(|e| println!("{} could not be deleted: {e}", file.display())).is_ok();
        }
        println!("\nFLEX is no longer in your AI apps, and its Studio plugin is gone. Your settings and keys are still in\n{}\nDelete that folder too if you do not need them.", exe.parent().unwrap_or(&exe).display());
    }
    Ok(fine)
}
