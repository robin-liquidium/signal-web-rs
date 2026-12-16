//! Link-and-Sync message history transfer (Signal's `/v1/devices/transfer_archive` + CDN download).

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use presage::libsignal_service::configuration::Endpoint;
use presage::libsignal_service::messagepipe::ServiceCredentials;
use presage::libsignal_service::push_service::{HttpAuthOverride, PushService};
use presage::libsignal_service::utils::TryIntoE164;
use presage::manager::RegistrationData;
use serde::Deserialize;
use tokio::io::AsyncWriteExt;
use tokio::sync::watch;
use tracing::{info, warn};
use zeroize::Zeroize;

/// Query parameter value on `sgnl://linkdevice?...&capabilities=backup5` that causes Signal iOS /
/// Android to prompt the user to transfer message history to this linked device.
pub const LINK_CAPABILITY: &str = "backup5";

const MAX_WAIT: Duration = Duration::from_secs(60 * 60);
const POLL_TIMEOUT: Duration = Duration::from_secs(55);
const MAX_ARCHIVE_BYTES: u64 = 2_000_000_000;
const DOWNLOAD_ATTEMPTS: u32 = 3;
const USER_AGENT: &str = concat!("signal-web-rs/", env!("CARGO_PKG_VERSION"));

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransferArchive {
    Uploaded { cdn: u32, key: String },
    RelinkRequested,
    ContinueWithoutUpload,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum TransferArchiveResponse {
    Uploaded { cdn: u32, key: String },
    Error { error: TransferArchiveError },
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum TransferArchiveError {
    RelinkRequested,
    ContinueWithoutUpload,
}

impl From<TransferArchiveResponse> for TransferArchive {
    fn from(resp: TransferArchiveResponse) -> Self {
        match resp {
            TransferArchiveResponse::Uploaded { cdn, key } => Self::Uploaded { cdn, key },
            TransferArchiveResponse::Error {
                error: TransferArchiveError::RelinkRequested,
            } => Self::RelinkRequested,
            TransferArchiveResponse::Error {
                error: TransferArchiveError::ContinueWithoutUpload,
            } => Self::ContinueWithoutUpload,
        }
    }
}

/// Automatically deletes the temporary encrypted archive file when dropped.
pub struct TempArchiveGuard(pub PathBuf);

impl Drop for TempArchiveGuard {
    fn drop(&mut self) {
        if let Err(err) = std::fs::remove_file(&self.0)
            && err.kind() != std::io::ErrorKind::NotFound
        {
            warn!(error = %err, "failed to clean up temp history archive");
        }
    }
}

/// Sweep any leftover temporary history-transfer files from an earlier crash.
pub fn sweep_stale_transfer_files(data_dir: &Path) {
    let Ok(entries) = std::fs::read_dir(data_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name_s = name.to_string_lossy();
        if name_s.starts_with("history-transfer") {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Construct an identified `PushService` from `presage::manager::RegistrationData`.
pub fn identified_push_service(reg: &RegistrationData) -> Result<PushService> {
    let mut reg_json = serde_json::to_string(reg).context("serialize RegistrationData")?;
    let parsed: serde_json::Value =
        serde_json::from_str(&reg_json).context("parse RegistrationData JSON")?;
    reg_json.zeroize();

    let mut password = parsed
        .get("password")
        .and_then(|v| v.as_str())
        .map(ToOwned::to_owned)
        .context("RegistrationData missing password field")?;

    let phonenumber = (&reg.phone_number)
        .try_into_e164()
        .map_err(|e| anyhow!("invalid registered phone number: {e}"))?;

    let credentials = ServiceCredentials {
        aci: Some(reg.service_ids.aci),
        pni: Some(reg.service_ids.pni),
        phonenumber,
        password: Some(password.clone()),
        device_id: reg.device_id.and_then(|d| d.try_into().ok()),
    };
    password.zeroize();

    Ok(PushService::new(
        reg.signal_servers,
        Some(credentials),
        USER_AGENT,
    ))
}

/// Single long-poll request to `GET /v1/devices/transfer_archive?timeout=<secs>`.
pub async fn poll_transfer_archive_once(
    push_service: &mut PushService,
    timeout: Duration,
) -> Result<Option<TransferArchive>> {
    let secs = timeout.as_secs().clamp(1, 3600);
    let response = push_service
        .request(
            reqwest::Method::GET,
            Endpoint::service(format!("/v1/devices/transfer_archive?timeout={secs}")),
            HttpAuthOverride::NoOverride,
        )
        .map_err(|e| anyhow!("build transfer_archive request: {e}"))?
        .send()
        .await
        .context("send transfer_archive request")?;

    match response.status() {
        reqwest::StatusCode::NO_CONTENT => Ok(None),
        reqwest::StatusCode::OK => {
            // Cap the JSON locator response body (64 KiB) to prevent unbounded memory buffering.
            const MAX_POLL_BODY_BYTES: usize = 64 * 1024;
            if let Some(len) = response.content_length()
                && len > MAX_POLL_BODY_BYTES as u64
            {
                bail!("transfer_archive response exceeds {MAX_POLL_BODY_BYTES} byte limit");
            }
            let mut body = Vec::new();
            let mut resp = response;
            while let Some(chunk) = resp
                .chunk()
                .await
                .context("read transfer_archive chunk")?
            {
                if body.len().saturating_add(chunk.len()) > MAX_POLL_BODY_BYTES {
                    bail!("transfer_archive response exceeds {MAX_POLL_BODY_BYTES} byte limit");
                }
                body.extend_from_slice(&chunk);
            }
            let parsed: TransferArchiveResponse =
                serde_json::from_slice(&body).context("parse transfer_archive JSON")?;
            Ok(Some(parsed.into()))
        }
        reqwest::StatusCode::UNAUTHORIZED | reqwest::StatusCode::FORBIDDEN => {
            bail!("UNAUTHORIZED: linked device credentials were rejected by Signal")
        }
        status => {
            bail!("unexpected transfer_archive HTTP status {status}");
        }
    }
}

/// Long-poll Signal until the phone uploads the history archive, declines, or times out.
pub async fn wait_for_transfer_archive(
    reg: &RegistrationData,
    cancel_rx: &mut watch::Receiver<bool>,
) -> Result<TransferArchive> {
    let mut push_service = identified_push_service(reg)?;
    let started = Instant::now();
    let mut backoff = Duration::from_secs(2);

    info!("waiting for primary device to upload link-and-sync history archive");
    while started.elapsed() < MAX_WAIT {
        if *cancel_rx.borrow() {
            return Ok(TransferArchive::ContinueWithoutUpload);
        }

        let remaining = MAX_WAIT.saturating_sub(started.elapsed());
        if remaining < Duration::from_secs(1) {
            break;
        }
        let poll_for = remaining.min(POLL_TIMEOUT);

        let poll_fut = poll_transfer_archive_once(&mut push_service, poll_for);
        tokio::select! {
            biased;
            changed = cancel_rx.changed() => {
                if changed.is_ok() && *cancel_rx.borrow() {
                    return Ok(TransferArchive::ContinueWithoutUpload);
                }
            }
            res = poll_fut => {
                match res {
                    Ok(None) => {
                        backoff = Duration::from_secs(2);
                        continue;
                    }
                    Ok(Some(archive)) => {
                        match &archive {
                            TransferArchive::Uploaded { cdn, .. } => {
                                info!(waited_secs = started.elapsed().as_secs(), cdn, "received history archive upload locator");
                            }
                            TransferArchive::RelinkRequested => {
                                info!(waited_secs = started.elapsed().as_secs(), "phone requested relink");
                            }
                            TransferArchive::ContinueWithoutUpload => {
                                info!(waited_secs = started.elapsed().as_secs(), "phone continued without history upload");
                            }
                        }
                        return Ok(archive);
                    }
                    Err(err) => {
                        let msg = err.to_string();
                        if msg.contains("UNAUTHORIZED") {
                            return Err(err);
                        }
                        warn!(error = %err, ?backoff, "transfer_archive poll failed; retrying");
                        tokio::select! {
                            _ = tokio::time::sleep(backoff) => {}
                            _ = cancel_rx.changed() => {
                                if *cancel_rx.borrow() {
                                    return Ok(TransferArchive::ContinueWithoutUpload);
                                }
                            }
                        }
                        backoff = (backoff * 2).min(Duration::from_secs(30));
                    }
                }
            }
        }
    }

    bail!("timed out after 60 minutes waiting for phone to upload history archive")
}

/// Stream the encrypted history archive from Signal's CDN to a private `0600` file.
pub async fn download_transfer_archive<F>(
    reg: &RegistrationData,
    cdn: u32,
    cdn_key: &str,
    dest_path: &Path,
    cancel_rx: &mut watch::Receiver<bool>,
    mut on_progress: F,
) -> Result<u64>
where
    F: FnMut(u64, Option<u64>),
{
    let mut last_err = None;
    for attempt in 1..=DOWNLOAD_ATTEMPTS {
        if *cancel_rx.borrow() {
            bail!("history transfer cancelled by user");
        }
        match download_once(reg, cdn, cdn_key, dest_path, cancel_rx, &mut on_progress).await {
            Ok(bytes) => {
                info!(bytes, cdn, "downloaded encrypted history transfer archive");
                return Ok(bytes);
            }
            Err(err) if *cancel_rx.borrow() => return Err(err),
            Err(err) if attempt < DOWNLOAD_ATTEMPTS => {
                warn!(attempt, error = %err, "history archive download failed; retrying");
                last_err = Some(err);
                tokio::time::sleep(Duration::from_secs(3 * u64::from(attempt))).await;
            }
            Err(err) => return Err(err),
        }
    }
    Err(last_err.unwrap_or_else(|| anyhow!("history archive download failed")))
}

async fn download_once<F>(
    reg: &RegistrationData,
    cdn: u32,
    cdn_key: &str,
    dest_path: &Path,
    cancel_rx: &mut watch::Receiver<bool>,
    on_progress: &mut F,
) -> Result<u64>
where
    F: FnMut(u64, Option<u64>),
{
    let push_service = PushService::new(reg.signal_servers, None, USER_AGENT);
    let mut response = push_service
        .request(
            reqwest::Method::GET,
            Endpoint::cdn(cdn, format!("/attachments/{cdn_key}")),
            HttpAuthOverride::Unidentified,
        )
        .map_err(|e| anyhow!("build CDN download request: {e}"))?
        .send()
        .await
        .context("connect to Signal CDN for history archive")?
        .error_for_status()
        .context("Signal CDN returned error status for history archive")?;

    let total = response.content_length();
    if let Some(len) = total
        && len > MAX_ARCHIVE_BYTES
    {
        bail!("history archive exceeds safety limit ({len} bytes > {MAX_ARCHIVE_BYTES})");
    }

    let mut open_opts = tokio::fs::OpenOptions::new();
    open_opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    open_opts.mode(0o600);
    let mut file = open_opts
        .open(dest_path)
        .await
        .with_context(|| format!("create private archive file {}", dest_path.display()))?;

    let mut downloaded: u64 = 0;
    let mut last_report: u64 = 0;
    loop {
        if *cancel_rx.borrow() {
            bail!("history transfer cancelled by user");
        }
        let chunk_opt = tokio::select! {
            biased;
            changed = cancel_rx.changed() => {
                if changed.is_ok() && *cancel_rx.borrow() {
                    bail!("history transfer cancelled by user");
                }
                continue;
            }
            c = response.chunk() => c.context("read history archive chunk")?,
        };
        let Some(chunk) = chunk_opt else { break };
        downloaded += chunk.len() as u64;
        if downloaded > MAX_ARCHIVE_BYTES {
            bail!("history archive exceeded safety limit during download");
        }
        file.write_all(&chunk).await.context("write archive chunk")?;
        if downloaded.saturating_sub(last_report) >= 256 * 1024 {
            last_report = downloaded;
            on_progress(downloaded, total);
        }
    }
    file.flush().await?;
    on_progress(downloaded, total);
    Ok(downloaded)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_all_transfer_archive_responses() {
        let uploaded: TransferArchive =
            serde_json::from_str::<TransferArchiveResponse>(r#"{"cdn":3,"key":"abc-_123"}"#)
                .unwrap()
                .into();
        assert_eq!(
            uploaded,
            TransferArchive::Uploaded {
                cdn: 3,
                key: "abc-_123".into(),
            }
        );

        let relink: TransferArchive = serde_json::from_str::<TransferArchiveResponse>(
            r#"{"error":"RELINK_REQUESTED"}"#,
        )
        .unwrap()
        .into();
        assert_eq!(relink, TransferArchive::RelinkRequested);

        let cont: TransferArchive = serde_json::from_str::<TransferArchiveResponse>(
            r#"{"error":"CONTINUE_WITHOUT_UPLOAD"}"#,
        )
        .unwrap()
        .into();
        assert_eq!(cont, TransferArchive::ContinueWithoutUpload);
    }
}
