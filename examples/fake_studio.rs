//! For the tests: a program with one window, titled by FAKE_TITLE, that ends itself after two minutes.
//! playtest.mjs runs a copy named RobloxStudioBeta.exe to check that test windows are found and closed.
//! capture.mjs gives it a size (FAKE_SIZE=900x600) and takes pictures of it. Windows draws nothing off-screen, so with
//! a size it stands on the desktop, behind every other window and without taking the focus. A line on stdin such as
//! "37,52 677,52" draws a 12 pixel magenta marker at each position; it answers "done" once they show.
//! instances.mjs has it started by the servers, and reads in the file FAKE_REPORT how that was done.

#[cfg(windows)]
mod window {
    use std::io::BufRead;
    use std::ptr::null_mut;
    use std::sync::Mutex;
    use windows_sys::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
    use windows_sys::Win32::Graphics::Dwm::DwmFlush;
    use windows_sys::Win32::Graphics::Gdi::{BeginPaint, CreateSolidBrush, DeleteObject, EndPaint, FillRect, GdiFlush, PAINTSTRUCT, RDW_INVALIDATE, RDW_UPDATENOW, RedrawWindow};
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DispatchMessageW, GetClientRect, GetMessageW, HWND_BOTTOM, MSG, RegisterClassW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW,
        SetWindowPos, WM_PAINT, WNDCLASSW, WS_EX_APPWINDOW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP,
    };

    static MARKERS: Mutex<Vec<(i32, i32)>> = Mutex::new(Vec::new());

    unsafe extern "system" fn on_message(window: HWND, message: u32, w: WPARAM, l: LPARAM) -> isize {
        if message != WM_PAINT {
            // SAFETY: passes the message on unchanged.
            return unsafe { DefWindowProcW(window, message, w, l) };
        }
        // SAFETY: painting between BeginPaint and EndPaint, with a brush that is deleted after its use.
        unsafe {
            let (mut paint, mut size): (PAINTSTRUCT, RECT) = std::mem::zeroed();
            GetClientRect(window, &mut size);
            let context = BeginPaint(window, &mut paint);
            let fill = |left: i32, top: i32, side: i32, color: u32| {
                let brush = CreateSolidBrush(color);
                FillRect(context, &RECT { left, top, right: left + side, bottom: top + side }, brush);
                DeleteObject(brush);
            };
            // Every 10 pixel square has its own color, so that a picture shows exactly which part it covers.
            for (x, y) in (0..size.bottom).step_by(10).flat_map(|y| (0..size.right).step_by(10).map(move |x| (x, y))) {
                fill(x, y, 10, (x * 255 / size.right.max(1)) as u32 | ((y * 255 / size.bottom.max(1)) as u32) << 8 | 90 << 16);
            }
            for (x, y) in MARKERS.lock().unwrap().iter() {
                fill(*x, *y, 12, 0x00ff_00ff);
            }
            EndPaint(window, &paint);
        }
        0
    }

    pub fn run() {
        if let Ok(report) = std::env::var("FAKE_REPORT") {
            let found = |name: &str| std::env::var(name).unwrap_or("none".into());
            let args: Vec<String> = std::env::args().collect();
            std::fs::write(report, format!("{}\n{}\n{}\n{}", args.join("\n"), std::env::current_dir().unwrap().display(), found("FAKE_KEPT"), found("FAKE_REMOVED"))).unwrap();
        }
        std::thread::spawn(|| {
            std::thread::sleep(std::time::Duration::from_secs(120));
            std::process::exit(0);
        });
        let wide = |text: &str| text.encode_utf16().chain([0]).collect::<Vec<u16>>();
        let (class, title) = (wide("FakeStudio"), wide(&std::env::var("FAKE_TITLE").unwrap_or_default()));
        let size = std::env::var("FAKE_SIZE").ok().and_then(|s| s.split_once('x').and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?))));
        let (left, top, width, height) = size.map_or((-32000, -32000, 10, 10), |(w, h)| (0, 0, w, h));
        // SAFETY: both strings end with a zero and outlive the calls; the structures are plain values.
        unsafe {
            SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2); // as Studio is
            let program = GetModuleHandleW(std::ptr::null());
            RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(on_message), hInstance: program, lpszClassName: class.as_ptr(), ..std::mem::zeroed() });
            // Windows Graphics Capture takes only windows that the taskbar shows.
            let style = if std::env::var_os("FAKE_PLAIN").is_some() { WS_EX_NOACTIVATE | WS_EX_APPWINDOW } else { WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW };
            let window = CreateWindowExW(style, class.as_ptr(), title.as_ptr(), WS_POPUP, left, top, width, height, null_mut(), null_mut(), program, std::ptr::null());
            SetWindowPos(window, HWND_BOTTOM, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW);
            let id = window as usize;
            std::thread::spawn(move || {
                for line in std::io::stdin().lock().lines().map_while(Result::ok) {
                    *MARKERS.lock().unwrap() = line.split_whitespace().filter_map(|p| p.split_once(',').and_then(|(x, y)| Some((x.parse().ok()?, y.parse().ok()?)))).collect();
                    RedrawWindow(id as HWND, std::ptr::null(), null_mut(), RDW_INVALIDATE | RDW_UPDATENOW);
                    GdiFlush();
                    DwmFlush();
                    println!("done");
                }
            });
            let mut message: MSG = std::mem::zeroed();
            while GetMessageW(&mut message, null_mut(), 0, 0) > 0 {
                DispatchMessageW(&message);
            }
        }
    }
}

fn main() {
    #[cfg(windows)]
    window::run();
}
