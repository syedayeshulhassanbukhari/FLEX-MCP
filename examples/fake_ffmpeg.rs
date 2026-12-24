//! For tests/capture.mjs: answers like FFmpeg, without recording anything. It appends its arguments to FAKE_LOG.
//! FAKE_VIEW=40,50,640,360 is where a 900x600 frame shows the viewport markers. Words in FAKE_FFMPEG change what it does.

use std::io::{Read, Write};
use std::time::{Duration, Instant};

fn fail(message: &str, code: i32) -> ! {
    eprintln!("{message}");
    std::process::exit(code);
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let line = args.join(" ");
    let mode = std::env::var("FAKE_FFMPEG").unwrap_or_default();
    let is = |word: &str| mode.split(' ').any(|w| w == word);
    if let Ok(log) = std::env::var("FAKE_LOG") {
        let mut log = std::fs::OpenOptions::new().create(true).append(true).open(log).unwrap();
        log.write_all(format!("{} {line}\n", std::process::id()).as_bytes()).unwrap();
    }
    let gfx = line.contains("gfxcapture=");
    let last = args.last().cloned().unwrap_or_default();
    if line.contains("filter=gfxcapture") {
        println!("{}", if is("no-gfx") { "Unknown filter 'gfxcapture'." } else { "Filter gfxcapture\n  Capture windows" });
    } else if line.contains("demuxer=gdigrab") {
        println!("{}", if is("no-gdi") { "Unknown format 'gdigrab'." } else { "Demuxer gdigrab [GDI API Windows frame grabber]:" });
    } else if line.contains("-encoders") {
        println!("Encoders:\n V..... = Video\n ------");
        for name in ["libx264", "h264_mf", "mpeg4"].iter().filter(|name| !is(&format!("no-{name}"))) {
            println!(" V....D {name}              an encoder");
        }
    } else if line.ends_with("-f rawvideo -") {
        if is("no-frame") || (gfx && is("gfx-fails")) {
            fail("[Parsed_gfxcapture_0 @ 0000021f] Failed to set up capture\nStream mapping:\n[Parsed_gfxcapture_0 @ 0000021f] Failed to set up capture\nError opening output files: Generic error", -22);
        }
        let (width, height) = (900usize, 600usize);
        let mut frame: Vec<u8> = (0..width * height).flat_map(|i| [(i % width * 255 / width) as u8, (i / width * 255 / height) as u8, 90, 255]).collect();
        let view: Vec<usize> = std::env::var("FAKE_VIEW").unwrap_or("40,50,640,360".into()).split(',').map(|n| n.parse().unwrap()).collect();
        let (left, top, right, bottom) = (view[0], view[1], view[0] + view[2] - 12, view[1] + view[3] - 12);
        if !is("no-markers") && !(gfx && is("gfx-blind")) {
            for (x, y) in [(left, top), (right, top), (left, bottom), (right, bottom)].into_iter().flat_map(|(x, y)| (0..144).map(move |i| (x + i % 12, y + i / 12))) {
                frame[(y * width + x) * 4..][..3].copy_from_slice(&[255, 0, 255]);
            }
        }
        eprintln!("Output #0, rawvideo, to 'pipe:':\n  Stream #0:0: Video: rawvideo (RGBA / 0x41424752), rgba(pc, gbr/unknown/unknown, progressive), {width}x{height}, q=2-31, 30 fps");
        let sent = if is("empty-frame") { 0 } else if is("half-frame") { frame.len() / 2 } else { frame.len() };
        let _ = std::io::stdout().write_all(&frame[..sent]);
    } else if line.contains("image2pipe") {
        if is("no-sheet") {
            fail("", 1);
        }
        let size = if is("big-sheet") { 40 * 1024 * 1024 } else { 9 };
        let _ = std::io::stdout().write_all(&b"sheet-jpg".repeat(size / 9 + 1)[..size]);
    } else if last.to_lowercase().ends_with(".mp4") && !line.starts_with("-hide_banner -i ") {
        if is("dies") {
            fail("[in#0 @ 0x1f] Cannot open the window\nError opening input: Invalid argument", -22);
        }
        if is("ends") {
            return;
        }
        let limit = Duration::from_millis(if is("limit") { 1200 } else { 60_000 });
        let (started, (told, stop)) = (Instant::now(), std::sync::mpsc::channel());
        std::thread::spawn(move || {
            let mut key = [0];
            // At the end of its input FFmpeg goes on, as this does.
            if std::io::stdin().read(&mut key).is_ok_and(|n| n == 1 && key == *b"q") {
                let _ = told.send(());
            } else {
                std::thread::sleep(Duration::from_secs(120));
            }
        });
        let _ = stop.recv_timeout(limit);
        if is("hangs") {
            std::thread::sleep(limit.saturating_sub(started.elapsed()));
        }
        if is("breaks") {
            fail("av_interleaved_write_frame(): No space left on device", -28);
        }
        std::fs::write(&last, "a video").unwrap();
    } else if std::fs::read(&last).is_ok_and(|file| file == b"a video") {
        fail(&format!("Input #0, mov,mp4,m4a, from '{last}':\n  Duration: 00:00:05.03, start: 0.000000, bitrate: 1 kb/s\n  Stream #0:0[0x1](und): Video: h264 (High) (avc1 / 0x31637661), yuv420p(progressive), 640x360, 1 kb/s, 30 fps\nAt least one output file must be specified"), 1);
    } else {
        fail(&format!("[in#0 @ 0000021f] Error opening input: No such file or directory\nError opening input file {last}.\nError opening input files: No such file or directory"), -2);
    }
}
