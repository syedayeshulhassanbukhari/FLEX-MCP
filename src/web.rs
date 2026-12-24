//! The HTTPS client for Roblox's web APIs and downloads.

use std::sync::LazyLock;

pub fn client() -> &'static reqwest::Client {
    // A website closes idle connections; one reused at that moment makes the request fail. Node's fetch also stops at 4 seconds.
    static CLIENT: LazyLock<reqwest::Client> = LazyLock::new(|| reqwest::Client::builder().pool_idle_timeout(std::time::Duration::from_secs(4)).build().expect("HTTPS client"));
    &CLIENT
}

/// The address to call. Debug builds can send everything to a stand-in for Roblox, so that tests never change
/// anything real; release builds have no such switch.
pub fn at(url: &str) -> String {
    match std::env::var("ROBLOX_STUDIO_TEST_WEB") {
        Ok(fake) if cfg!(debug_assertions) => url.replacen("https://", &format!("{fake}/"), 1),
        _ => url.into(),
    }
}

/// Percent-encodes text for one part of a URL, as JavaScript's encodeURIComponent does.
pub fn encode(text: &str) -> String {
    let keep = |b: u8| b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b);
    text.bytes().map(|b| if keep(b) { char::from(b).to_string() } else { format!("%{b:02X}") }).collect()
}
pub fn decode(text: &str) -> String {
    let (bytes, mut out, mut at) = (text.as_bytes(), vec![], 0);
    while at < bytes.len() {
        let code = text.get(at + 1..at + 3).filter(|_| bytes[at] == b'%').and_then(|hex| u8::from_str_radix(hex, 16).ok());
        out.push(code.unwrap_or(bytes[at]));
        at += if code.is_some() { 3 } else { 1 };
    }
    String::from_utf8_lossy(&out).into_owned()
}
