//! Reads the model file for import_rbxm from a path, a URL or base64 text.

use base64::Engine;
use base64::engine::general_purpose::{GeneralPurpose, GeneralPurposeConfig};
use base64::engine::DecodePaddingMode;
use base64::DecodeError;
use serde_json::{Value, json};
use std::time::Duration;

/// Another session can forward the import over HTTP, which allows less than the Studio socket.
const HTTP_BODY_LIMIT: usize = 50 * 1024 * 1024;
const ENVELOPE_RESERVE: usize = 16 * 1024;

/// How many bytes still fit into one request once they are base64.
fn byte_limit(parent: &str, label: &str) -> Result<usize, String> {
    let metadata = json!({ "base64": "", "parent_path": parent, "source_label": label }).to_string().len();
    match (HTTP_BODY_LIMIT - ENVELOPE_RESERVE).saturating_sub(metadata) {
        0..4 => Err("RBXM import metadata exceeds the transport byte budget.".into()),
        encoded => Ok(encoded / 4 * 3),
    }
}
fn too_large(limit: usize) -> String {
    format!("RBXM input exceeds the {limit}-byte limit after allowing for base64 and transport overhead.")
}

/// The bytes, and a label that says where they came from.
pub async fn read(source: &Value, parent: &str) -> Result<(Vec<u8>, String), String> {
    let given: Vec<(&str, &Value)> = ["path", "url", "base64"].into_iter().filter_map(|k| Some((k, source.get(k)?))).collect();
    let [(kind, Value::String(text))] = given[..] else { return Err("source must contain exactly one string: path, url, or base64".into()) };
    match kind {
        "path" => {
            let path = crate::tools::resolve_path(text);
            let label = path.display().to_string();
            let limit = byte_limit(parent, &label)?;
            Ok((read_file(&path, "RBXM source", |size| if size > limit { Err(too_large(limit)) } else { Ok(()) }).await?, label))
        }
        "url" => Ok((download(text, byte_limit(parent, text)?).await?, text.clone())),
        _ => {
            let bytes = decode(text, byte_limit(parent, "base64(9999999999B)")?)?;
            let label = format!("base64({}B)", bytes.len());
            Ok((bytes, label))
        }
    }
}

/// Reads a regular file after checking its size.
pub async fn read_file(path: &std::path::Path, what: &str, check: impl Fn(usize) -> Result<(), String>) -> Result<Vec<u8>, String> {
    let info = std::fs::metadata(path).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => format!("{what} not found: {}", path.display()),
        _ => format!("{}: {e}", path.display()),
    })?;
    if !info.is_file() {
        return Err(format!("{what} must reference a regular file: {}", path.display()));
    }
    check(info.len() as usize)?;
    let owned = path.to_path_buf();
    let read = tokio::task::spawn_blocking(move || std::fs::read(owned)).await.map_err(|e| e.to_string())?;
    let bytes = read.map_err(|e| format!("{}: {e}", path.display()))?;
    // The file can have grown since its size was read.
    check(bytes.len())?;
    Ok(bytes)
}

fn decode(text: &str, limit: usize) -> Result<Vec<u8>, String> {
    const ANY_PADDING: GeneralPurpose = GeneralPurpose::new(&base64::alphabet::STANDARD, GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent));
    let encoded: String = text.chars().filter(|c| !matches!(c, '\t' | '\n' | '\r' | ' ')).collect();
    if encoded.len() > limit.div_ceil(3) * 4 {
        return Err(too_large(limit));
    }
    if encoded.contains('=') && encoded.len() % 4 != 0 {
        return Err("RBXM base64 must be valid base64.".into());
    }
    let bytes = ANY_PADDING.decode(&encoded).map_err(|e| match e {
        DecodeError::InvalidLastSymbol(..) => "RBXM base64 is not canonical.",
        _ => "RBXM base64 must be valid base64.",
    })?;
    if bytes.len() > limit { Err(too_large(limit)) } else { Ok(bytes) }
}

async fn download(url: &str, limit: usize) -> Result<Vec<u8>, String> {
    let url = reqwest::Url::parse(url).map_err(|_| "Invalid URL".to_string())?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(format!("import_rbxm url must use http(s); got {}:", url.scheme()));
    }
    let failed = |e: reqwest::Error| format!("RBXM download failed: {e}");
    let mut response = crate::web::client().get(url).timeout(Duration::from_secs(30)).send().await.map_err(failed)?;
    if !response.status().is_success() {
        return Err(format!("RBXM download returned HTTP {}", response.status().as_u16()));
    }
    if response.content_length().is_some_and(|size| size > limit as u64) {
        return Err(too_large(limit));
    }
    let mut bytes = vec![];
    // The declared length may be missing or wrong.
    while let Some(chunk) = response.chunk().await.map_err(failed)? {
        bytes.extend_from_slice(&chunk);
        if bytes.len() > limit {
            return Err(too_large(limit));
        }
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_is_strict() {
        assert_eq!(decode("cmJ4\r\nbSE=", 100).unwrap(), b"rbxm!");
        assert_eq!(decode("cmJ4bSE", 100).unwrap(), b"rbxm!");
        assert_eq!(decode("cmJ4bSF=", 100).unwrap_err(), "RBXM base64 is not canonical.");
        for bad in ["cmJ4b", "cm!4", "YQ=", "=YQ="] {
            assert_eq!(decode(bad, 100).unwrap_err(), "RBXM base64 must be valid base64.", "{bad}");
        }
        assert!(decode("cmJ4bSE=", 3).unwrap_err().contains("3-byte limit"));
    }
}
