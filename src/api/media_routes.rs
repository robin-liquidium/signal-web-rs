use std::sync::Arc;

use axum::{
    extract::{Path, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};

use crate::api::{AppState, api_error};

/// Stream an attachment (lazy-downloading from Signal CDN on first access and caching encrypted).
/// Supports HTTP `Range` requests for smooth audio/video playback and neutralizes active HTML/SVG MIME types.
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

    let plaintext = if row.view.downloaded
        && let Some(rel) = &row.local_blob_path
    {
        let full_path = state.config.attachments_dir().join(rel);
        match tokio::fs::read(&full_path).await {
            Ok(enc) => match state.keys.decrypt_blob(attachment_id.as_bytes(), &enc) {
                Ok(pt) => pt,
                Err(_) => match state.engine.download_attachment(attachment_id.clone()).await {
                    Ok(pt) => pt,
                    Err(err) => return api_error(StatusCode::BAD_GATEWAY, err).into_response(),
                },
            },
            Err(_) => match state.engine.download_attachment(attachment_id.clone()).await {
                Ok(pt) => pt,
                Err(err) => return api_error(StatusCode::BAD_GATEWAY, err).into_response(),
            },
        }
    } else {
        match state.engine.download_attachment(attachment_id.clone()).await {
            Ok(pt) => pt,
            Err(err) => return api_error(StatusCode::BAD_GATEWAY, err).into_response(),
        }
    };

    let (safe_ct, force_download) = sanitize_content_type(&row.view.content_type);
    let total_len = plaintext.len();

    let disposition = if force_download {
        let fname = row
            .view
            .file_name
            .as_deref()
            .unwrap_or("attachment.bin")
            .replace(['"', '\r', '\n', '\\'], "_");
        Some(format!("attachment; filename=\"{fname}\""))
    } else {
        None
    };

    if let Some(range_hdr) = headers.get(header::RANGE).and_then(|v| v.to_str().ok())
        && let Some((start, end)) = parse_single_range(range_hdr, total_len)
    {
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
        h.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("private, max-age=86400"),
        );
        if let Some(d) = disposition
            && let Ok(v) = HeaderValue::from_str(&d)
        {
            h.insert(header::CONTENT_DISPOSITION, v);
        }
        return res;
    }

    let mut res = (StatusCode::OK, plaintext).into_response();
    let h = res.headers_mut();
    if let Ok(v) = HeaderValue::from_str(&safe_ct) {
        h.insert(header::CONTENT_TYPE, v);
    }
    h.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=86400"),
    );
    if let Some(d) = disposition
        && let Ok(v) = HeaderValue::from_str(&d)
    {
        h.insert(header::CONTENT_DISPOSITION, v);
    }
    res
}

fn sanitize_content_type(raw: &str) -> (String, bool) {
    let lower = raw.trim().to_ascii_lowercase();
    let inline_safe = matches!(
        lower.as_str(),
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
            | "application/pdf"
    );
    if inline_safe {
        (lower, false)
    } else {
        ("application/octet-stream".to_string(), true)
    }
}

fn parse_single_range(header_val: &str, total: usize) -> Option<(usize, usize)> {
    if total == 0 {
        return None;
    }
    let spec = header_val.strip_prefix("bytes=")?;
    let first = spec.split(',').next()?.trim();
    let (start_s, end_s) = first.split_once('-')?;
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
    fn neutralizes_active_content_types() {
        assert_eq!(sanitize_content_type("image/jpeg"), ("image/jpeg".into(), false));
        assert_eq!(sanitize_content_type("video/mp4"), ("video/mp4".into(), false));
        assert_eq!(sanitize_content_type("audio/ogg"), ("audio/ogg".into(), false));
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
    fn parses_byte_ranges_safely() {
        assert_eq!(parse_single_range("bytes=0-99", 500), Some((0, 99)));
        assert_eq!(parse_single_range("bytes=400-", 500), Some((400, 499)));
        assert_eq!(parse_single_range("bytes=400-9999", 500), Some((400, 499)));
        assert_eq!(parse_single_range("bytes=500-600", 500), None);
        assert_eq!(parse_single_range("bytes=200-100", 500), None);
        assert_eq!(parse_single_range("bytes=0-0", 0), None);
    }
}
