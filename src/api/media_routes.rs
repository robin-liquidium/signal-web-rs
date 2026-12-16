use std::sync::Arc;

use axum::{
    extract::{Path, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};

use crate::api::{AppState, api_error};

/// Stream an attachment (lazy-downloading from Signal CDN on first access and caching encrypted).
/// Enforces parent deletion/expiration tombstones, RFC 5987 filenames, `no-store`, and HTTP `Range`.
pub async fn get_attachment(
    State(state): State<Arc<AppState>>,
    Path(attachment_id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let row = match state.db.get_attachment(&attachment_id).await {
        Ok(Some(r)) => r,
        Ok(None) => return api_error(StatusCode::NOT_FOUND, "attachment not found").into_response(),
        Err(err) => return api_error(StatusCode::INTERNAL_SERVER_ERROR, err).into_response(),
    };

    if row.parent_deleted || row.parent_expired {
        return api_error(StatusCode::NOT_FOUND, "attachment is no longer available")
            .into_response();
    }

    let plaintext = if row.view.downloaded
        && let Some(rel) = &row.local_blob_path
    {
        let full_path = state.config.attachments_dir().join(rel);
        match tokio::fs::read(&full_path).await {
            Ok(enc) => match state.keys.decrypt_blob(attachment_id.as_bytes(), &enc) {
                Ok(pt) => pt,
                Err(_) => match state.engine.download_attachment(&attachment_id, true).await {
                    Ok(pt) => pt,
                    Err(err) => return api_error(StatusCode::BAD_GATEWAY, err).into_response(),
                },
            },
            Err(_) => match state.engine.download_attachment(&attachment_id, true).await {
                Ok(pt) => pt,
                Err(err) => return api_error(StatusCode::BAD_GATEWAY, err).into_response(),
            },
        }
    } else {
        match state.engine.download_attachment(&attachment_id, false).await {
            Ok(pt) => pt,
            Err(err) => return api_error(StatusCode::BAD_GATEWAY, err).into_response(),
        }
    };

    let (safe_ct, force_download) = sanitize_content_type(&row.view.content_type);
    let total_len = plaintext.len();

    let disposition = if force_download {
        Some(build_attachment_disposition(row.view.file_name.as_deref()))
    } else {
        None
    };

    if let Some(range_hdr) = headers.get(header::RANGE).and_then(|v| v.to_str().ok()) {
        match parse_single_range(range_hdr, total_len) {
            Some((start, end)) => {
                let slice = plaintext[start..=end].to_vec();
                let mut res = (StatusCode::PARTIAL_CONTENT, slice).into_response();
                let h = res.headers_mut();
                if let Ok(v) = HeaderValue::from_str(&safe_ct) {
                    h.insert(header::CONTENT_TYPE, v);
                }
                h.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
                if let Ok(v) = HeaderValue::from_str(&format!("bytes {start}-{end}/{total_len}")) {
                    h.insert(header::CONTENT_RANGE, v);
                }
                h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
                if let Some(d) = disposition
                    && let Ok(v) = HeaderValue::from_str(&d)
                {
                    h.insert(header::CONTENT_DISPOSITION, v);
                }
                return res;
            }
            None => {
                let mut res = StatusCode::RANGE_NOT_SATISFIABLE.into_response();
                if let Ok(v) = HeaderValue::from_str(&format!("bytes */{total_len}")) {
                    res.headers_mut().insert(header::CONTENT_RANGE, v);
                }
                return res;
            }
        }
    }

    let mut res = (StatusCode::OK, plaintext).into_response();
    let h = res.headers_mut();
    if let Ok(v) = HeaderValue::from_str(&safe_ct) {
        h.insert(header::CONTENT_TYPE, v);
    }
    h.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    if let Some(d) = disposition
        && let Ok(v) = HeaderValue::from_str(&d)
    {
        h.insert(header::CONTENT_DISPOSITION, v);
    }
    res
}

/// Serve a contact or group profile picture (lazily fetched from Signal and cached encrypted).
/// Sniffs safe raster image magic bytes only; returns 404 when no avatar exists.
pub async fn get_conversation_avatar(
    State(state): State<Arc<AppState>>,
    Path(conversation_id): Path<String>,
) -> Response {
    match state.engine.get_conversation_avatar(&conversation_id).await {
        Ok(Some(bytes)) => {
            let Some(mime) = detect_safe_image_mime(&bytes) else {
                return StatusCode::NOT_FOUND.into_response();
            };
            let mut res = (StatusCode::OK, bytes).into_response();
            let h = res.headers_mut();
            h.insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
            h.insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static("private, no-store"),
            );
            res
        }
        Ok(None) => StatusCode::NOT_FOUND.into_response(),
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    }
}

pub fn detect_safe_image_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() >= 3 && bytes[0] == 0xFF && bytes[1] == 0xD8 && bytes[2] == 0xFF {
        return Some("image/jpeg");
    }
    if bytes.len() >= 8 && &bytes[..8] == b"\x89PNG\r\n\x1A\n" {
        return Some("image/png");
    }
    if bytes.len() >= 6 && (&bytes[..6] == b"GIF87a" || &bytes[..6] == b"GIF89a") {
        return Some("image/gif");
    }
    if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    None
}

fn sanitize_content_type(raw: &str) -> (String, bool) {
    // Strip MIME parameters (e.g. `audio/ogg; codecs=opus` -> `audio/ogg`) before allowlisting.
    let base = raw
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let inline_safe = matches!(
        base.as_str(),
        "image/jpeg"
            | "image/png"
            | "image/gif"
            | "image/webp"
            | "image/avif"
            | "video/mp4"
            | "video/webm"
            | "audio/mpeg"
            | "audio/mp4"
            | "audio/aac"
            | "audio/ogg"
            | "audio/webm"
            | "audio/wav"
    );
    if inline_safe {
        (base, false)
    } else {
        ("application/octet-stream".to_string(), true)
    }
}

/// Builds an always-ASCII-valid `Content-Disposition: attachment` header with RFC 5987 UTF-8 `filename*`.
fn build_attachment_disposition(file_name: Option<&str>) -> String {
    let raw = file_name.unwrap_or("attachment.bin");
    let ascii_fallback: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ' ') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let fallback = if ascii_fallback.trim().is_empty() {
        "attachment.bin"
    } else {
        ascii_fallback.trim()
    };

    let mut pct_encoded = String::new();
    for b in raw.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_') {
            pct_encoded.push(*b as char);
        } else {
            pct_encoded.push_str(&format!("%{b:02X}"));
        }
    }
    format!("attachment; filename=\"{fallback}\"; filename*=UTF-8''{pct_encoded}")
}

fn parse_single_range(header_val: &str, total: usize) -> Option<(usize, usize)> {
    if total == 0 {
        return None;
    }
    let spec = header_val.strip_prefix("bytes=")?;
    let first = spec.split(',').next()?.trim();
    let (start_s, end_s) = first.split_once('-')?;
    if start_s.is_empty() {
        // Suffix range: bytes=-N
        let suffix: usize = end_s.parse().ok()?;
        if suffix == 0 {
            return None;
        }
        let start = total.saturating_sub(suffix);
        return Some((start, total - 1));
    }
    let start: usize = start_s.parse().ok()?;
    if start >= total {
        return None;
    }
    let end = if end_s.is_empty() {
        total - 1
    } else {
        end_s.parse::<usize>().ok()?.min(total - 1)
    };
    if start > end {
        return None;
    }
    Some((start, end))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn neutralizes_active_content_types_and_preserves_voice_notes() {
        assert_eq!(sanitize_content_type("image/jpeg"), ("image/jpeg".into(), false));
        assert_eq!(
            sanitize_content_type("audio/ogg; codecs=opus"),
            ("audio/ogg".into(), false)
        );
        assert_eq!(
            sanitize_content_type("application/pdf"),
            ("application/octet-stream".into(), true)
        );
        assert_eq!(
            sanitize_content_type("image/svg+xml"),
            ("application/octet-stream".into(), true)
        );
        assert_eq!(
            sanitize_content_type("text/html; charset=utf-8"),
            ("application/octet-stream".into(), true)
        );
    }

    #[test]
    fn encodes_non_ascii_disposition_cleanly() {
        let hdr = build_attachment_disposition(Some("résumé 🚀.pdf"));
        assert!(HeaderValue::from_str(&hdr).is_ok());
        assert!(hdr.starts_with("attachment; filename=\""));
        assert!(hdr.contains("filename*=UTF-8''"));
    }

    #[test]
    fn parses_byte_ranges_including_suffix() {
        assert_eq!(parse_single_range("bytes=0-99", 500), Some((0, 99)));
        assert_eq!(parse_single_range("bytes=400-", 500), Some((400, 499)));
        assert_eq!(parse_single_range("bytes=-50", 500), Some((450, 499)));
        assert_eq!(parse_single_range("bytes=400-9999", 500), Some((400, 499)));
        assert_eq!(parse_single_range("bytes=500-600", 500), None);
        assert_eq!(parse_single_range("bytes=200-100", 500), None);
        assert_eq!(parse_single_range("bytes=0-0", 0), None);
    }
}
