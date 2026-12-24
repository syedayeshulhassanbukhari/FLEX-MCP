//! Studio's own processes: finding the windows of a playtest and ending them safely.

use crate::bridge::{Peer, now_ms};
use crate::tools::iso_time;
use regex_lite::Regex;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::LazyLock;
use std::time::{Duration, SystemTime};

const CLOSE_TIMEOUT_MS: u64 = 10_000;
/// Studio's cross-process locks around refreshing and storing the shared sign-in, in the order it takes them.
/// A Studio ended while it holds them can sign every Studio on this computer out, so a stop takes them first.
const SIGN_IN_LOCKS: [&str; 2] = ["www.roblox.com-RefreshingAccessTokenMutex-Studio", "www.roblox.com-oauth2RefreshToken-Studio"];
const MAX_LOCK_WAIT_MS: u64 = 30_000;

#[derive(Clone, Debug, Default)]
pub struct Process {
    pub id: u32,
    pub parent: u32,
    pub command: String,
    /// Creation time as a Windows FILETIME. With the id it names exactly one process.
    pub started: u64,
    pub title: String,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Exact {
    pub id: u32,
    pub started: u64,
}

pub enum Listing {
    Windows(Vec<Exact>),
    Unavailable(String),
    Failed(String),
}

fn opens_test(command: &str) -> bool {
    static TASK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(?i)(?:^|\s)--?task\s+"?Start(Server|Client)\b"#).unwrap());
    TASK.is_match(command)
}

/// The place file a Studio command line opens, in one spelling.
fn place_file(command: &str) -> Option<String> {
    static ARGUMENT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(?i)(?:^|\s)--?local(?:Place|Project)File\s+(?:"([^"]+)"|(\S+))"#).unwrap());
    // Roblox's launcher passes the place inside quoted JSON: "{\"localplacefile\":\"C:\\\\...\"}".
    static INTENT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(?i)\\*"localplacefile\\*"\s*:\s*\\*"(.+?)\\*""#).unwrap());
    static SLASHES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\\/]+").unwrap());
    let found = ARGUMENT.captures(command).and_then(|c| c.get(1).or(c.get(2))).or_else(|| INTENT.captures(command)?.get(1))?;
    let path = SLASHES.replace_all(found.as_str(), "/").trim_start_matches('/').to_lowercase();
    Some(path).filter(|p| !p.is_empty())
}

/// Every test window of `edit`: its descendants through other test windows, plus windows whose parent has
/// gone and that opened the same place, when no other edit window has that place open.
fn test_windows_of(edit: &Process, all: &[Process]) -> Vec<Exact> {
    enum Owner { Edit, Other, Gone }
    let owner = |window: &Process| {
        let mut current = window;
        // Studio's own chain is edit, server, client.
        for _ in 0..8 {
            // Windows reuses ids: a "parent" created after its child is another process.
            let Some(parent) = all.iter().find(|p| p.id == current.parent && p.started <= current.started) else { return Owner::Gone };
            if parent.id == edit.id {
                return Owner::Edit;
            }
            if !opens_test(&parent.command) {
                return Owner::Other;
            }
            current = parent;
        }
        Owner::Other
    };
    let tests: Vec<(&Process, Owner)> = all.iter().filter(|p| p.id != edit.id && opens_test(&p.command)).map(|p| (p, owner(p))).collect();
    let mut files: Vec<String> = tests.iter().filter(|(_, o)| matches!(o, Owner::Edit)).map(|(p, _)| *p).chain([edit]).filter_map(|p| place_file(&p.command)).collect();
    for other in all.iter().filter(|p| p.id != edit.id && !opens_test(&p.command)) {
        files.retain(|f| Some(f) != place_file(&other.command).as_ref());
    }
    tests
        .into_iter()
        .filter(|(p, owner)| match owner {
            Owner::Edit => true,
            Owner::Other => false,
            Owner::Gone => place_file(&p.command).is_some_and(|f| files.contains(&f)),
        })
        .map(|(p, _)| Exact { id: p.id, started: p.started })
        .collect()
}

/// Only a window title names the edit window: a single local Studio could belong to a plugin on another computer.
fn edit_window<'a>(peer: &Peer, all: &'a [Process]) -> Result<&'a Process, String> {
    let names = [peer.data_model_name.trim(), peer.place_name.trim()];
    let named = |p: &&Process| {
        let title = p.title.trim();
        names.iter().any(|name| !name.is_empty() && title.strip_prefix(name).is_some_and(|rest| rest.starts_with(" - ") || rest.starts_with(" (")))
    };
    let mut found = all.iter().filter(|p| !opens_test(&p.command)).filter(named);
    match (found.next(), found.next()) {
        (Some(process), None) => Ok(process),
        (Some(_), Some(_)) => Err(format!("Multiple Studio processes matched connected instance \"{}\".", peer.instance)),
        (None, _) => Err(format!("Could not find the edit Studio process for connected instance \"{}\".", peer.instance)),
    }
}

fn tracks_test_windows() -> bool {
    !crate::env("ROBLOX_STUDIO_TEST_WINDOW_CLEANUP").is_some_and(|v| ["0", "off", "false"].contains(&v.to_lowercase().as_str()))
}

/// The edit window by its launch record, when a server on this computer started it.
fn launched_window<'a>(peer: &Peer, all: &'a [Process]) -> Option<Result<&'a Process, String>> {
    let recorded = crate::launches::edit_process(&peer.instance)?;
    Some(recorded.and_then(|exact| all.iter().find(|p| p.id == exact.id && p.started == exact.started).ok_or("The managed edit Studio process is not running.")).map_err(String::from))
}

/// The server and client windows of the edit Studio behind `peer`, whether or not their plugins connected.
pub fn test_windows(peer: &Peer) -> Listing {
    if !tracks_test_windows() {
        return Listing::Unavailable("Test window tracking is turned off (ROBLOX_STUDIO_TEST_WINDOW_CLEANUP).".into());
    }
    if !cfg!(windows) {
        return Listing::Unavailable("Test windows are tracked by process only on Windows.".into());
    }
    match os::studio_processes() {
        Err(error) => Listing::Failed(format!("Could not list Studio processes: {error}")),
        Ok(all) => match launched_window(peer, &all).unwrap_or_else(|| edit_window(peer, &all)) {
            Ok(edit) => Listing::Windows(test_windows_of(edit, &all)),
            Err(reason) => Listing::Unavailable(reason),
        },
    }
}

/// Whether this process is Roblox Studio, by the name of its program.
#[cfg(windows)]
pub fn is_studio(id: u32) -> bool {
    os::program(id).is_some_and(|path| path.rsplit('\\').next().is_some_and(|name| name.eq_ignore_ascii_case("RobloxStudioBeta.exe")))
}

/// The newest installed Studio, whether or not its update finished.
pub fn newest_studio() -> Result<PathBuf, String> {
    if let Some(exe) = crate::env("ROBLOX_STUDIO_EXE") {
        return Ok(exe.into());
    }
    let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|_| cfg!(windows)) else {
        return Err("Roblox Studio is found automatically only on Windows. Set ROBLOX_STUDIO_EXE.".into());
    };
    let root = PathBuf::from(local).join("Roblox").join("Versions");
    let folders = std::fs::read_dir(&root).map_err(|_| format!("Roblox Studio Versions folder not found: {}. Set ROBLOX_STUDIO_EXE.", root.display()))?;
    folders
        .flatten()
        .filter(|f| f.file_name().to_string_lossy().starts_with("version-"))
        .map(|f| f.path().join("RobloxStudioBeta.exe"))
        .filter_map(|exe| Some((size_and_time(&exe)?.1, exe)))
        .max()
        .map(|(_, exe)| exe)
        .ok_or_else(|| format!("RobloxStudioBeta.exe not found under {}. Set ROBLOX_STUDIO_EXE.", root.display()))
}

fn size_and_time(path: &Path) -> Option<(u64, SystemTime)> {
    path.metadata().ok().filter(|m| m.is_file()).and_then(|m| Some((m.len(), m.modified().ok()?)))
}

/// The Studio to start. An unfinished update is refused, because starting an older version resumes that update.
pub fn studio_exe() -> Result<PathBuf, String> {
    let exe = newest_studio()?;
    if crate::env("ROBLOX_STUDIO_EXE").is_some() { Ok(exe) } else { finished(exe) }
}

fn finished(exe: PathBuf) -> Result<PathBuf, String> {
    let folder = exe.parent().unwrap_or(Path::new("."));
    let settings = size_and_time(&folder.join("AppSettings.xml")).filter(|(size, _)| *size > 0);
    // The installer leaves an empty marker behind at times, and writes AppSettings.xml last. The program itself keeps an older date.
    let stale = |marker: &Path| matches!((size_and_time(marker), settings), (Some((0, at)), Some((_, settings))) if at < settings);
    // Matched on the whole name: the marker is often called just ".crdownload", which has no extension.
    let unfinished: Vec<String> = std::fs::read_dir(folder).into_iter().flatten().flatten()
        .filter(|f| f.file_name().to_string_lossy().to_lowercase().ends_with(".crdownload") && !stale(&f.path()))
        .map(|f| f.file_name().to_string_lossy().into_owned())
        .collect();
    if unfinished.is_empty() && settings.is_some() {
        return Ok(exe);
    }
    let reason = if unfinished.is_empty() {
        "AppSettings.xml is missing, empty, or not a regular file".into()
    } else {
        format!("an unfinished download is present ({}; non-empty or newer than AppSettings.xml)", unfinished[..unfinished.len().min(3)].join(", "))
    };
    Err(format!(
        "Roblox Studio installation/update is incomplete at {}: {reason}. Complete the installation/update or reinstall Roblox Studio under the owning Windows account before launching. If this installation is known to work, pass studio_executable to manage_instance launch, or set ROBLOX_STUDIO_EXE for the MCP server that owns the Studio port.",
        folder.display()
    ))
}

/// Waits, for a limited time, until the Studio started at `started` is not in the middle of signing in.
/// Reads only event names and times from Studio's log.
async fn let_sign_in_settle(started: u64) {
    let Some(logs) = std::env::var_os("LOCALAPPDATA").map(|dir| std::path::Path::new(&dir).join("Roblox").join("logs")) else { return };
    let begun = (started / 10_000).saturating_sub(11_644_473_600_000);
    // Log names carry the session's start: 0.7_20261224T010203Z_Studio_ABCD_last.log
    let stamp = |ms: u64| iso_time(ms)[..19].replace(['-', ':'], "");
    let (from, to) = (stamp(begun.saturating_sub(2_000)), stamp(begun + 30_000));
    let deadline = now_ms() + 15_000;
    loop {
        let (mut signing_in, mut ended) = (false, None::<String>);
        for entry in std::fs::read_dir(&logs).into_iter().flatten().flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let Some((time, _)) = name.split_once('_').and_then(|(_, rest)| rest.split_once("Z_Studio_")).filter(|_| name.ends_with("_last.log")) else { continue };
            if time < from.as_str() || time > to.as_str() {
                continue;
            }
            let mut head = vec![];
            // Studio signs in within its first seconds, so the start of the log is enough.
            let _ = std::fs::File::open(entry.path()).and_then(|f| std::io::Read::read_to_end(&mut std::io::Read::take(f, 1024 * 1024), &mut head));
            let mut open = false;
            for line in String::from_utf8_lossy(&head).lines() {
                if line.contains("[FLog::StudioKeyEvents] login (") && line.contains(") [start]") {
                    open = true;
                } else if line.contains("[FLog::StudioKeyEvents] login [end][") {
                    open = false;
                    ended = ended.max(line.get(..24).map(str::to_string));
                }
            }
            signing_in |= open;
        }
        let undecided = ended.is_none() && now_ms().saturating_sub(begun) < 5_000;
        if !signing_in && !undecided {
            // Studio stores the new sign-in shortly after it reports the end.
            if ended.is_some_and(|at| at > iso_time(now_ms().saturating_sub(1_500))) {
                tokio::time::sleep(Duration::from_millis(1_500)).await;
            }
            return;
        }
        if now_ms() >= deadline {
            return eprintln!("[studio] Studio was still signing in after 15 s; closing requires the sign-in locks.");
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

pub struct Closed {
    pub closed: usize,
    pub remaining: usize,
    pub error: Option<String>,
}

/// Ends exactly these processes. Returns the ones that still run at the deadline, and what went wrong.
async fn end(targets: &[Exact]) -> (Vec<Exact>, Result<(), String>) {
    for target in targets {
        let_sign_in_settle(target.started).await;
    }
    let deadline = now_ms() + CLOSE_TIMEOUT_MS;
    let owned = targets.to_vec();
    let stop = tokio::task::spawn_blocking(move || os::stop(&owned, &SIGN_IN_LOCKS, (CLOSE_TIMEOUT_MS / 2).min(MAX_LOCK_WAIT_MS)));
    let stopped = match tokio::time::timeout(Duration::from_millis(CLOSE_TIMEOUT_MS), stop).await {
        Ok(Ok(result)) => result,
        Ok(Err(error)) => Err(error.to_string()),
        Err(_) => Err(format!("Timed out ending Studio process {}; its state is unknown.", targets.first().map_or(0, |t| t.id))),
    };
    loop {
        let left: Vec<Exact> = targets.iter().filter(|t| os::is_running(**t)).copied().collect();
        if left.is_empty() || now_ms() >= deadline || stopped.is_err() {
            return (left, stopped);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Ends these test windows and checks that they are gone.
pub async fn close(targets: &[Exact]) -> Closed {
    let (left, stopped) = end(targets).await;
    let error = (!left.is_empty()).then(|| match &stopped {
        Err(error) => format!("Could not close test windows: {error}"),
        Ok(()) => format!("Timed out closing test windows {}.", left.iter().map(|t| t.id.to_string()).collect::<Vec<_>>().join(", ")),
    });
    Closed { closed: targets.len() - left.len(), remaining: left.len(), error }
}

/// Ends one edit Studio, then the test windows it started, which outlive it otherwise.
pub async fn close_studio(edit: Exact) -> Result<(), String> {
    let all = if tracks_test_windows() { os::studio_processes().unwrap_or_default() } else { vec![] };
    let windows = all.iter().find(|p| p.id == edit.id && p.started == edit.started).map_or_else(Vec::new, |p| test_windows_of(p, &all));
    let (left, stopped) = end(&[edit]).await;
    if !left.is_empty() {
        stopped?;
        return Err(format!("Timed out closing Studio process {}: the process is still running. Close can be retried.", edit.id));
    }
    if !windows.is_empty() && let Some(error) = close(&windows).await.error {
        eprintln!("[studio] {error}");
    }
    Ok(())
}

/// Closes the Studio behind a plugin that no server here started: the only one that runs, or the one with its title.
pub async fn close_connected(peer: &Peer) -> Result<(), String> {
    let all = os::studio_processes().map_err(|e| format!("Could not enumerate Studio processes: {e}"))?;
    let edit = match all.as_slice() {
        [only] => only,
        _ => edit_window(peer, &all)?,
    };
    close_studio(Exact { id: edit.id, started: edit.started }).await
}

pub use os::{Leash, is_alive, keep_stdio_private, leash, studio_processes};

fn boot_text(ticks: u64) -> String {
    let time = iso_time((ticks / 10_000).saturating_sub(11_644_473_600_000));
    format!("{}{:03}0Z", &time[..23], ticks / 10 % 1_000)
}
/// When this computer started, written as the original server writes it: both keep it in the launch records.
pub fn boot_id() -> String {
    boot_text(os::boot_time())
}
/// Windows moves its start time along whenever it corrects the clock, so this allows ten minutes.
pub fn is_this_boot(id: &str) -> bool {
    const TEN_MINUTES: u64 = 600 * 10_000_000;
    let now = os::boot_time();
    id >= boot_text(now.saturating_sub(TEN_MINUTES)).as_str() && id <= boot_text(now + TEN_MINUTES).as_str()
}

/// Starts a program that outlives this server. Suspended, it exists but does not run before it is resumed.
pub fn start(mut command: Command, suspended: bool) -> Result<(Exact, Option<Leash>), String> {
    command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    os::start(&mut command, suspended).map_err(|e| format!("Could not start {}: {e}", Path::new(command.get_program()).display()))
}

/// Ends one process that has just started.
pub fn stop(process: Exact) -> Result<(), String> {
    os::stop(&[process], &SIGN_IN_LOCKS, CLOSE_TIMEOUT_MS / 2)
}

#[cfg(windows)]
mod os {
    use super::{Exact, Process};
    use std::collections::HashMap;
    use std::os::windows::{io::AsRawHandle, process::CommandExt};
    use std::process::Command;
    use std::time::{Duration, Instant};
    use windows_sys::Wdk::System::SystemInformation::{NtQuerySystemInformation, SystemTimeOfDayInformation};
    use windows_sys::Wdk::System::Threading::{NtQueryInformationProcess, ProcessCommandLineInformation};
    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_ACCESS_DENIED, ERROR_INVALID_PARAMETER, FILETIME, GetLastError, HANDLE, HANDLE_FLAG_INHERIT, HWND, INVALID_HANDLE_VALUE, LPARAM, SetHandleInformation, UNICODE_STRING, WAIT_ABANDONED, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
    };
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation, SetInformationJobObject,
    };
    use windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId;
    use windows_sys::Win32::System::Threading::{
        CREATE_BREAKAWAY_FROM_JOB, CREATE_SUSPENDED, CreateMutexW, GetProcessTimes, OpenProcess, OpenThread, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_QUOTA, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
        QueryFullProcessImageNameW, ReleaseMutex, ResumeThread, THREAD_SUSPEND_RESUME, TerminateProcess, WaitForSingleObject,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{EnumWindows, GW_OWNER, GetWindow, GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible};

    struct Handle(HANDLE);
    // SAFETY: Windows handles belong to the process, not to a thread.
    unsafe impl Send for Handle {}
    impl Drop for Handle {
        fn drop(&mut self) {
            // SAFETY: the handle is valid and owned by this value.
            unsafe { CloseHandle(self.0) };
        }
    }
    impl Handle {
        fn new(raw: HANDLE) -> Option<Self> {
            (!raw.is_null() && raw != INVALID_HANDLE_VALUE).then_some(Self(raw))
        }
        fn process(id: u32, access: u32) -> Option<Self> {
            // SAFETY: plain values in, and the result is checked.
            Self::new(unsafe { OpenProcess(access, 0, id) })
        }
        fn started(&self) -> Option<u64> {
            let mut times = [FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 }; 4];
            let [created, exited, kernel, user] = &mut times;
            // SAFETY: four valid places to write to.
            let ok = unsafe { GetProcessTimes(self.0, created, exited, kernel, user) };
            (ok != 0).then(|| (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime))
        }
        fn exited_within(&self, ms: u64) -> bool {
            // SAFETY: the handle has the SYNCHRONIZE right.
            (unsafe { WaitForSingleObject(self.0, ms as u32) }) == WAIT_OBJECT_0
        }
        fn command_line(&self) -> Option<String> {
            // A UNICODE_STRING followed by its text, which never exceeds 64 KiB. u64 gives the alignment.
            let mut buffer = vec![0u64; 8 * 1024 + 8];
            let mut needed = 0;
            // SAFETY: the size passed is the size of the buffer.
            let status = unsafe { NtQueryInformationProcess(self.0, ProcessCommandLineInformation, buffer.as_mut_ptr().cast(), (buffer.len() * 8) as u32, &mut needed) };
            if status < 0 {
                return None;
            }
            // SAFETY: on success the buffer starts with a UNICODE_STRING whose text lies inside the buffer.
            let text = unsafe {
                let header = &*buffer.as_ptr().cast::<UNICODE_STRING>();
                if header.Buffer.is_null() {
                    return None;
                }
                std::slice::from_raw_parts(header.Buffer, usize::from(header.Length) / 2)
            };
            Some(String::from_utf16_lossy(text))
        }
    }

    /// The first visible window without an owner of every process, as .NET defines the main window.
    fn titles() -> HashMap<u32, String> {
        unsafe extern "system" fn visit(window: HWND, found: LPARAM) -> i32 {
            // SAFETY: `found` is the map below, which outlives EnumWindows; the buffer length is passed on.
            unsafe {
                let found = &mut *(found as *mut HashMap<u32, String>);
                if IsWindowVisible(window) != 0 && GetWindow(window, GW_OWNER).is_null() {
                    let (mut id, mut text) = (0, [0u16; 512]);
                    GetWindowThreadProcessId(window, &mut id);
                    let length = GetWindowTextW(window, text.as_mut_ptr(), text.len() as i32);
                    found.entry(id).or_insert_with(|| String::from_utf16_lossy(&text[..length.max(0) as usize]));
                }
            }
            1
        }
        let mut found = HashMap::new();
        // SAFETY: the callback only runs during this call.
        unsafe { EnumWindows(Some(visit), &raw mut found as LPARAM) };
        found
    }

    pub fn studio_processes() -> Result<Vec<Process>, String> {
        // SAFETY: plain values in, and the result is checked.
        let snapshot = Handle::new(unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }).ok_or_else(|| std::io::Error::last_os_error().to_string())?;
        // SAFETY: all-zero is a valid PROCESSENTRY32W.
        let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
        entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
        let (mut found, mut titles_by_id) = (vec![], None);
        // SAFETY: the entry is valid and carries its size.
        let mut more = unsafe { Process32FirstW(snapshot.0, &mut entry) };
        while more != 0 {
            let end = entry.szExeFile.iter().position(|c| *c == 0).unwrap_or(entry.szExeFile.len());
            let id = entry.th32ProcessID;
            if String::from_utf16_lossy(&entry.szExeFile[..end]).eq_ignore_ascii_case("RobloxStudioBeta.exe")
                // Windows also lists a process that has ended while someone still holds a handle to it.
                && is_alive(id)
                && let Some(process) = Handle::process(id, PROCESS_QUERY_LIMITED_INFORMATION)
                && let Some(started) = process.started()
            {
                let title = titles_by_id.get_or_insert_with(titles).get(&id).cloned().unwrap_or_default();
                found.push(Process { id, parent: entry.th32ParentProcessID, command: process.command_line().unwrap_or_default(), started, title });
            }
            // SAFETY: as above.
            more = unsafe { Process32NextW(snapshot.0, &mut entry) };
        }
        Ok(found)
    }

    #[cfg(test)]
    pub fn started(id: u32) -> Option<u64> {
        Handle::process(id, PROCESS_QUERY_LIMITED_INFORMATION)?.started()
    }

    pub fn is_alive(id: u32) -> bool {
        match Handle::process(id, PROCESS_SYNCHRONIZE) {
            Some(process) => !process.exited_within(0),
            // SAFETY: no arguments. A process that refuses access exists.
            None => (unsafe { GetLastError() }) == ERROR_ACCESS_DENIED,
        }
    }

    /// When Windows started, as a FILETIME.
    pub fn boot_time() -> u64 {
        // SYSTEM_TIMEOFDAY_INFORMATION is 48 bytes and starts with the start time.
        let mut buffer = [0i64; 6];
        // SAFETY: the size passed is the size of the buffer.
        unsafe { NtQuerySystemInformation(SystemTimeOfDayInformation, buffer.as_mut_ptr().cast(), 48, std::ptr::null_mut()) };
        buffer[0].max(0) as u64
    }

    /// Programs started from here must not hold the pipes to the MCP client open after this server ends.
    pub fn keep_stdio_private() {
        for handle in [std::io::stdin().as_raw_handle(), std::io::stdout().as_raw_handle(), std::io::stderr().as_raw_handle()] {
            // SAFETY: a missing handle only makes the call fail.
            unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0) };
        }
    }

    /// Keeps a process only as long as this value: it ends when this is dropped or this server ends.
    pub struct Leash {
        id: u32,
        process: Handle,
        job: Handle,
    }

    impl Leash {
        fn hold(id: u32) -> std::io::Result<Self> {
            let failed = std::io::Error::last_os_error;
            let process = Handle::process(id, PROCESS_SYNCHRONIZE | PROCESS_TERMINATE | PROCESS_SET_QUOTA).ok_or_else(failed)?;
            // SAFETY: no name and default security.
            let job = Handle::new(unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) }).ok_or_else(failed)?;
            let held = Self { id, process, job };
            held.end_with_job(true)?;
            // SAFETY: both handles are valid and carry the rights this needs.
            if unsafe { AssignProcessToJobObject(held.job.0, held.process.0) } == 0 { Err(failed()) } else { Ok(held) }
        }

        fn end_with_job(&self, yes: bool) -> std::io::Result<()> {
            // SAFETY: all-zero means no limits; the size passed is the size of the structure.
            let ok = unsafe {
                let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
                limits.BasicLimitInformation.LimitFlags = if yes { JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE } else { 0 };
                SetInformationJobObject(self.job.0, JobObjectExtendedLimitInformation, (&raw const limits).cast(), size_of_val(&limits) as u32)
            };
            if ok == 0 { Err(std::io::Error::last_os_error()) } else { Ok(()) }
        }

        /// Lets a process that was started suspended run, and lets it go.
        pub fn resume(self) -> Result<(), String> {
            let failed = |what: &str| format!("{what}: {}", std::io::Error::last_os_error());
            // A Studio that runs may be storing its sign-in, so from here on it must not end with this server.
            self.end_with_job(false).map_err(|e| format!("Cannot release the suspended Studio: {e}"))?;
            // SAFETY: plain values in, and the result is checked.
            let threads = Handle::new(unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) }).ok_or_else(|| failed("Cannot list threads"))?;
            // SAFETY: all-zero is a valid THREADENTRY32, and it carries its size.
            let mut entry: THREADENTRY32 = unsafe { std::mem::zeroed() };
            entry.dwSize = size_of::<THREADENTRY32>() as u32;
            // SAFETY: the entry is valid.
            let mut more = unsafe { Thread32First(threads.0, &mut entry) };
            while more != 0 && entry.th32OwnerProcessID != self.id {
                // SAFETY: as above.
                more = unsafe { Thread32Next(threads.0, &mut entry) };
            }
            if more == 0 {
                return Err("The suspended Studio process has no thread to resume.".into());
            }
            // SAFETY: plain values in, and both results are checked.
            let thread = Handle::new(unsafe { OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID) }).ok_or_else(|| failed("Cannot open the suspended thread"))?;
            if (unsafe { ResumeThread(thread.0) }) == u32::MAX { Err(failed("Cannot resume Studio")) } else { Ok(()) }
        }

        pub fn abort(self) -> Result<(), String> {
            // SAFETY: the handle has the TERMINATE right.
            if unsafe { TerminateProcess(self.process.0, 1) } == 0 && !self.process.exited_within(0) {
                return Err(std::io::Error::last_os_error().to_string());
            }
            if self.process.exited_within(15_000) { Ok(()) } else { Err("Timed out waiting for the terminated Studio process".into()) }
        }
    }

    pub fn leash(id: u32) -> std::io::Result<Leash> {
        Leash::hold(id)
    }

    pub fn start(command: &mut Command, suspended: bool) -> std::io::Result<(Exact, Option<Leash>)> {
        let flags = if suspended { CREATE_SUSPENDED } else { 0 };
        // MCP clients may end everything in their job together. Not every job lets a process leave it.
        let mut child = match command.creation_flags(flags | CREATE_BREAKAWAY_FROM_JOB).spawn() {
            Err(error) if error.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32) => command.creation_flags(flags).spawn()?,
            other => other?,
        };
        let id = child.id();
        // `child` keeps the id from being reused meanwhile.
        let started = Handle::process(id, PROCESS_QUERY_LIMITED_INFORMATION).and_then(|p| p.started()).ok_or_else(std::io::Error::last_os_error);
        let held = if suspended { Leash::hold(id).map(Some) } else { Ok(None) };
        match (started, held) {
            (Ok(started), Ok(held)) => Ok((Exact { id, started }, held)),
            (Err(error), _) | (_, Err(error)) => {
                let _ = child.kill();
                Err(error)
            }
        }
    }

    pub fn program(id: u32) -> Option<String> {
        let process = Handle::process(id, PROCESS_QUERY_LIMITED_INFORMATION)?;
        let (mut path, mut length) = ([0u16; 1024], 1024);
        // SAFETY: the length passed is the length of the buffer.
        let ok = unsafe { QueryFullProcessImageNameW(process.0, 0, path.as_mut_ptr(), &mut length) };
        (ok != 0).then(|| String::from_utf16_lossy(&path[..length as usize]))
    }

    pub fn is_running(target: Exact) -> bool {
        Handle::process(target.id, PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE).is_some_and(|p| p.started() == Some(target.started) && !p.exited_within(0))
    }

    /// Mutexes held by this thread, released in reverse order.
    struct Locks(Vec<Handle>);
    impl Drop for Locks {
        fn drop(&mut self) {
            while let Some(lock) = self.0.pop() {
                // SAFETY: this thread took the mutex.
                unsafe { ReleaseMutex(lock.0) };
            }
        }
    }
    impl Locks {
        fn take(names: &[&str], wait_ms: u64) -> Result<Self, String> {
            let (mut held, clock) = (Self(vec![]), Instant::now());
            for name in names {
                let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
                // SAFETY: the name ends with a zero.
                let lock = Handle::new(unsafe { CreateMutexW(std::ptr::null(), 0, wide.as_ptr()) }).ok_or_else(|| std::io::Error::last_os_error().to_string())?;
                let left = wait_ms.saturating_sub(clock.elapsed().as_millis() as u64);
                // SAFETY: a valid mutex. One abandoned by a process that ended counts as taken.
                match unsafe { WaitForSingleObject(lock.0, left as u32) } {
                    WAIT_OBJECT_0 | WAIT_ABANDONED => held.0.push(lock),
                    _ => return Err(format!("Timed out after {wait_ms} ms waiting for {name}.")),
                }
            }
            Ok(held)
        }
    }

    /// Ends the processes while holding `locks`, and keeps the locks until they have exited.
    pub fn stop(targets: &[Exact], locks: &[&str], wait_ms: u64) -> Result<(), String> {
        let _held = Locks::take(locks, wait_ms).map_err(|e| format!("Cannot acquire Studio sign-in locks; stopping nothing to protect the credential. {e}"))?;
        let session = |id: u32| {
            let mut session = 0;
            // SAFETY: a valid place to write to.
            (unsafe { ProcessIdToSessionId(id, &mut session) } != 0).then_some(session)
        };
        let (mut stopping, mut failures) = (vec![], vec![]);
        for target in targets {
            let Some(process) = Handle::process(target.id, PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE | PROCESS_TERMINATE) else {
                // SAFETY: no arguments. An invalid parameter means that no such process exists.
                if unsafe { GetLastError() } != ERROR_INVALID_PARAMETER {
                    failures.push(format!("{}: {}", target.id, std::io::Error::last_os_error()));
                }
                continue;
            };
            if process.started() != Some(target.started) {
                continue;
            }
            if session(target.id) != session(std::process::id()) {
                failures.push(format!("{}: Cannot guard Studio in another Windows session.", target.id));
                continue;
            }
            // SAFETY: the handle has the TERMINATE right.
            if unsafe { TerminateProcess(process.0, u32::MAX) } == 0 && !process.exited_within(0) {
                failures.push(format!("{}: {}", target.id, std::io::Error::last_os_error()));
                continue;
            }
            stopping.push(process);
        }
        // Never keep every other Studio from refreshing its sign-in for longer than a minute.
        let limit = Instant::now() + Duration::from_secs(60);
        for process in stopping {
            process.exited_within(limit.saturating_duration_since(Instant::now()).as_millis() as u64);
        }
        if failures.is_empty() { Ok(()) } else { Err(failures.join("; ")) }
    }
}

#[cfg(not(windows))]
mod os {
    use super::{Exact, Process};
    pub fn studio_processes() -> Result<Vec<Process>, String> {
        Err("Studio processes are listed only on Windows.".into())
    }
    pub fn is_running(_: Exact) -> bool {
        false
    }
    pub fn stop(_: &[Exact], _: &[&str], _: u64) -> Result<(), String> {
        Err("Studio processes are ended only on Windows.".into())
    }
    pub fn is_alive(_: u32) -> bool {
        true
    }
    pub fn boot_time() -> u64 {
        0
    }
    pub fn keep_stdio_private() {}
    pub struct Leash;
    impl Leash {
        pub fn resume(self) -> Result<(), String> {
            Ok(())
        }
        pub fn abort(self) -> Result<(), String> {
            Ok(())
        }
    }
    pub fn leash(_: u32) -> std::io::Result<Leash> {
        Ok(Leash)
    }
    pub fn start(_: &mut std::process::Command, _: bool) -> std::io::Result<(Exact, Option<Leash>)> {
        Err(std::io::Error::other("Studio is started only on Windows."))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_an_unfinished_install() {
        let folder = std::env::temp_dir().join(format!("rsmcp-install-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let put = |name: &str, text: &str, age: u64| {
            let file = std::fs::File::create(folder.join(name)).unwrap();
            std::io::Write::write_all(&mut &file, text.as_bytes()).unwrap();
            file.set_modified(SystemTime::now() - std::time::Duration::from_secs(age)).unwrap();
        };
        let check = || finished(folder.join("RobloxStudioBeta.exe"));
        put("RobloxStudioBeta.exe", "x", 100);
        assert!(check().unwrap_err().contains("AppSettings.xml is missing"));
        put("AppSettings.xml", "x", 50);
        assert!(check().is_ok());
        put(".crdownload", "", 70);
        assert!(check().is_ok());
        put(".crdownload", "x", 70);
        assert!(check().is_err());
        put(".crdownload", "", 20);
        assert!(check().unwrap_err().contains("an unfinished download is present (.crdownload;"));
        std::fs::remove_dir_all(&folder).unwrap();
    }

    const PLACE: &str = r"C:\Places\one.rbxl";
    fn edit(id: u32, started: u64, place: &str) -> Process {
        Process { id, parent: 1, command: format!("Studio.exe --task EditFile --localPlaceFile {place}"), started, title: "Place1 - Roblox Studio".into() }
    }
    fn test(id: u32, parent: u32, started: u64, role: &str) -> Process {
        Process { id, parent, command: format!("\"Studio.exe\" -task Start{role} -localProjectFile \"{PLACE}\""), started, title: String::new() }
    }
    fn ids(all: &[Process]) -> Vec<u32> {
        test_windows_of(&all[0], all).iter().map(|w| w.id).collect()
    }

    #[test]
    fn reads_command_lines() {
        assert!(opens_test("Studio.exe -task StartServer -localProjectFile x") && opens_test("Studio.exe --task \"StartClient\""));
        assert!(!opens_test("Studio.exe --task EditFile") && !opens_test("Studio.exe --task StartClients"));
        let intent = r#""Studio.exe" -launchIntentString "{\"task\":\"EditFile\",\"localplacefile\":\"C:\\\\Temp\\\\Base.rbxl\"}" -parentPid 3"#;
        assert_eq!(place_file(intent).as_deref(), Some("c:/temp/base.rbxl"));
        assert_eq!(place_file(&edit(1, 1, r"\\wsl\a.rbxl").command).as_deref(), Some("wsl/a.rbxl"));
        assert_eq!(place_file("Studio.exe"), None);
    }

    #[test]
    fn finds_only_its_own_test_windows() {
        let other = r"C:\Places\two.rbxl";
        assert_eq!(ids(&[edit(100, 10, PLACE), test(200, 100, 20, "Server"), test(300, 200, 30, "Client"), edit(400, 15, other)]), [200, 300]);
        // The server has gone; its client is known by the place.
        assert_eq!(ids(&[edit(100, 10, PLACE), test(300, 200, 30, "Client")]), [300]);
        // A reused parent id, a place that another window has open too, and another window's live chain.
        assert!(ids(&[edit(100, 90, other), test(200, 100, 20, "Server")]).is_empty());
        assert!(ids(&[edit(100, 10, PLACE), edit(101, 11, PLACE), test(300, 999, 30, "Client")]).is_empty());
        assert!(ids(&[edit(100, 10, PLACE), edit(400, 15, other), test(500, 400, 25, "Server")]).is_empty());
    }

    #[cfg(windows)]
    #[test]
    fn holds_a_program_until_it_may_run() {
        let marker = std::env::temp_dir().join(format!("rsmcp-ran-{}", std::process::id()));
        let command = || {
            let mut command = Command::new("cmd");
            command.args(["/c", "copy", "nul"]).arg(&marker);
            command
        };
        let (process, held) = start(command(), true).unwrap();
        assert!(os::is_running(process) && is_alive(process.id));
        held.unwrap().abort().unwrap();
        // Dropping it, as the end of this server does, ends the program too.
        let (dropped, held) = start(command(), true).unwrap();
        drop(held);
        std::thread::sleep(Duration::from_millis(300));
        assert!(!os::is_running(process) && !os::is_running(dropped) && !marker.exists());
        let (_, held) = start(command(), true).unwrap();
        held.unwrap().resume().unwrap();
        for _ in 0..100 {
            if marker.exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        std::fs::remove_file(&marker).unwrap();
        assert!(boot_id().len() == 28 && is_this_boot(&boot_id()) && !is_this_boot("2020-01-01T00:00:00.0000000Z") && !is_this_boot("earlier"));
    }

    #[cfg(windows)]
    #[test]
    fn ends_exactly_one_process() {
        let mut child = std::process::Command::new("ping").args(["-n", "30", "127.0.0.1"]).stdout(std::process::Stdio::null()).spawn().unwrap();
        let locks = ["rsmcp-test-lock-a", "rsmcp-test-lock-b"];
        // A creation time that does not match names another process, which must survive.
        let mut target = Exact { id: child.id(), started: 1 };
        os::stop(&[target], &locks, 100).unwrap();
        assert!(child.try_wait().unwrap().is_none());
        target.started = os::started(child.id()).unwrap();
        assert!(os::is_running(target));
        os::stop(&[target], &locks, 100).unwrap();
        assert!(!os::is_running(target) && child.wait().is_ok());
    }
}
