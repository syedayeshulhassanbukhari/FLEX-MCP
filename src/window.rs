//! Reads the Studio window through Windows, and finds the viewport in it by the markers the plugin draws.

use crate::bridge::{now_ms, random_hex};
use crate::images::{Image, Rect};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::time::Duration;

const GRAB_TIMEOUT: Duration = Duration::from_secs(20);
/// Room for rounding along either axis when the marker box is compared with the viewport.
const SCALE_TOLERANCE: f64 = 0.03;
const MAX_CANDIDATES: usize = 128;
const KEPT_MARKER_FRAMES: usize = 5;

/// Names one window of one process.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Identity {
    pub window: i64,
    pub process: u32,
}

pub struct Grab {
    pub image: Image,
    pub identity: Identity,
}

pub fn disabled() -> bool {
    crate::env("ROBLOX_STUDIO_HOST_CAPTURE").is_some_and(|v| ["0", "false", "off"].contains(&v.to_lowercase().as_str()))
}

/// Why no window can be read here at all.
pub fn unavailable() -> Option<String> {
    if disabled() {
        return Some("host window capture is disabled by ROBLOX_STUDIO_HOST_CAPTURE".into());
    }
    (!cfg!(windows)).then(|| "host window capture is only implemented on Windows".into())
}

/// The client area of the Studio window whose title starts with `place`, also while other windows cover it.
pub async fn grab(place: Option<String>, expected: Option<Identity>) -> Result<Grab, String> {
    if let Some(reason) = unavailable() {
        return Err(reason);
    }
    let read = tokio::task::spawn_blocking(move || os::grab(place.as_deref().unwrap_or(""), expected));
    match tokio::time::timeout(GRAB_TIMEOUT, read).await {
        Ok(result) => result.unwrap_or_else(|e| Err(e.to_string())),
        Err(_) => Err(format!("host window capture timed out after {}ms", GRAB_TIMEOUT.as_millis())),
    }
}

/// What Studio did after Ctrl+S.
#[cfg_attr(not(windows), allow(dead_code))]
pub enum Saved {
    File { path: String, bytes: u64 },
    /// A place on Roblox: nothing here shows the result.
    Asked,
}

/// Saves the place of the Studio window whose title starts with `place`.
pub async fn save(place: Option<String>, on_roblox: bool) -> Result<Saved, String> {
    // Its own thread: for a moment it shares the state of the keyboard with Studio's.
    let (send, receive) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || send.send(os::save(place.as_deref().unwrap_or(""), on_roblox)));
    receive.await.unwrap_or_else(|e| Err(e.to_string()))
}

/// The place as a window title shows it: its name, or its whole path when it is a local file. A script in front adds its own
/// name. None when the title names another place.
#[cfg_attr(not(windows), allow(dead_code))]
fn place_in<'a>(title: &'a str, place: &str) -> Option<&'a str> {
    let shown = title.strip_suffix(" - Roblox Studio").filter(|_| !place.is_empty())?;
    let is_path = is_absolute(shown);
    let (at, _) = shown.match_indices(place).find(|(at, _)| {
        let (before, after) = (&shown[..*at], &shown[at + place.len()..]);
        (before.is_empty() || (is_path && before.ends_with(['\\', '/']))) && (after.is_empty() || after.starts_with(" - "))
    })?;
    Some(&shown[..at + place.len()])
}
#[cfg_attr(not(windows), allow(dead_code))]
fn is_absolute(path: &str) -> bool {
    let drive = path.as_bytes().first().is_some_and(u8::is_ascii_alphabetic) && (path[1..].starts_with(":\\") || path[1..].starts_with(":/"));
    drive || path.starts_with("\\\\") || path.starts_with('/')
}

/// Local files show their whole path in the window title, while Studio reports only the file name.
#[cfg_attr(not(windows), allow(dead_code))]
fn title_names(title: &str, place: &str) -> bool {
    if title.starts_with(place) {
        return true;
    }
    title.strip_suffix(" - Roblox Studio").is_some_and(|path| is_absolute(path) && path.rsplit(['\\', '/']).next() == Some(place))
}

// --- viewport markers -----------------------------------------------------------------------------

/// What the plugin says about the markers it drew.
pub struct Markers {
    pub width: f64,
    pub height: f64,
    pub size: f64,
    /// In the middle of each viewport edge. Older plugins put them in the corners.
    pub on_edges: bool,
}

#[derive(Clone, Copy, PartialEq)]
struct Blob {
    x: i64,
    y: i64,
    width: i64,
    height: i64,
    pixels: i64,
}

impl Blob {
    fn right(&self) -> i64 {
        self.x + self.width - 1
    }
    fn bottom(&self) -> i64 {
        self.y + self.height - 1
    }
    fn center(&self) -> (f64, f64) {
        ((self.x + self.right()) as f64 / 2.0, (self.y + self.bottom()) as f64 / 2.0)
    }
    fn longest(&self) -> i64 {
        self.width.max(self.height)
    }
    /// A filled square. Thin lines and large areas of the same color are something else.
    fn is_marker(&self, size: f64) -> bool {
        let (short, long) = (self.width.min(self.height), self.longest());
        short >= 2 && short as f64 / long as f64 >= 0.6 && long as f64 <= (size * 8.0).max(64.0) && self.pixels as f64 >= 0.7 * (self.width * self.height) as f64
    }
    fn is_like(&self, other: &Self) -> bool {
        let (a, b) = (self.longest(), other.longest());
        (a - b).abs() <= 2 || a.max(b) as f64 / a.min(b) as f64 <= 1.5
    }
}

/// Pure magenta, with room for color management.
fn is_magenta(image: &Image, at: usize) -> bool {
    let p = &image.rgba[at * 4..at * 4 + 3];
    p[0] >= 200 && p[1] <= 60 && p[2] >= 200
}

/// Connected areas of marker color, at most `limit` of them, then how many there were in all.
fn blobs(image: &Image, limit: usize) -> (Vec<Blob>, usize, i64, Option<Blob>) {
    let (width, height) = (image.width as usize, image.height as usize);
    let mut seen = vec![false; width * height];
    let (mut found, mut count, mut pixels, mut all) = (vec![], 0, 0, None::<[usize; 4]>);
    let mut open = vec![];
    for start in 0..width * height {
        if seen[start] || !is_magenta(image, start) {
            continue;
        }
        seen[start] = true;
        open.push(start);
        let (mut left, mut top, mut right, mut bottom, mut size) = (width, height, 0, 0, 0);
        while let Some(at) = open.pop() {
            let (x, y) = (at % width, at / width);
            size += 1;
            (left, right, top, bottom) = (left.min(x), right.max(x), top.min(y), bottom.max(y));
            for near_y in y.saturating_sub(1)..=(y + 1).min(height - 1) {
                for near_x in x.saturating_sub(1)..=(x + 1).min(width - 1) {
                    let near = near_y * width + near_x;
                    if !seen[near] && is_magenta(image, near) {
                        seen[near] = true;
                        open.push(near);
                    }
                }
            }
        }
        pixels += size;
        count += 1;
        let b = all.unwrap_or([left, top, right, bottom]);
        all = Some([b[0].min(left), b[1].min(top), b[2].max(right), b[3].max(bottom)]);
        if found.len() < limit {
            found.push(blob([left, top, right, bottom], size));
        }
    }
    (found, count, pixels, all.map(|bounds| blob(bounds, pixels)))
}
fn blob([left, top, right, bottom]: [usize; 4], pixels: i64) -> Blob {
    Blob { x: left as i64, y: top as i64, width: (right - left + 1) as i64, height: (bottom - top + 1) as i64, pixels }
}

fn has_viewport_shape(rect: &Rect, markers: &Markers) -> bool {
    let (x, y) = (f64::from(rect.width) / markers.width, f64::from(rect.height) / markers.height);
    (x - y).abs() <= SCALE_TOLERANCE * x.max(y)
}

/// Keeps the rectangle with the viewport's shape, then the largest.
fn keep_better(best: &mut Option<(Rect, bool)>, [left, top, right, bottom]: [i64; 4], markers: &Markers) {
    let rect = Rect { x: left as u32, y: top as u32, width: (right - left + 1) as u32, height: (bottom - top + 1) as u32 };
    let rank = |r: &Rect, fits: bool| (fits, u64::from(r.width) * u64::from(r.height));
    let fits = has_viewport_shape(&rect, markers);
    if best.as_ref().is_none_or(|(b, b_fits)| rank(&rect, fits) > rank(b, *b_fits)) {
        *best = Some((rect, fits));
    }
}

/// Four similar squares in the corners of a rectangle.
fn corner_rectangle(found: &[Blob], markers: &Markers) -> Option<(Rect, bool)> {
    let mut best = None;
    for top_left in found {
        for bottom_right in found {
            if bottom_right.x < top_left.x + top_left.width || bottom_right.y < top_left.y + top_left.height || !top_left.is_like(bottom_right) {
                continue;
            }
            let tolerance = ((top_left.longest() as f64 / 4.0).round() as i64).max(2);
            let near = |a: i64, b: i64| (a - b).abs() <= tolerance;
            let other = |b: &&Blob| *b != top_left && *b != bottom_right && b.is_like(top_left);
            let top_right = found.iter().filter(other).find(|b| near(b.y, top_left.y) && near(b.right(), bottom_right.right()));
            let bottom_left = found.iter().filter(other).find(|b| near(b.x, top_left.x) && near(b.bottom(), bottom_right.bottom()));
            let (Some(top_right), Some(bottom_left)) = (top_right, bottom_left) else { continue };
            if top_right != bottom_left {
                let sides = [top_left.x.min(bottom_left.x), top_left.y.min(top_right.y), bottom_right.right().max(top_right.right()), bottom_right.bottom().max(bottom_left.bottom())];
                keep_better(&mut best, sides, markers);
            }
        }
    }
    best
}

/// A left and right pair in one row and a top and bottom pair in one column, each centered on the other.
fn edge_rectangle(found: &[Blob], markers: &Markers) -> Option<(Rect, bool)> {
    let tolerance = |a: &Blob, b: &Blob| (a.longest().max(b.longest()) as f64 / 2.0).max(2.0);
    let (mut rows, mut columns) = (vec![], vec![]);
    for a in found {
        for b in found.iter().filter(|b| *b != a && a.is_like(b)) {
            let ((ax, ay), (bx, by), near) = (a.center(), b.center(), tolerance(a, b));
            if b.x >= a.x + a.width && (ay - by).abs() <= near {
                rows.push((a, b, (ay + by) / 2.0, (a.x + b.right()) as f64 / 2.0));
            }
            if b.y >= a.y + a.height && (ax - bx).abs() <= near {
                columns.push((a, b, (ax + bx) / 2.0, (a.y + b.bottom()) as f64 / 2.0));
            }
        }
    }
    let mut best = None;
    for (left, right, row, middle_x) in &rows {
        for (top, bottom, column, middle_y) in &columns {
            let near = tolerance(left, right).max(tolerance(top, bottom));
            let distinct = ![left, right].iter().any(|side| *side == top || *side == bottom);
            if distinct && (middle_x - column).abs() <= near && (middle_y - row).abs() <= near {
                keep_better(&mut best, [left.x, top.y, right.right(), bottom.bottom()], markers);
            }
        }
    }
    best
}

/// The box around every marker pixel, if its corners are marker pixels: markers can merge with a game's own magenta.
fn corners_are_marked(image: &Image, bounds: &Blob, size: f64) -> bool {
    let inset = ((size / 4.0).floor() as i64).max(1);
    if bounds.width <= inset * 2 || bounds.height <= inset * 2 {
        return false;
    }
    let marked = |x: i64, y: i64| is_magenta(image, (y * i64::from(image.width) + x) as usize);
    [bounds.y + inset, bounds.bottom() - inset].iter().all(|y| marked(bounds.x + inset, *y) && marked(bounds.right() - inset, *y))
}

/// Where the viewport is in this picture of the window.
pub fn find_viewport(image: &Image, markers: &Markers) -> Result<Rect, String> {
    let (width, height) = (markers.width, markers.height);
    let expected = format!("expected four {} px squares at the {} of the {width}x{height} viewport", markers.size, if markers.on_edges { "middle of the edges" } else { "corners" });
    let (found, count, pixels, bounds) = blobs(image, MAX_CANDIDATES * 8);
    let Some(bounds) = bounds else {
        return Err(format!("no viewport markers were visible in the Studio window capture ({}x{} frame; {expected}; if a script or plugin tab such as UI Labs is in front of the place's viewport tab, select the place tab and retry)", image.width, image.height));
    };
    let candidates: Vec<Blob> = found.iter().filter(|b| b.is_marker(markers.size)).take(MAX_CANDIDATES).copied().collect();
    let best = if markers.on_edges { edge_rectangle(&candidates, markers) } else { corner_rectangle(&candidates, markers) };
    if let Some((rect, true)) = best {
        return Ok(rect);
    }
    let boxed = (!markers.on_edges && corners_are_marked(image, &bounds, markers.size))
        .then(|| Rect { x: bounds.x as u32, y: bounds.y as u32, width: bounds.width as u32, height: bounds.height as u32 });
    if let Some(rect) = boxed.filter(|rect| has_viewport_shape(rect, markers)) {
        return Ok(rect);
    }
    let mut largest = found;
    largest.sort_by_key(|b| -b.pixels);
    largest.truncate(8);
    let boxes: Vec<String> = largest.iter().map(|b| format!("{}x{} at {},{}", b.width, b.height, b.x, b.y)).collect();
    let plural = |n: i64| if n == 1 { "" } else { "s" };
    let seen = format!("{pixels} marker pixel{} in {count} blob{} ({}{}), {} marker-shaped", plural(pixels), plural(count as i64), boxes.join(", "), if count > largest.len() { ", ..." } else { "" }, candidates.len());
    Err(match best.map(|(rect, _)| rect).or(boxed) {
        Some(r) => format!("viewport marker box {}x{} at {},{} does not match the reported {width}x{height} viewport aspect ({seen})", r.width, r.height, r.x, r.y),
        None => format!("viewport markers were found but do not form a rectangle: {seen}; {expected}"),
    })
}

/// Saves a frame whose markers could not be read, so that someone can look at it. Only the newest few are kept.
pub fn save_marker_frame(image: &Image, label: &str) -> Option<PathBuf> {
    const PREFIX: &str = "viewport-markers-";
    let folder = std::env::temp_dir().join("robloxstudio-mcp").join("capture-diagnostics");
    std::fs::create_dir_all(&folder).ok()?;
    let mut old: Vec<PathBuf> = std::fs::read_dir(&folder).ok()?.flatten().map(|e| e.path()).filter(|p| {
        p.file_name().is_some_and(|n| n.to_string_lossy().starts_with(PREFIX)) && p.extension().is_some_and(|e| e == "png")
    }).collect();
    old.sort();
    for path in old.iter().take((old.len() + 1).saturating_sub(KEPT_MARKER_FRAMES)) {
        let _ = std::fs::remove_file(path);
    }
    let file = folder.join(format!("{PREFIX}{}-{label}-{}.png", file_stamp(), random_hex(3)));
    std::fs::write(&file, image.to_png().ok()?).ok()?;
    Some(file)
}

/// The time now for a file name; names in one folder then sort by age.
pub fn file_stamp() -> String {
    crate::tools::iso_time(now_ms()).replace([':', '.'], "-")
}

impl Markers {
    /// From the plugin's reply to "show", with the viewport size it reported before as a fallback.
    pub fn shown(reply: &Value, viewport: (f64, f64)) -> Self {
        let number = |key: &str, fallback: f64| reply[key].as_f64().unwrap_or(fallback);
        Self {
            width: number("viewportWidth", viewport.0),
            height: number("viewportHeight", viewport.1),
            size: number("markerSize", 12.0),
            on_edges: reply["markerLayout"] == json!("edges"),
        }
    }
}

// --- Windows --------------------------------------------------------------------------------------

#[cfg(windows)]
mod os {
    use super::{Grab, Identity, Saved, is_absolute, place_in, title_names};
    use crate::images::Image;
    use std::ptr::null_mut;
    use std::time::{Duration, Instant};
    use windows_sys::Win32::Foundation::{HWND, LPARAM, RECT};
    use windows_sys::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, GdiFlush, SelectObject,
    };
    use windows_sys::Win32::Storage::Xps::PrintWindow;
    use windows_sys::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext};
    use windows_sys::Win32::System::SystemInformation::GetTickCount;
    use windows_sys::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetKeyboardState, GetLastInputInfo, IsWindowEnabled, LASTINPUTINFO, SetKeyboardState, VK_CONTROL, VK_LCONTROL};
    use windows_sys::Win32::UI::WindowsAndMessaging::{EnumWindows, GetClientRect, GetForegroundWindow, GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindowVisible, SMTO_ABORTIFHUNG, SendMessageTimeoutW, SetForegroundWindow, WM_KEYDOWN, WM_KEYUP, WM_KILLFOCUS, WM_NULL, WM_SETFOCUS};

    const SAVE_TIMEOUT: Duration = Duration::from_secs(60);
    const CLIENT_AREA: u32 = 1;
    /// Also draws what the graphics card shows. Missing in the windows-sys module used here.
    const FULL_CONTENT: u32 = 2;
    const MAX_SIDE: i32 = 16_384;

    /// Visible windows whose title ends the way Studio's does.
    fn studio_windows() -> Vec<(HWND, u32, String)> {
        unsafe extern "system" fn visit(window: HWND, list: LPARAM) -> i32 {
            // SAFETY: `list` is the vector that `studio_windows` passes for the length of the call.
            let list = unsafe { &mut *(list as *mut Vec<(HWND, u32, String)>) };
            let (mut text, mut process) = ([0u16; 1024], 0);
            // SAFETY: the buffer is as long as stated, and `process` is a plain value to write to.
            let length = unsafe {
                GetWindowThreadProcessId(window, &mut process);
                if IsWindowVisible(window) == 0 { 0 } else { GetWindowTextW(window, text.as_mut_ptr(), text.len() as i32) }
            };
            let title = String::from_utf16_lossy(&text[..length.max(0) as usize]);
            if title.ends_with("Roblox Studio") && crate::processes::is_studio(process) {
                list.push((window, process, title));
            }
            1
        }
        let mut found = vec![];
        // SAFETY: the callback only runs during this call.
        unsafe { EnumWindows(Some(visit), &raw mut found as LPARAM) };
        found
    }

    pub fn grab(place: &str, expected: Option<Identity>) -> Result<Grab, String> {
        // SAFETY: only changes how this thread sees window sizes. With it, one pixel here is one pixel on screen.
        let before = unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        let result = grab_exact(place, expected);
        if !before.is_null() {
            // SAFETY: restores the value from above.
            unsafe { SetThreadDpiAwarenessContext(before) };
        }
        result
    }

    fn grab_exact(place: &str, expected: Option<Identity>) -> Result<Grab, String> {
        let mut windows = studio_windows();
        if windows.is_empty() {
            return Err("no visible Roblox Studio window was found".into());
        }
        windows.retain(|(window, process, title)| title_names(title, place) && expected.is_none_or(|e| e == Identity { window: *window as i64, process: *process }));
        let [(window, process, title)] = windows.as_slice() else {
            return Err(match (expected, windows.is_empty()) {
                (Some(_), _) => "the selected Roblox Studio window identity changed between captures",
                (None, true) => "no visible Roblox Studio window matches the requested place title",
                (None, false) => "multiple Roblox Studio windows match the requested place title; the capture is ambiguous",
            }.into());
        };
        let (window, process) = (*window, *process);
        // SAFETY: plain values in, and a zeroed RECT to write to.
        let (minimized, size) = unsafe {
            let mut size: RECT = std::mem::zeroed();
            GetClientRect(window, &mut size);
            (IsIconic(window) != 0, size)
        };
        if minimized {
            return Err(format!("the Studio window '{title}' is minimized; restore it (it may stay behind other windows)"));
        }
        let (width, height) = (size.right - size.left, size.bottom - size.top);
        if width <= 0 || height <= 0 || width > MAX_SIDE || height > MAX_SIDE {
            return Err(format!("the Studio window client area is empty or too large ({width} x {height})"));
        }
        let image = draw(window, width, height).ok_or("PrintWindow failed for the Studio window")?;
        Ok(Grab { image, identity: Identity { window: window as i64, process: process } })
    }

    pub fn save(place: &str, on_roblox: bool) -> Result<Saved, String> {
        let windows: Vec<_> = studio_windows();
        let mut found = windows.iter().filter_map(|(window, _, title)| Some((*window, place_in(title, place)?)));
        let (window, shown) = match (found.next(), found.next()) {
            (Some(only), None) => only,
            (None, _) => return Err(format!("no Roblox Studio window shows the place '{place}'.")),
            _ => return Err(format!("several Roblox Studio windows show a place named '{place}'. Close the others, or press Ctrl+S in the right one.")),
        };
        let file = Some(shown).filter(|s| is_absolute(s));
        if file.is_none() && !on_roblox {
            return Err("it has never been saved. In Studio, choose File > Save to File once; after that this works.".into());
        }
        // SAFETY: only reads the state of a window.
        let has_dialog = || unsafe { IsWindowEnabled(window) == 0 };
        const DIALOG: &str = "Studio shows a dialog that is waiting for an answer.";
        if has_dialog() {
            return Err(DIALOG.into());
        }
        let stamp = || file.and_then(|f| std::fs::metadata(f).ok()).map(|m| (m.len(), m.modified().ok()));
        let before = stamp();
        wait_for_typing(window)?;
        press_ctrl_s(window)?;

        // Studio writes the file also when nothing has changed. So many looks at an idle Studio, 200 ms apart, mean that it is not going to.
        let enough = if file.is_some() { 50 } else { 15 };
        let (started, mut calm, mut last) = (Instant::now(), 0, before);
        while calm < enough {
            if started.elapsed() > SAVE_TIMEOUT {
                return Err(format!("Studio was still busy after {} seconds. It may finish later.", SAVE_TIMEOUT.as_secs()));
            }
            std::thread::sleep(Duration::from_millis(200));
            if has_dialog() {
                return Err(DIALOG.into());
            }
            let (now, free) = (stamp(), send(window, WM_NULL, 0, 0, 1000));
            if let (Some(path), Some((bytes, _))) = (file, now)
                && free && now != before && now == last
            {
                return Ok(Saved::File { path: path.into(), bytes });
            }
            calm = if free && now == last { calm + 1 } else { 0 };
            last = now;
        }
        if let Some(path) = file { Err(format!("Studio did not write {path}. Press Ctrl+S in Studio to see why.")) } else { Ok(Saved::Asked) }
    }

    /// Control counts as held for Studio while the key arrives, so nobody may be typing there.
    fn wait_for_typing(window: HWND) -> Result<(), String> {
        for _ in 0..50 {
            let mut last = LASTINPUTINFO { cbSize: size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
            // SAFETY: plain values, and a struct of the stated size to write to.
            let idle = unsafe {
                GetLastInputInfo(&mut last);
                GetWindowThreadProcessId(GetForegroundWindow(), null_mut()) != GetWindowThreadProcessId(window, null_mut()) || GetTickCount().wrapping_sub(last.dwTime) > 600
            };
            if idle {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        Err("somebody is typing in Studio. Try again in a moment.".into())
    }

    /// True when the window handled the message in time.
    fn send(window: HWND, message: u32, key: usize, details: isize, timeout: u32) -> bool {
        let mut result = 0;
        // SAFETY: these messages carry plain values.
        unsafe { SendMessageTimeoutW(window, message, key, details, SMTO_ABORTIFHUNG, timeout, &mut result) != 0 }
    }

    /// Runs on a thread of its own, see `window::save`.
    fn press_ctrl_s(window: HWND) -> Result<(), String> {
        const S: usize = 0x53;
        const SCAN_CODE: isize = 0x1F0001;
        const RELEASED: isize = 0xC000_0000;
        let (mut before, mut held) = ([0u8; 256], [0u8; 256]);
        held[VK_CONTROL as usize] = 0x80;
        held[VK_LCONTROL as usize] = 0x80;
        // SAFETY: both arrays have the 256 bytes that these calls use, and the threads are always separated again.
        unsafe {
            let (me, studio, front) = (GetCurrentThreadId(), GetWindowThreadProcessId(window, null_mut()), GetForegroundWindow());
            // Studio takes shortcuts only while it believes that it has the focus. This message says so; the real focus stays put,
            // also because the threads are not attached yet: attached, Studio could bring itself to the front.
            if front != window {
                send(window, WM_SETFOCUS, 0, 0, 1000);
            }
            GetKeyboardState(before.as_mut_ptr()); // also gives this thread the message queue that attaching needs
            let attached = AttachThreadInput(me, studio, 1) != 0;
            let mut arrived = false;
            if attached {
                GetKeyboardState(before.as_mut_ptr());
                SetKeyboardState(held.as_ptr());
                arrived = send(window, WM_KEYDOWN, S, SCAN_CODE, 5000);
                SetKeyboardState(before.as_ptr());
                send(window, WM_KEYUP, S, SCAN_CODE | RELEASED, 1000);
                if front != window && !front.is_null() && GetForegroundWindow() == window {
                    SetForegroundWindow(front);
                }
                AttachThreadInput(me, studio, 0);
            }
            if front != window && GetWindowThreadProcessId(front, null_mut()) == studio {
                send(front, WM_SETFOCUS, 0, 0, 1000); // another window of this Studio, such as a script
            } else if front != window {
                send(window, WM_KILLFOCUS, 0, 0, 1000);
            }
            if !attached {
                return Err("Windows does not let FLEX send keys to this Studio. Is it running as administrator?".into());
            }
            if arrived { Ok(()) } else { Err("Studio is busy and did not answer. Try again in a moment.".into()) }
        }
    }

    fn draw(window: HWND, width: i32, height: i32) -> Option<Image> {
        // SAFETY: all-zero is a valid BITMAPINFO.
        let mut info: BITMAPINFO = unsafe { std::mem::zeroed() };
        info.bmiHeader = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height, // the first row on top
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..info.bmiHeader
        };
        let length = width as usize * height as usize * 4;
        // SAFETY: every handle is checked and released once. The bitmap owns `length` bytes at `bits` until it is deleted.
        let mut rgba = unsafe {
            let context = CreateCompatibleDC(null_mut());
            if context.is_null() {
                return None;
            }
            let mut bits = null_mut();
            let bitmap = CreateDIBSection(context, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            let mut pixels = None;
            if !bitmap.is_null() && !bits.is_null() {
                let before = SelectObject(context, bitmap);
                if PrintWindow(window, context, CLIENT_AREA | FULL_CONTENT) != 0 {
                    GdiFlush();
                    pixels = Some(std::slice::from_raw_parts(bits.cast::<u8>(), length).to_vec());
                }
                SelectObject(context, before);
                DeleteObject(bitmap);
            }
            DeleteDC(context);
            pixels?
        };
        for pixel in rgba.chunks_exact_mut(4) {
            pixel.swap(0, 2);
            pixel[3] = 255;
        }
        Some(Image { width: width as u32, height: height as u32, rgba })
    }
}

#[cfg(not(windows))]
mod os {
    pub fn grab(_: &str, _: Option<super::Identity>) -> Result<super::Grab, String> {
        Err("host window capture is only implemented on Windows".into())
    }
    pub fn save(_: &str, _: bool) -> Result<super::Saved, String> {
        Err("this is only implemented on Windows. Press Cmd+S in Studio.".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picture(squares: &[(u32, u32)], size: u32) -> Image {
        let mut image = Image { width: 200, height: 150, rgba: [30, 30, 30, 255].repeat(200 * 150) };
        for (left, top) in squares {
            for at in (0..size * size).map(|i| ((top + i / size) * 200 + left + i % size) as usize * 4) {
                image.rgba[at..at + 3].copy_from_slice(&[255, 0, 255]);
            }
        }
        image
    }
    fn viewport(rect: Result<Rect, String>) -> Option<[u32; 4]> {
        rect.ok().map(|r| [r.x, r.y, r.width, r.height])
    }

    #[test]
    fn finds_the_viewport_by_its_markers() {
        let corners = Markers { width: 160.0, height: 100.0, size: 6.0, on_edges: false };
        let framed = [(20, 30), (174, 30), (20, 124), (174, 124)];
        assert_eq!(viewport(find_viewport(&picture(&framed, 6), &corners)), Some([20, 30, 160, 100]));
        // A game's own magenta square does not confuse it.
        assert_eq!(viewport(find_viewport(&picture(&[&framed[..], &[(90, 70)]].concat(), 6), &corners)), Some([20, 30, 160, 100]));
        let edges = Markers { on_edges: true, ..corners };
        assert_eq!(viewport(find_viewport(&picture(&[(20, 77), (174, 77), (97, 30), (97, 124)], 6), &edges)), Some([20, 30, 160, 100]));
        let error = |squares: &[(u32, u32)], markers: &Markers| find_viewport(&picture(squares, 6), markers).err().unwrap();
        assert!(error(&[], &edges).contains("no viewport markers were visible"));
        assert!(error(&framed[..3], &edges).contains("do not form a rectangle: 108 marker pixels in 3 blobs"));
        assert!(error(&framed, &Markers { width: 100.0, height: 100.0, size: 6.0, on_edges: false }).contains("does not match the reported 100x100"));
    }

    #[test]
    fn a_save_finds_only_its_own_place() {
        let file = r"D:\My Places - old\Tower.rbxl";
        for title in [format!("{file} - Roblox Studio"), format!("{file} - Tower.rbxl script - Roblox Studio")] {
            assert_eq!(place_in(&title, "Tower.rbxl"), Some(file));
        }
        assert_eq!(place_in("Tower - Roblox Studio", "Tower"), Some("Tower"));
        assert_eq!(place_in("Tower - Main - Roblox Studio", "Tower"), Some("Tower"));
        for (title, place) in [("Tower 2 - Roblox Studio", "Tower"), ("My/Tower - Roblox Studio", "Tower"), ("Tower - Roblox Studio", ""), ("Tower", "Tower"), (r"D:\Old Tower.rbxl - Roblox Studio", "Tower.rbxl"), ("é - Roblox Studio", "x")] {
            assert_eq!(place_in(title, place), None, "{title}");
        }
    }

    #[test]
    fn titles_name_places() {
        assert!(title_names("Tower - Roblox Studio", "Tower") && title_names("Tower - Roblox Studio", ""));
        assert!(title_names(r"D:\Places\Tower.rbxl - Roblox Studio", "Tower.rbxl"));
        assert!(!title_names(r"D:\Places\Tower.rbxl - Roblox Studio", "tower.rbxl") && !title_names("My Tower - Roblox Studio", "Tower") && !title_names("é - Roblox Studio", "x"));
    }
}
