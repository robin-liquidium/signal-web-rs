pub mod importer;
pub mod transfer;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine;
use futures::{AsyncReadExt, StreamExt, channel::oneshot as futures_oneshot, future, pin_mut};
use presage::libsignal_service::attachment_cipher::decrypt_in_place;
use presage::libsignal_service::content::{Content, ContentBody, DataMessage, GroupContextV2};
use presage::libsignal_service::protocol::ServiceId;
use presage::libsignal_service::sender::AttachmentSpec;
use presage::libsignal_service::zkgroup::profiles::ProfileKey;
use presage::manager::RegistrationData;
use presage::model::identity::OnNewIdentity;
use presage::model::messages::Received;
use presage::proto::{
    AttachmentPointer, EditMessage, ReceiptMessage, TypingMessage, data_message, receipt_message,
    sync_message, typing_message,
};
use presage::store::{ContentsStore, StateStore, Store as _};
use presage::Manager;
use presage_store_sqlite::SqliteStore;
use qrcode::QrCode;
use qrcode::render::svg;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tokio::sync::{Mutex, Notify, RwLock, Semaphore, broadcast, mpsc, oneshot, watch};
use tracing::{debug, error, info, warn};
use uuid::Uuid;

use crate::auth::RevocationEvent;
use crate::config::Config;
use crate::crypto::{MasterKeys, ensure_private_dir, write_private_file_atomic};
use crate::db::{
    AppStore, ContactRecord, ConversationRecord, MessageView, NewAttachment, NewMessage,
    deterministic_attachment_id, group_conversation_id, make_message_id, now_ms,
};
use crate::events::{DeviceStatus, HistoryTransferPhase, LinkState, ServerEvent};
use crate::signal::importer::{
    SerializableAttachmentPointer, derive_group_v2_id_hex, import_archive_file,
};
use crate::signal::transfer::{
    LINK_CAPABILITY, TempArchiveGuard, TransferArchive, download_transfer_archive,
    identified_push_service, sweep_stale_transfer_files, wait_for_transfer_archive,
};

const MAX_ATTACHMENT_DOWNLOAD_BYTES: usize = 100 * 1024 * 1024; // 100 MiB cap
const STORAGE_SYNC_MIN_INTERVAL: Duration = Duration::from_secs(10 * 60);

#[derive(Debug)]
pub struct StagedUpload {
    pub content_type: String,
    pub file_name: Option<String>,
    pub bytes: Vec<u8>,
}

pub enum EngineCommand {
    StartLink {
        device_name: Option<String>,
        reply: oneshot::Sender<Result<()>>,
    },
    CancelLink {
        reply: oneshot::Sender<Result<()>>,
    },
    SkipHistoryTransfer {
        reply: oneshot::Sender<Result<()>>,
    },
    SyncStorage {
        reply: oneshot::Sender<Result<(usize, usize)>>,
    },
    SendMessage {
        conversation_id: String,
        body: Option<String>,
        quote_timestamp_ms: Option<i64>,
        quote_author_aci: Option<String>,
        quote_text: Option<String>,
        uploads: Vec<StagedUpload>,
        reply: oneshot::Sender<Result<MessageView>>,
    },
    SendReaction {
        conversation_id: String,
        target_author_aci: String,
        target_timestamp_ms: i64,
        emoji: String,
        remove: bool,
        reply: oneshot::Sender<Result<()>>,
    },
    EditMessage {
        conversation_id: String,
        target_timestamp_ms: i64,
        new_body: String,
        reply: oneshot::Sender<Result<MessageView>>,
    },
    DeleteMessage {
        conversation_id: String,
        target_timestamp_ms: i64,
        reply: oneshot::Sender<Result<()>>,
    },
    SendReadReceipt {
        sender_aci: String,
        timestamps: Vec<u64>,
        reply: oneshot::Sender<Result<()>>,
    },
    SendTyping {
        conversation_id: String,
        started: bool,
        reply: oneshot::Sender<Result<()>>,
    },
    StartChat {
        identifier: String,
        reply: oneshot::Sender<Result<ConversationRecord>>,
    },
    FetchAvatar {
        conversation_id: String,
        reply: oneshot::Sender<Result<Option<Vec<u8>>>>,
    },
    Unlink {
        force: bool,
        reply: oneshot::Sender<Result<()>>,
    },
    Shutdown,
}

#[derive(Clone)]
pub struct SignalEngineHandle {
    cmd_tx: mpsc::Sender<EngineCommand>,
    status: Arc<RwLock<DeviceStatus>>,
    reg_snapshot: Arc<RwLock<Option<RegistrationData>>>,
    events_tx: broadcast::Sender<ServerEvent>,
    alive: Arc<AtomicBool>,
    join_handle: Arc<Mutex<Option<std::thread::JoinHandle<()>>>>,
    download_sem: Arc<Semaphore>,
    inflight_downloads: Arc<Mutex<HashMap<String, Arc<Notify>>>>,
    avatar_sem: Arc<Semaphore>,
    inflight_avatars: Arc<Mutex<HashMap<String, Arc<Notify>>>>,
    avatar_miss_cache: Arc<Mutex<HashMap<String, Instant>>>,
    config: Config,
    keys: MasterKeys,
    app_db: AppStore,
}

impl SignalEngineHandle {
    pub fn spawn(
        config: Config,
        keys: MasterKeys,
        app_db: AppStore,
        events_tx: broadcast::Sender<ServerEvent>,
        revocation_tx: broadcast::Sender<RevocationEvent>,
    ) -> Result<Self> {
        sweep_stale_transfer_files(&config.data_dir);

        let (cmd_tx, cmd_rx) = mpsc::channel(128);
        let status = Arc::new(RwLock::new(DeviceStatus {
            state: LinkState::Unlinked,
            linked: false,
            phone_number: None,
            aci: None,
            device_name: Some(config.device_name.clone()),
            device_id: None,
            qr_svg: None,
            qr_url: None,
            history_transfer: HistoryTransferPhase::Idle,
            last_error: None,
        }));
        let reg_snapshot = Arc::new(RwLock::new(None));
        let alive = Arc::new(AtomicBool::new(true));

        let status_clone = status.clone();
        let reg_clone = reg_snapshot.clone();
        let events_clone = events_tx.clone();
        let rev_clone = revocation_tx;
        let alive_clone = alive.clone();
        let cfg_clone = config.clone();
        let keys_clone = keys.clone();
        let db_clone = app_db.clone();

        let jh = std::thread::Builder::new()
            .name("signal-engine".to_string())
            .stack_size(8 * 1024 * 1024)
            .spawn(move || {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("build signal-engine Tokio runtime");
                let local = tokio::task::LocalSet::new();
                local.block_on(&rt, async move {
                    run_engine_loop(
                        cfg_clone,
                        keys_clone,
                        db_clone,
                        status_clone,
                        reg_clone,
                        events_clone,
                        rev_clone,
                        cmd_rx,
                    )
                    .await;
                });
                alive_clone.store(false, Ordering::SeqCst);
            })
            .context("spawn signal-engine thread")?;

        Ok(Self {
            cmd_tx,
            status,
            reg_snapshot,
            events_tx,
            alive,
            join_handle: Arc::new(Mutex::new(Some(jh))),
            download_sem: Arc::new(Semaphore::new(4)),
            inflight_downloads: Arc::new(Mutex::new(HashMap::new())),
            avatar_sem: Arc::new(Semaphore::new(2)),
            inflight_avatars: Arc::new(Mutex::new(HashMap::new())),
            avatar_miss_cache: Arc::new(Mutex::new(HashMap::new())),
            config,
            keys,
            app_db,
        })
    }

    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }

    pub async fn status(&self) -> DeviceStatus {
        self.status.read().await.clone()
    }

    pub fn subscribe(&self) -> broadcast::Receiver<ServerEvent> {
        self.events_tx.subscribe()
    }

    pub fn broadcast_event(&self, event: ServerEvent) {
        let _ = self.events_tx.send(event);
    }

    pub async fn start_link(&self, device_name: Option<String>) -> Result<()> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(EngineCommand::StartLink {
                device_name,
                reply: tx,
            })
            .await
            .map_err(|_| anyhow!("signal engine stopped"))?;
        rx.await.map_err(|_| anyhow!("signal engine dropped reply"))?
    }

    pub async fn cancel_link(&self) -> Result<()> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(EngineCommand::CancelLink { reply: tx })
            .await
            .map_err(|_| anyhow!("signal engine stopped"))?;
        rx.await.map_err(|_| anyhow!("signal engine dropped reply"))?
    }

    pub async fn skip_history_transfer(&self) -> Result<()> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(EngineCommand::SkipHistoryTransfer { reply: tx })
            .await
            .map_err(|_| anyhow!("signal engine stopped"))?;
        rx.await.map_err(|_| anyhow!("signal engine dropped reply"))?
    }

    pub async fn sync_storage(&self) -> Result<(usize, usize)> {
        self.avatar_miss_cache.lock().await.clear();
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(EngineCommand::SyncStorage { reply: tx })
            .await
            .map_err(|_| anyhow!("signal engine stopped"))?;
        rx.await.map_err(|_| anyhow!("signal engine dropped reply"))?
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn send_message(
        &self,
        conversation_id: String,
        body: Option<String>,
        quote_timestamp_ms: Option<i64>,
        quote_author_aci: Option<String>,
        quote_text: Option<String>,
        uploads: Vec<StagedUpload>,
    ) -> Result<MessageView> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(EngineCommand::SendMessage {
                conversation_id,
                body,
                quote_timestamp_ms,
                quote_author_aci,
                quote_text,
                uploads,
                reply: tx,
            })
            .await
            .map_err(|_| anyhow!("signal engine stopped"))?;
        rx.await.map_err(|_| anyhow!("signal engine dropped reply"))?
    }

    pub async fn send_reaction(
        &self,
        conversation_id: String,
        target_author_aci: String,
        target_timestamp_ms: i64,
        emoji: String,
        remove: bool,
    ) -> Result<()> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(EngineCommand::SendReaction {
                conversation_id,
                target_author_aci,
                target_timestamp_ms,
                emoji,
                remove,
                reply: tx,
            })
            .await
            .map_err(|_| anyhow!("signal engine stopped"))?;
        rx.await.map_err(|_| anyhow!("signal engine dropped reply"))?
    }

    pub async fn edit_message(
        &self,
        conversation_id: String,
        target_timestamp_ms: i64,
        new_body: String,
    ) -> Result<MessageView> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(EngineCommand::EditMessage {
                conversation_id,
                target_timestamp_ms,
                new_body,
                reply: tx,
            })
            .await
            .map_err(|_| anyhow!("signal engine stopped"))?;
        rx.await.map_err(|_| anyhow!("signal engine dropped reply"))?
    }

    pub async fn delete_message(
        &self,
        conversation_id: String,
        target_timestamp_ms: i64,
    ) -> Result<()> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(EngineCommand::DeleteMessage {
                conversation_id,
                target_timestamp_ms,
                reply: tx,
            })
            .await
            .map_err(|_| anyhow!("signal engine stopped"))?;
        rx.await.map_err(|_| anyhow!("signal engine dropped reply"))?
    }

    pub async fn send_read_receipt(&self, sender_aci: String, timestamps: Vec<u64>) -> Result<()> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(EngineCommand::SendReadReceipt {
                sender_aci,
                timestamps,
                reply: tx,
            })
            .await
            .map_err(|_| anyhow!("signal engine stopped"))?;
        rx.await.map_err(|_| anyhow!("signal engine dropped reply"))?
    }

    pub async fn send_typing(&self, conversation_id: String, started: bool) -> Result<()> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(EngineCommand::SendTyping {
                conversation_id,
                started,
                reply: tx,
            })
            .await
            .map_err(|_| anyhow!("signal engine stopped"))?;
        rx.await.map_err(|_| anyhow!("signal engine dropped reply"))?
    }

    pub async fn start_chat(&self, identifier: String) -> Result<ConversationRecord> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(EngineCommand::StartChat {
                identifier,
                reply: tx,
            })
            .await
            .map_err(|_| anyhow!("signal engine stopped"))?;
        rx.await.map_err(|_| anyhow!("signal engine dropped reply"))?
    }

    pub async fn unlink(&self, force: bool) -> Result<()> {
        self.avatar_miss_cache.lock().await.clear();
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(EngineCommand::Unlink { force, reply: tx })
            .await
            .map_err(|_| anyhow!("signal engine stopped"))?;
        rx.await.map_err(|_| anyhow!("signal engine dropped reply"))?
    }

    /// Lazily fetch a contact or group profile picture and cache it encrypted on disk.
    /// Bounded concurrency (2 permits) and in-flight deduplication keep peak memory low.
    pub async fn get_conversation_avatar(&self, conversation_id: &str) -> Result<Option<Vec<u8>>> {
        if self.app_db.get_conversation(conversation_id).await?.is_none() {
            return Ok(None);
        }

        let cache_key = avatar_cache_key(conversation_id);
        let cache_path = self.config.avatars_dir().join(format!("{cache_key}.enc"));
        let aad = format!("avatar:{conversation_id}");

        if let Ok(enc) = tokio::fs::read(&cache_path).await
            && let Ok(pt) = self.keys.decrypt_blob(aad.as_bytes(), &enc)
        {
            return Ok(Some(pt));
        }

        {
            let mut misses = self.avatar_miss_cache.lock().await;
            if let Some(ts) = misses.get(conversation_id) {
                if ts.elapsed() < Duration::from_secs(15 * 60) {
                    return Ok(None);
                }
                misses.remove(conversation_id);
            }
        }

        let waiter: Option<Arc<Notify>> = {
            let mut map = self.inflight_avatars.lock().await;
            if let Some(existing) = map.get(conversation_id) {
                Some(existing.clone())
            } else {
                map.insert(conversation_id.to_string(), Arc::new(Notify::new()));
                None
            }
        };
        if let Some(notify) = waiter {
            notify.notified().await;
            if let Ok(enc) = tokio::fs::read(&cache_path).await
                && let Ok(pt) = self.keys.decrypt_blob(aad.as_bytes(), &enc)
            {
                return Ok(Some(pt));
            }
            return Ok(None);
        }

        let result = self
            .fetch_and_cache_avatar(conversation_id, &cache_path, aad.as_bytes())
            .await;

        let notify = self.inflight_avatars.lock().await.remove(conversation_id);
        if let Some(n) = notify {
            n.notify_waiters();
        }
        result
    }

    async fn fetch_and_cache_avatar(
        &self,
        conversation_id: &str,
        cache_path: &std::path::Path,
        aad: &[u8],
    ) -> Result<Option<Vec<u8>>> {
        let _permit = self
            .avatar_sem
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| anyhow!("avatar semaphore closed"))?;

        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(EngineCommand::FetchAvatar {
                conversation_id: conversation_id.to_string(),
                reply: tx,
            })
            .await
            .map_err(|_| anyhow!("signal engine stopped"))?;

        let fetched = tokio::time::timeout(Duration::from_secs(20), rx)
            .await
            .map_err(|_| anyhow!("avatar fetch timed out"))?
            .map_err(|_| anyhow!("signal engine dropped avatar reply"))??;

        let Some(bytes) = fetched else {
            let mut misses = self.avatar_miss_cache.lock().await;
            if misses.len() >= 2000 {
                misses.clear();
            }
            misses.insert(conversation_id.to_string(), Instant::now());
            return Ok(None);
        };

        if bytes.is_empty()
            || bytes.len() > 10 * 1024 * 1024
            || crate::api::media_routes::detect_safe_image_mime(&bytes).is_none()
        {
            let mut misses = self.avatar_miss_cache.lock().await;
            if misses.len() >= 2000 {
                misses.clear();
            }
            misses.insert(conversation_id.to_string(), Instant::now());
            return Ok(None);
        }

        let enc = self.keys.encrypt_blob(aad, &bytes)?;
        let path_clone = cache_path.to_path_buf();
        let _ = tokio::task::spawn_blocking(move || write_private_file_atomic(&path_clone, &enc))
            .await;

        Ok(Some(bytes))
    }

    /// Decoupled CDN attachment downloader: runs off the Signal protocol thread with bounded
    /// concurrency, in-flight deduplication, 100 MiB cap, and supports BOTH `encryptedDigest`
    /// and history-transferred `plaintextHash` verification.
    pub async fn download_attachment(
        &self,
        attachment_id: &str,
        force_redownload: bool,
    ) -> Result<Vec<u8>> {
        // Deduplicate concurrent browser requests for the same attachment.
        let waiter: Option<Arc<Notify>> = {
            let mut map = self.inflight_downloads.lock().await;
            if let Some(existing) = map.get(attachment_id) {
                Some(existing.clone())
            } else {
                map.insert(attachment_id.to_string(), Arc::new(Notify::new()));
                None
            }
        };
        if let Some(notify) = waiter {
            notify.notified().await;
            return self.read_cached_attachment(attachment_id).await;
        }

        let result = self
            .download_attachment_inner(attachment_id, force_redownload)
            .await;

        let notify = self.inflight_downloads.lock().await.remove(attachment_id);
        if let Some(n) = notify {
            n.notify_waiters();
        }
        result
    }

    async fn read_cached_attachment(&self, attachment_id: &str) -> Result<Vec<u8>> {
        let row = self
            .app_db
            .get_attachment(attachment_id)
            .await?
            .ok_or_else(|| anyhow!("attachment not found"))?;
        if row.parent_deleted || row.parent_expired {
            bail!("attachment is no longer available");
        }
        if row.view.downloaded
            && let Some(rel) = &row.local_blob_path
        {
            let full = self.config.attachments_dir().join(rel);
            let enc = tokio::fs::read(&full).await?;
            return self.keys.decrypt_blob(attachment_id.as_bytes(), &enc);
        }
        bail!("attachment cache unavailable")
    }

    async fn download_attachment_inner(
        &self,
        attachment_id: &str,
        force_redownload: bool,
    ) -> Result<Vec<u8>> {
        let row = self
            .app_db
            .get_attachment(attachment_id)
            .await?
            .ok_or_else(|| anyhow!("attachment not found"))?;
        if row.parent_deleted || row.parent_expired {
            bail!("attachment is no longer available");
        }

        if !force_redownload
            && row.view.downloaded
            && let Some(rel) = &row.local_blob_path
        {
            let full = self.config.attachments_dir().join(rel);
            if let Ok(enc) = tokio::fs::read(&full).await
                && let Ok(pt) = self.keys.decrypt_blob(attachment_id.as_bytes(), &enc)
            {
                return Ok(pt);
            }
        }

        let ptr_json = row
            .pointer_json
            .as_deref()
            .ok_or_else(|| anyhow!("attachment has no Signal CDN pointer (likely older than 45 days)"))?;
        let ser_ptr: SerializableAttachmentPointer = serde_json::from_str(ptr_json)?;
        let proto_ptr = ser_ptr.to_proto()?;
        let key_bytes = proto_ptr
            .key
            .as_deref()
            .ok_or_else(|| anyhow!("attachment pointer missing key"))?;
        let key_arr: [u8; 64] = key_bytes
            .try_into()
            .map_err(|_| anyhow!("invalid attachment key length"))?;

        let reg = self
            .reg_snapshot
            .read()
            .await
            .clone()
            .ok_or_else(|| anyhow!("Signal device is not linked"))?;

        let _permit = self
            .download_sem
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| anyhow!("download semaphore closed"))?;

        let mut push_service = identified_push_service(&reg)?;
        let mut att_stream = push_service
            .get_attachment(&proto_ptr)
            .await
            .map_err(|e| anyhow!("Signal CDN download failed: {e}"))?;

        let mut ciphertext = Vec::with_capacity(
            proto_ptr
                .size
                .map(|s| (s as usize).min(MAX_ATTACHMENT_DOWNLOAD_BYTES))
                .unwrap_or(0),
        );
        let mut buf = [0u8; 16384];
        loop {
            let n = att_stream.stream.read(&mut buf).await?;
            if n == 0 {
                break;
            }
            if ciphertext.len() + n > MAX_ATTACHMENT_DOWNLOAD_BYTES {
                bail!("attachment exceeds 100 MiB safety limit");
            }
            ciphertext.extend_from_slice(&buf[..n]);
        }

        // Verify ciphertext digest if provided.
        if let Some(expected_digest) = proto_ptr.digest.as_deref() {
            let actual = Sha256::digest(&ciphertext);
            if actual.as_slice().ct_eq(expected_digest).unwrap_u8() != 1 {
                let msg = "attachment encrypted digest mismatch";
                let _ = self.app_db.mark_attachment_error(attachment_id, msg).await;
                bail!(msg);
            }
        }

        let plaintext_len = proto_ptr.size.map(|s| s as usize);
        let plaintext = tokio::task::spawn_blocking(move || {
            decrypt_in_place(key_arr, &mut ciphertext).map_err(|e| anyhow!("decrypt attachment: {e}"))?;
            if let Some(len) = plaintext_len
                && len < ciphertext.len()
            {
                ciphertext.truncate(len);
            }
            Ok::<Vec<u8>, anyhow::Error>(ciphertext)
        })
        .await
        .context("attachment decryption task panicked")??;

        // Verify plaintextHash if provided (used by Signal Link-and-Sync for media previously downloaded on phone).
        if let Some(expected_pt_b64) = ser_ptr.plaintext_hash_b64.as_deref() {
            let expected_pt = base64::engine::general_purpose::STANDARD
                .decode(expected_pt_b64)
                .context("decode attachment plaintextHash")?;
            let actual_pt = Sha256::digest(&plaintext);
            if actual_pt.as_slice().ct_eq(&expected_pt).unwrap_u8() != 1 {
                let msg = "attachment plaintext hash mismatch";
                let _ = self.app_db.mark_attachment_error(attachment_id, msg).await;
                bail!(msg);
            }
        }

        let blob_rel = format!("{attachment_id}.enc");
        let blob_path = self.config.attachments_dir().join(&blob_rel);
        let enc = self.keys.encrypt_blob(attachment_id.as_bytes(), &plaintext)?;
        let blob_path_clone = blob_path.clone();
        tokio::task::spawn_blocking(move || write_private_file_atomic(&blob_path_clone, &enc))
            .await
            .context("write attachment task panicked")??;

        let updated = self
            .app_db
            .mark_attachment_downloaded(attachment_id, &blob_rel, plaintext.len() as i64)
            .await?;
        if !updated {
            let _ = tokio::fs::remove_file(&blob_path).await;
            bail!("attachment is no longer available");
        }

        Ok(plaintext)
    }

    pub async fn shutdown(&self) {
        let _ = self.cmd_tx.send(EngineCommand::Shutdown).await;
        let handle = self.join_handle.lock().await.take();
        if let Some(jh) = handle {
            let _ = tokio::task::spawn_blocking(move || {
                let _ = jh.join();
            })
            .await;
        }
    }
}

struct EngineCtx {
    config: Config,
    keys: MasterKeys,
    app_db: AppStore,
    status: Arc<RwLock<DeviceStatus>>,
    reg_snapshot: Arc<RwLock<Option<RegistrationData>>>,
    events_tx: broadcast::Sender<ServerEvent>,
    revocation_tx: broadcast::Sender<RevocationEvent>,
}

impl EngineCtx {
    async fn update_status<F: FnOnce(&mut DeviceStatus)>(&self, f: F) {
        let snapshot = {
            let mut guard = self.status.write().await;
            f(&mut guard);
            guard.clone()
        };
        let _ = self.events_tx.send(ServerEvent::Status { status: snapshot });
    }

    async fn set_history_phase(&self, phase: HistoryTransferPhase) {
        {
            let mut guard = self.status.write().await;
            guard.history_transfer = phase.clone();
        }
        let _ = self
            .events_tx
            .send(ServerEvent::HistoryTransfer { progress: phase });
    }

    async fn open_presage_store(&self) -> Result<SqliteStore> {
        let db_path = self.config.presage_db_path();
        if let Some(parent) = db_path.parent() {
            ensure_private_dir(parent)?;
        }
        let url = format!("sqlite://{}?mode=rwc", db_path.display());
        SqliteStore::open_with_passphrase(
            &url,
            Some(self.keys.presage_db_passphrase()),
            OnNewIdentity::Trust,
        )
        .await
        .map_err(|e| anyhow!("open encrypted presage.db: {e}"))
    }

    fn purge_attachment_blobs(&self) {
        let dir = self.config.attachments_dir();
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }

    fn purge_avatar_blobs(&self) {
        let dir = self.config.avatars_dir();
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }

    fn remove_blob_files(&self, rel_paths: &[String]) {
        let dir = self.config.attachments_dir();
        for rel in rel_paths {
            let _ = std::fs::remove_file(dir.join(rel));
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_engine_loop(
    config: Config,
    keys: MasterKeys,
    app_db: AppStore,
    status: Arc<RwLock<DeviceStatus>>,
    reg_snapshot: Arc<RwLock<Option<RegistrationData>>>,
    events_tx: broadcast::Sender<ServerEvent>,
    revocation_tx: broadcast::Sender<RevocationEvent>,
    mut cmd_rx: mpsc::Receiver<EngineCommand>,
) {
    let ctx = Arc::new(EngineCtx {
        config,
        keys,
        app_db,
        status,
        reg_snapshot,
        events_tx,
        revocation_tx,
    });

    let mut store = match ctx.open_presage_store().await {
        Ok(s) => s,
        Err(err) => {
            error!(error = %err, "failed to open presage.db");
            ctx.update_status(|s| {
                s.state = LinkState::Error;
                s.last_error = Some(err.to_string());
            })
            .await;
            return;
        }
    };

    let mut manager: Option<Manager<SqliteStore, presage::manager::Registered>> =
        if store.is_registered().await {
            match Manager::load_registered(store.clone()).await {
                Ok(mgr) => {
                    info!("loaded existing linked Signal device from presage.db");
                    *ctx.reg_snapshot.write().await = Some(mgr.registration_data().clone());
                    apply_registered_status(&ctx, &mgr, LinkState::Connected).await;
                    Some(mgr)
                }
                Err(err) => {
                    error!(error = %err, "failed to load registered Signal state");
                    ctx.update_status(|s| {
                        s.state = LinkState::Error;
                        s.last_error = Some(err.to_string());
                    })
                    .await;
                    None
                }
            }
        } else {
            info!("no linked Signal device yet; waiting for QR link");
            None
        };

    let mut last_storage_sync: Option<Instant> = None;
    let mut reconnect_backoff = Duration::from_secs(3);

    loop {
        if let Some(mut mgr) = manager.take() {
            let should_sync = last_storage_sync
                .is_none_or(|prev| prev.elapsed() >= STORAGE_SYNC_MIN_INTERVAL);
            if should_sync {
                match sync_and_mirror(&ctx, &mgr).await {
                    Ok(_) => {
                        last_storage_sync = Some(Instant::now());
                    }
                    Err(err) => {
                        let msg = err.to_string();
                        if is_unlinked_auth_error(&msg) {
                            warn!("Signal rejected credentials (device removed from phone)");
                            handle_remote_unlink_wipe(&ctx, &mut store).await;
                            continue;
                        }
                        warn!(error = %err, "storage service sync failed");
                    }
                }
            }

            let exit_action = Box::pin(run_connected_loop(&ctx, &mut mgr, &mut cmd_rx)).await;
            match exit_action {
                ConnectedExit::Reconnect { reset_backoff } => {
                    if reset_backoff {
                        reconnect_backoff = Duration::from_secs(3);
                    }
                    // Remain responsive to commands (especially Unlink/Shutdown) during reconnect backoff!
                    let sleep = tokio::time::sleep(reconnect_backoff);
                    pin_mut!(sleep);
                    reconnect_backoff = (reconnect_backoff * 2).min(Duration::from_secs(60));

                    let mut stay_connected = true;
                    loop {
                        tokio::select! {
                            _ = &mut sleep => break,
                            maybe_cmd = cmd_rx.recv() => {
                                let Some(cmd) = maybe_cmd else {
                                    let _ = store.close().await;
                                    return;
                                };
                                match cmd {
                                    EngineCommand::Shutdown => {
                                        let _ = store.close().await;
                                        return;
                                    }
                                    EngineCommand::Unlink { force, reply } => {
                                        let res = perform_unlink(&ctx, &mut mgr, &mut store, force).await;
                                        let ok = res.is_ok();
                                        let _ = reply.send(res);
                                        if ok {
                                            stay_connected = false;
                                            break;
                                        }
                                    }
                                    other => reply_reconnecting_error(other),
                                }
                            }
                        }
                    }
                    if stay_connected {
                        manager = Some(mgr);
                    } else {
                        mark_unlinked_status(&ctx, None).await;
                    }
                }
                ConnectedExit::RemoteUnlinked => {
                    handle_remote_unlink_wipe(&ctx, &mut store).await;
                }
                ConnectedExit::Unlinked => {
                    mark_unlinked_status(&ctx, None).await;
                }
                ConnectedExit::Shutdown => {
                    let _ = store.close().await;
                    return;
                }
            }
        } else {
            let Some(cmd) = cmd_rx.recv().await else {
                let _ = store.close().await;
                return;
            };
            match cmd {
                EngineCommand::Shutdown => {
                    let _ = store.close().await;
                    return;
                }
                EngineCommand::StartLink { device_name, reply } => {
                    let dev_name = device_name
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or_else(|| ctx.config.device_name.clone());
                    let _ = reply.send(Ok(()));
                    match Box::pin(perform_linking_and_history(
                        &ctx,
                        store.clone(),
                        dev_name,
                        &mut cmd_rx,
                    ))
                    .await
                    {
                        Ok(Some(mgr)) => {
                            *ctx.reg_snapshot.write().await = Some(mgr.registration_data().clone());
                            last_storage_sync = None;
                            reconnect_backoff = Duration::from_secs(3);
                            manager = Some(mgr);
                        }
                        Ok(None) => {}
                        Err(err) => {
                            error!(error = %err, "device linking failed");
                            ctx.update_status(|s| {
                                s.state = LinkState::Unlinked;
                                s.linked = false;
                                s.qr_svg = None;
                                s.qr_url = None;
                                s.last_error = Some(err.to_string());
                            })
                            .await;
                        }
                    }
                }
                EngineCommand::CancelLink { reply } | EngineCommand::SkipHistoryTransfer { reply } => {
                    let _ = reply.send(Ok(()));
                }
                other => {
                    reply_unlinked_error(other);
                }
            }
        }
    }
}

async fn mark_unlinked_status(ctx: &EngineCtx, last_error: Option<String>) {
    *ctx.reg_snapshot.write().await = None;
    ctx.update_status(|s| {
        s.state = LinkState::Unlinked;
        s.linked = false;
        s.phone_number = None;
        s.aci = None;
        s.device_id = None;
        s.qr_svg = None;
        s.qr_url = None;
        s.history_transfer = HistoryTransferPhase::Idle;
        s.last_error = last_error;
    })
    .await;
}

async fn handle_remote_unlink_wipe(ctx: &EngineCtx, store: &mut SqliteStore) {
    match wipe_local_account(ctx, store).await {
        Ok(()) => {
            mark_unlinked_status(ctx, Some("Device was unlinked from your phone".into())).await;
        }
        Err(err) => {
            error!(error = %err, "local account wipe failed after remote unlink");
            *ctx.reg_snapshot.write().await = None;
            let _ = ctx.revocation_tx.send(RevocationEvent::All);
            ctx.update_status(|s| {
                s.state = LinkState::Error;
                s.linked = false;
                s.phone_number = None;
                s.aci = None;
                s.device_id = None;
                s.last_error = Some(format!(
                    "Device was unlinked from your phone, but local data wipe failed: {err}"
                ));
            })
            .await;
        }
    }
}

async fn wipe_local_account(ctx: &EngineCtx, store: &mut SqliteStore) -> Result<()> {
    store
        .clear_registration()
        .await
        .map_err(|e| anyhow!("clear presage registration: {e}"))?;
    store
        .clear_contents()
        .await
        .map_err(|e| anyhow!("clear presage contents: {e}"))?;
    store
        .clear_profiles()
        .await
        .map_err(|e| anyhow!("clear presage profiles: {e}"))?;
    ctx.app_db.clear_signal_data().await?;
    ctx.purge_attachment_blobs();
    ctx.purge_avatar_blobs();
    sweep_stale_transfer_files(&ctx.config.data_dir);
    *ctx.reg_snapshot.write().await = None;
    let _ = ctx.revocation_tx.send(RevocationEvent::All);
    Ok(())
}

async fn perform_unlink(
    ctx: &EngineCtx,
    mgr: &mut Manager<SqliteStore, presage::manager::Registered>,
    store: &mut SqliteStore,
    force: bool,
) -> Result<()> {
    if let Err(err) = mgr.unlink_self().await {
        if !force {
            bail!(
                "Signal server unlink failed ({err}). Retry with force=true to wipe local data anyway."
            );
        }
        warn!(error = %err, "remote unlink_self failed; proceeding with forced local wipe");
    }
    wipe_local_account(ctx, store).await
}

fn is_unlinked_auth_error(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    lower.contains("401")
        || lower.contains("unauthorized")
        || lower.contains("403")
        || lower.contains("authorization failed")
}

async fn apply_registered_status(
    ctx: &EngineCtx,
    mgr: &Manager<SqliteStore, presage::manager::Registered>,
    state: LinkState,
) {
    let reg = mgr.registration_data();
    let phone = reg.phone_number.to_string();
    let aci = reg.service_ids.aci().service_id_string();
    let dev_name = reg.device_name().map(ToOwned::to_owned);
    let dev_id = reg.device_id;
    ctx.update_status(|s| {
        s.state = state;
        s.linked = true;
        s.phone_number = Some(phone);
        s.aci = Some(aci);
        s.device_name = dev_name.or(s.device_name.clone());
        s.device_id = dev_id;
        s.qr_svg = None;
        s.qr_url = None;
        s.last_error = None;
    })
    .await;
}

async fn perform_linking_and_history(
    ctx: &EngineCtx,
    mut store: SqliteStore,
    device_name: String,
    cmd_rx: &mut mpsc::Receiver<EngineCommand>,
) -> Result<Option<Manager<SqliteStore, presage::manager::Registered>>> {
    // Ensure any previous account's leftover data is purged before linking a new device.
    wipe_local_account(ctx, &mut store)
        .await
        .context("failed to wipe previous account data before linking")?;

    ctx.update_status(|s| {
        s.state = LinkState::AwaitingQrScan;
        s.last_error = None;
        s.qr_svg = None;
        s.qr_url = None;
        s.history_transfer = HistoryTransferPhase::Idle;
    })
    .await;

    let (url_tx, url_rx) = futures_oneshot::channel();
    let link_fut = Manager::link_secondary_device(
        store,
        ctx.config.signal_servers,
        device_name,
        url_tx,
    );
    pin_mut!(link_fut);

    let qr_fut = async {
        if let Ok(mut url) = url_rx.await {
            url.query_pairs_mut()
                .append_pair("capabilities", LINK_CAPABILITY);
            let url_str = url.to_string();
            let qr_svg = render_qr_svg(&url_str).unwrap_or_default();
            ctx.update_status(|s| {
                s.qr_svg = Some(qr_svg.clone());
                s.qr_url = Some(url_str.clone());
            })
            .await;
            let _ = ctx.events_tx.send(ServerEvent::LinkQr {
                qr_svg,
                qr_url: url_str,
            });
            info!("linking QR ready (capabilities=backup5)");
        }
    };

    let joined = future::join(link_fut, qr_fut);
    pin_mut!(joined);

    let linked_mgr = loop {
        tokio::select! {
            (res, ()) = &mut joined => {
                break res.map_err(|e| anyhow!("Signal linking failed: {e}"))?;
            }
            Some(cmd) = cmd_rx.recv() => {
                match cmd {
                    EngineCommand::CancelLink { reply } => {
                        let _ = reply.send(Ok(()));
                        ctx.update_status(|s| {
                            s.state = LinkState::Unlinked;
                            s.qr_svg = None;
                            s.qr_url = None;
                        }).await;
                        return Ok(None);
                    }
                    EngineCommand::Shutdown => return Ok(None),
                    other => reply_unlinked_error(other),
                }
            }
        }
    };

    let ephemeral_key = linked_mgr.registration_data().ephemeral_backup_key();
    info!(
        has_history_key = ephemeral_key.is_some(),
        "linked secondary device successfully"
    );

    let mut relink_requested = false;
    if let Some(key) = ephemeral_key {
        apply_registered_status(ctx, &linked_mgr, LinkState::LinkedSyncingHistory).await;
        ctx.set_history_phase(HistoryTransferPhase::WaitingForPhone)
            .await;

        let (skip_tx, mut skip_rx) = watch::channel(false);
        let reg = linked_mgr.registration_data().clone();
        let own_aci = reg.service_ids.aci();
        let mut presage_store = linked_mgr.store().clone();
        let archive_path: PathBuf = ctx
            .config
            .data_dir
            .join(format!("history-transfer-{}.bin", Uuid::new_v4()));
        let _guard = TempArchiveGuard(archive_path.clone());

        let transfer_fut = async {
            let answer = wait_for_transfer_archive(&reg, &mut skip_rx).await?;
            match answer {
                TransferArchive::ContinueWithoutUpload => {
                    ctx.set_history_phase(HistoryTransferPhase::Skipped {
                        reason: "Continued without history upload".to_string(),
                    })
                    .await;
                    return Ok::<bool, anyhow::Error>(false);
                }
                TransferArchive::RelinkRequested => {
                    ctx.set_history_phase(HistoryTransferPhase::Failed {
                        error: "Phone requested relinking — please scan a fresh QR code".to_string(),
                    })
                    .await;
                    return Ok(true);
                }
                TransferArchive::Uploaded { cdn, key: cdn_key } => {
                    ctx.set_history_phase(HistoryTransferPhase::Downloading {
                        bytes_downloaded: 0,
                        total_bytes: None,
                    })
                    .await;
                    download_transfer_archive(
                        &reg,
                        cdn,
                        &cdn_key,
                        &archive_path,
                        &mut skip_rx,
                        |got, total| {
                            let _ = ctx.events_tx.send(ServerEvent::HistoryTransfer {
                                progress: HistoryTransferPhase::Downloading {
                                    bytes_downloaded: got,
                                    total_bytes: total,
                                },
                            });
                        },
                    )
                    .await?;

                    ctx.set_history_phase(HistoryTransferPhase::Importing {
                        messages_imported: 0,
                        contacts_imported: 0,
                        groups_imported: 0,
                    })
                    .await;
                    let stats = import_archive_file(
                        key,
                        &own_aci,
                        &archive_path,
                        &ctx.app_db,
                        Some(&mut presage_store),
                        Some(&skip_rx),
                        |st| {
                            let _ = ctx.events_tx.send(ServerEvent::HistoryTransfer {
                                progress: HistoryTransferPhase::Importing {
                                    messages_imported: st.messages,
                                    contacts_imported: st.contacts,
                                    groups_imported: st.groups,
                                },
                            });
                        },
                    )
                    .await?;
                    ctx.set_history_phase(HistoryTransferPhase::Completed {
                        messages_imported: stats.messages,
                        contacts_imported: stats.contacts,
                        groups_imported: stats.groups,
                    })
                    .await;
                }
            }
            Ok(false)
        };
        pin_mut!(transfer_fut);

        loop {
            tokio::select! {
                res = &mut transfer_fut => {
                    match res {
                        Ok(relink) => relink_requested = relink,
                        Err(err) => {
                            error!(error = %err, "link-and-sync history transfer failed");
                            ctx.set_history_phase(HistoryTransferPhase::Failed {
                                error: err.to_string(),
                            }).await;
                            let _ = ctx.events_tx.send(ServerEvent::Notice {
                                level: "error".into(),
                                message: format!("History transfer failed: {err}"),
                            });
                        }
                    }
                    break;
                }
                Some(cmd) = cmd_rx.recv() => {
                    match cmd {
                        EngineCommand::SkipHistoryTransfer { reply } => {
                            let _ = skip_tx.send(true);
                            let _ = reply.send(Ok(()));
                        }
                        EngineCommand::Shutdown => {
                            let _ = skip_tx.send(true);
                            return Ok(None);
                        }
                        other => reply_busy_error(other),
                    }
                }
            }
        }
    } else {
        ctx.set_history_phase(HistoryTransferPhase::Skipped {
            reason: "Phone did not enable history transfer".to_string(),
        })
        .await;
    }

    if relink_requested {
        let mut s = linked_mgr.store().clone();
        let _ = wipe_local_account(ctx, &mut s).await;
        mark_unlinked_status(ctx, Some("Phone requested relink — please scan again".into())).await;
        return Ok(None);
    }

    apply_registered_status(ctx, &linked_mgr, LinkState::Connected).await;
    Ok(Some(linked_mgr))
}

enum ConnectedExit {
    Reconnect { reset_backoff: bool },
    RemoteUnlinked,
    Unlinked,
    Shutdown,
}

async fn run_connected_loop(
    ctx: &EngineCtx,
    mgr: &mut Manager<SqliteStore, presage::manager::Registered>,
    cmd_rx: &mut mpsc::Receiver<EngineCommand>,
) -> ConnectedExit {
    ctx.update_status(|s| {
        s.state = LinkState::Connected;
        s.last_error = None;
    })
    .await;

    // Clone the existing Manager so outbound RPCs share the SAME identified Signal WebSocket
    // (calling Manager::load_registered would open a second socket and kick the receive stream).
    let mut send_mgr = mgr.clone();

    let stream = match mgr.receive_messages().await {
        Ok(s) => s,
        Err(err) => {
            let msg = err.to_string();
            error!(error = %msg, "failed to start Signal receive stream");
            if is_unlinked_auth_error(&msg) {
                return ConnectedExit::RemoteUnlinked;
            }
            ctx.update_status(|s| {
                s.state = LinkState::Reconnecting;
                s.last_error = Some(msg);
            })
            .await;
            return ConnectedExit::Reconnect {
                reset_backoff: false,
            };
        }
    };
    pin_mut!(stream);
    info!("Signal receive WebSocket connected; draining startup queue");

    let mut queue_drained = false;

    loop {
        tokio::select! {
            biased;
            maybe_item = stream.next() => {
                match maybe_item {
                    Some(Received::QueueEmpty) => {
                        if !queue_drained {
                            queue_drained = true;
                            info!("Signal startup receive queue drained; outbound sends enabled");
                        } else {
                            debug!("Signal receive queue drained");
                        }
                    }
                    Some(Received::DecryptionError(sid)) => {
                        warn!(sender = %sid.service_id_string(), "decryption error from peer");
                    }
                    Some(Received::Content(content)) => {
                        if let Err(err) = handle_incoming_content(ctx, &send_mgr, *content).await {
                            warn!(error = %err, "error processing incoming Signal content");
                        }
                    }
                    None => {
                        warn!("Signal receive stream ended; scheduling reconnect");
                        ctx.update_status(|s| {
                            s.state = LinkState::Reconnecting;
                        }).await;
                        return ConnectedExit::Reconnect { reset_backoff: queue_drained };
                    }
                }
            }
            maybe_cmd = cmd_rx.recv() => {
                let Some(cmd) = maybe_cmd else {
                    return ConnectedExit::Shutdown;
                };
                match cmd {
                    EngineCommand::Shutdown => return ConnectedExit::Shutdown,
                    EngineCommand::Unlink { force, reply } => {
                        let mut s = send_mgr.store().clone();
                        let res = perform_unlink(ctx, &mut send_mgr, &mut s, force).await;
                        let ok = res.is_ok();
                        let _ = reply.send(res);
                        if ok {
                            return ConnectedExit::Unlinked;
                        }
                    }
                    cmd => {
                        if !queue_drained && is_outbound_send(&cmd) {
                            reply_queue_not_drained(cmd);
                        } else {
                            Box::pin(handle_connected_command(ctx, &mut send_mgr, cmd)).await;
                        }
                    }
                }
            }
        }
    }
}

fn is_outbound_send(cmd: &EngineCommand) -> bool {
    matches!(
        cmd,
        EngineCommand::SendMessage { .. }
            | EngineCommand::SendReaction { .. }
            | EngineCommand::EditMessage { .. }
            | EngineCommand::DeleteMessage { .. }
            | EngineCommand::SendReadReceipt { .. }
            | EngineCommand::SendTyping { .. }
    )
}

async fn handle_connected_command(
    ctx: &EngineCtx,
    mgr: &mut Manager<SqliteStore, presage::manager::Registered>,
    cmd: EngineCommand,
) {
    match cmd {
        EngineCommand::StartLink { reply, .. } => {
            let _ = reply.send(Err(anyhow!("already linked; unlink first to re-link")));
        }
        EngineCommand::CancelLink { reply } | EngineCommand::SkipHistoryTransfer { reply } => {
            let _ = reply.send(Ok(()));
        }
        EngineCommand::SyncStorage { reply } => {
            let res = sync_and_mirror(ctx, mgr).await;
            let _ = reply.send(res);
        }
        EngineCommand::SendMessage {
            conversation_id,
            body,
            quote_timestamp_ms,
            quote_author_aci,
            quote_text,
            uploads,
            reply,
        } => {
            let res = send_message_impl(
                ctx,
                mgr,
                conversation_id,
                body,
                quote_timestamp_ms,
                quote_author_aci,
                quote_text,
                uploads,
            )
            .await;
            let _ = reply.send(res);
        }
        EngineCommand::SendReaction {
            conversation_id,
            target_author_aci,
            target_timestamp_ms,
            emoji,
            remove,
            reply,
        } => {
            let res = send_reaction_impl(
                ctx,
                mgr,
                conversation_id,
                target_author_aci,
                target_timestamp_ms,
                emoji,
                remove,
            )
            .await;
            let _ = reply.send(res);
        }
        EngineCommand::EditMessage {
            conversation_id,
            target_timestamp_ms,
            new_body,
            reply,
        } => {
            let res = edit_message_impl(ctx, mgr, conversation_id, target_timestamp_ms, new_body).await;
            let _ = reply.send(res);
        }
        EngineCommand::DeleteMessage {
            conversation_id,
            target_timestamp_ms,
            reply,
        } => {
            let res = delete_message_impl(ctx, mgr, conversation_id, target_timestamp_ms).await;
            let _ = reply.send(res);
        }
        EngineCommand::SendReadReceipt {
            sender_aci,
            timestamps,
            reply,
        } => {
            let res = send_read_receipt_impl(mgr, &sender_aci, timestamps).await;
            let _ = reply.send(res);
        }
        EngineCommand::SendTyping {
            conversation_id,
            started,
            reply,
        } => {
            let res = send_typing_impl(ctx, mgr, &conversation_id, started).await;
            let _ = reply.send(res);
        }
        EngineCommand::StartChat { identifier, reply } => {
            let res = start_chat_impl(ctx, mgr, &identifier).await;
            let _ = reply.send(res);
        }
        EngineCommand::FetchAvatar {
            conversation_id,
            reply,
        } => {
            // Spawn locally with cloned Manager so avatar CDN fetches never stall messaging.
            let mut m = mgr.clone();
            let app_db = ctx.app_db.clone();
            tokio::task::spawn_local(async move {
                let res = fetch_avatar_impl(&app_db, &mut m, &conversation_id).await;
                let _ = reply.send(res);
            });
        }
        EngineCommand::Unlink { .. } | EngineCommand::Shutdown => {}
    }
}

async fn sync_and_mirror(
    ctx: &EngineCtx,
    mgr: &Manager<SqliteStore, presage::manager::Registered>,
) -> Result<(usize, usize)> {
    mgr.sync_from_storage_service()
        .await
        .map_err(|e| anyhow!("storage service sync failed: {e}"))?;

    let mut contacts_count = 0usize;
    let mut groups_count = 0usize;
    let store = mgr.store();

    if let Ok(iter) = store.contacts().await {
        for item in iter {
            let Ok(c) = item else { continue };
            let aci = c.uuid.to_string();
            let phone = c.phone_number.as_ref().map(|p| p.to_string());
            let title = if !c.name.is_empty() {
                c.name.clone()
            } else {
                phone.clone().unwrap_or_else(|| aci.clone())
            };
            let pk_b64 = if c.profile_key.len() == 32 {
                Some(base64::engine::general_purpose::STANDARD.encode(&c.profile_key))
            } else {
                None
            };
            ctx.app_db
                .upsert_contact_authoritative(&ContactRecord {
                    aci: aci.clone(),
                    pni: None,
                    phone_number: phone.clone(),
                    username: None,
                    display_name: title.clone(),
                    profile_key_b64: pk_b64,
                    avatar_path: None,
                    blocked: false,
                    updated_at: now_ms(),
                })
                .await?;
            let conv_id = format!("contact:{aci}");
            if let Some(mut existing) = ctx.app_db.get_conversation(&conv_id).await? {
                existing.title = title;
                existing.phone_number = phone;
                existing.expire_timer_seconds = i64::from(c.expire_timer);
                existing.updated_at = now_ms();
                ctx.app_db.upsert_conversation(&existing, true).await?;
            }
            contacts_count += 1;
        }
    }

    if let Ok(iter) = store.groups().await {
        for item in iter {
            let Ok((master_key, g)) = item else { continue };
            let conv_id = group_conversation_id(&master_key);
            let mk_hex = hex::encode(master_key);
            let gv2_hex = derive_group_v2_id_hex(master_key);
            let members: Vec<serde_json::Value> = g
                .members
                .iter()
                .map(|m| {
                    serde_json::json!({
                        "aci": m.aci.service_id_string(),
                        "role": format!("{:?}", m.role),
                    })
                })
                .collect();
            let expire_secs = g
                .disappearing_messages_timer
                .map(|t| i64::from(t.duration))
                .unwrap_or(0);
            ctx.app_db
                .upsert_conversation(
                    &ConversationRecord {
                        id: conv_id,
                        kind: "group".to_string(),
                        title: if g.title.is_empty() {
                            "Group".to_string()
                        } else {
                            g.title
                        },
                        phone_number: None,
                        username: None,
                        avatar_path: None,
                        avatar_color: None,
                        group_master_key_hex: Some(mk_hex),
                        group_v2_id_hex: Some(gv2_hex),
                        archived: false,
                        pinned_order: None,
                        muted_until_ms: None,
                        marked_unread: false,
                        unread_count: 0,
                        expire_timer_seconds: expire_secs,
                        blocked: false,
                        last_message_ts: None,
                        last_message_preview: None,
                        last_message_sender: None,
                        member_count: Some(g.members.len() as i64),
                        members_json: Some(serde_json::to_string(&members).unwrap_or_default()),
                        updated_at: now_ms(),
                    },
                    true, // preserve local archived/blocked flags
                )
                .await?;
            groups_count += 1;
        }
    }

    let _ = ctx.events_tx.send(ServerEvent::SyncCompleted {
        contacts: contacts_count,
        groups: groups_count,
    });
    info!(contacts = contacts_count, groups = groups_count, "storage sync mirrored");
    Ok((contacts_count, groups_count))
}

async fn verify_incoming_group_member(
    mgr: &Manager<SqliteStore, presage::manager::Registered>,
    master_key_bytes: Option<&[u8]>,
    sender_sid: ServiceId,
) -> bool {
    let Some(mk) = master_key_bytes else {
        return false;
    };
    let Ok(mk_arr) = <[u8; 32]>::try_from(mk) else {
        return false;
    };
    let ServiceId::Aci(sender_aci) = sender_sid else {
        return false;
    };
    match mgr.store().group(mk_arr).await {
        Ok(Some(group)) => group.is_member(&sender_aci),
        _ => false,
    }
}

async fn handle_incoming_content(
    ctx: &EngineCtx,
    mgr: &Manager<SqliteStore, presage::manager::Registered>,
    content: Content,
) -> Result<()> {
    let own_aci_id = mgr.registration_data().service_ids.aci();
    let own_aci = own_aci_id.service_id_string();
    let sender_sid = content.metadata.sender;
    let sender_aci = sender_sid.service_id_string();
    let received_ms = now_ms();
    let meta_ts = content.metadata.client_timestamp.timestamp_millis() as u64;

    match content.body {
        ContentBody::DataMessage(dm) => {
            // Fail closed on GroupV2 messages: require authoritative local group state and current membership.
            if let Some(gv2) = &dm.group_v2
                && !verify_incoming_group_member(mgr, gv2.master_key.as_deref(), sender_sid).await
            {
                warn!(sender = %sender_aci, "dropping group message from unauthorized or unknown group");
                return Ok(());
            }

            let conv_id = resolve_dm_conversation(ctx, &dm, &sender_aci, &own_aci).await?;
            let ts = dm.timestamp.unwrap_or(meta_ts) as i64;
            process_data_message(ctx, &conv_id, &sender_aci, &own_aci, ts, received_ms, false, dm)
                .await?;
        }
        ContentBody::EditMessage(edit) => {
            let target_ts = edit.target_sent_timestamp.unwrap_or(0) as i64;
            if let Some(dm) = edit.data_message {
                if let Some(gv2) = &dm.group_v2
                    && !verify_incoming_group_member(mgr, gv2.master_key.as_deref(), sender_sid)
                        .await
                {
                    warn!(sender = %sender_aci, "dropping group edit from unauthorized or unknown group");
                    return Ok(());
                }
                let conv_id = resolve_dm_conversation(ctx, &dm, &sender_aci, &own_aci).await?;
                let target_id = make_message_id(&conv_id, &sender_aci, target_ts);
                if let Some(new_body) = dm.body.as_deref()
                    && ctx.app_db.edit_message_body(&target_id, new_body).await?
                    && let Some(updated) = ctx.app_db.get_message(&target_id).await?
                {
                    let _ = ctx.app_db.refresh_conversation_preview(&conv_id).await;
                    let _ = ctx
                        .events_tx
                        .send(ServerEvent::MessageUpdated { message: updated });
                }
            }
        }
        ContentBody::SynchronizeMessage(sync) => {
            // Strictly require sync messages to originate from our own linked account ACI.
            if sender_sid != ServiceId::Aci(own_aci_id) {
                warn!(sender = %sender_aci, "dropping SynchronizeMessage from non-self sender");
                return Ok(());
            }
            match sync.content {
                Some(sync_message::Content::Sent(sent)) => {
                    let ts = sent.timestamp.unwrap_or(meta_ts) as i64;
                    let dest_sid = sent
                        .parse_destination_service_id()
                        .map(|s| s.service_id_string());

                    if let Some(edit) = sent.edit_message {
                        let target_ts = edit.target_sent_timestamp.unwrap_or(0) as i64;
                        if let Some(dm) = edit.data_message {
                            let Some(conv_id) =
                                resolve_sync_sent_conversation(ctx, &dm, dest_sid.as_deref(), &own_aci)
                                    .await?
                            else {
                                debug!("ignoring synced edit without group or destination ServiceId");
                                return Ok(());
                            };
                            let target_id = make_message_id(&conv_id, &own_aci, target_ts);
                            if let Some(new_body) = dm.body.as_deref()
                                && ctx.app_db.edit_message_body(&target_id, new_body).await?
                                && let Some(updated) = ctx.app_db.get_message(&target_id).await?
                            {
                                let _ = ctx.app_db.refresh_conversation_preview(&conv_id).await;
                                let _ = ctx
                                    .events_tx
                                    .send(ServerEvent::MessageUpdated { message: updated });
                            }
                        }
                    } else if let Some(dm) = sent.message {
                        let Some(conv_id) =
                            resolve_sync_sent_conversation(ctx, &dm, dest_sid.as_deref(), &own_aci)
                                .await?
                        else {
                            debug!("ignoring synced sent message without group or destination ServiceId");
                            return Ok(());
                        };
                        process_data_message(
                            ctx,
                            &conv_id,
                            &own_aci,
                            &own_aci,
                            ts,
                            received_ms,
                            true,
                            dm,
                        )
                        .await?;
                    }
                }
                Some(sync_message::Content::FetchLatest(_)) => {
                    let _ = sync_and_mirror(ctx, mgr).await;
                }
                _ => {}
            }
            for read in sync.read {
                let sender = read.parse_sender_aci().map(|a| a.service_id_string());
                if let Some(sender) = sender
                    && let Some(ts) = read.timestamp
                {
                    let conv_id = ctx
                        .app_db
                        .find_conversation_for_sender_ts(&sender, ts as i64)
                        .await?
                        .unwrap_or_else(|| format!("contact:{sender}"));
                    let _ = ctx.app_db.mark_conversation_read(&conv_id).await;
                    if let Some(conv) = ctx.app_db.get_conversation(&conv_id).await? {
                        let _ = ctx
                            .events_tx
                            .send(ServerEvent::ConversationUpdated { conversation: conv });
                    }
                }
            }
        }
        ContentBody::ReceiptMessage(receipt) => {
            let status = match receipt.r#type() {
                receipt_message::Type::Delivery => "delivered",
                receipt_message::Type::Read | receipt_message::Type::Viewed => "read",
            };
            for ts in receipt.timestamp {
                if let Some((conv_id, msg_id)) = ctx
                    .app_db
                    .update_delivery_status_for_receipt(&own_aci, &sender_aci, ts as i64, status)
                    .await?
                {
                    let _ = ctx.events_tx.send(ServerEvent::ReceiptUpdated {
                        conversation_id: conv_id,
                        message_id: msg_id,
                        delivery_status: status.to_string(),
                    });
                }
            }
        }
        ContentBody::TypingMessage(typing) => {
            let conv_id = if let Some(gid) = typing.group_id.as_deref() {
                let gv2_hex = hex::encode(gid);
                match ctx.app_db.find_conversation_by_group_v2_id(&gv2_hex).await? {
                    Some(cid) => {
                        let mk = ctx.app_db.get_group_master_key(&cid).await?;
                        if !verify_incoming_group_member(
                            mgr,
                            mk.as_ref().map(|a| a.as_slice()),
                            sender_sid,
                        )
                        .await
                        {
                            warn!(sender = %sender_aci, "dropping group typing from non-member");
                            return Ok(());
                        }
                        cid
                    }
                    None => return Ok(()),
                }
            } else {
                format!("contact:{sender_aci}")
            };
            let started = typing.action() == typing_message::Action::Started;
            let _ = ctx.events_tx.send(ServerEvent::Typing {
                conversation_id: conv_id,
                sender_aci,
                started,
            });
        }
        _ => {}
    }

    Ok(())
}

async fn resolve_sync_sent_conversation(
    ctx: &EngineCtx,
    dm: &DataMessage,
    dest_sid: Option<&str>,
    own_aci: &str,
) -> Result<Option<String>> {
    if dm.group_v2.as_ref().and_then(|g| g.master_key.as_deref()).is_some() {
        return Ok(Some(
            resolve_dm_conversation(ctx, dm, own_aci, own_aci).await?,
        ));
    }
    let Some(peer) = dest_sid else {
        return Ok(None);
    };
    Ok(Some(resolve_dm_conversation(ctx, dm, peer, own_aci).await?))
}

async fn resolve_dm_conversation(
    ctx: &EngineCtx,
    dm: &DataMessage,
    peer_aci: &str,
    own_aci: &str,
) -> Result<String> {
    if let Some(gv2) = &dm.group_v2
        && let Some(mk) = &gv2.master_key
        && let Ok(mk_arr) = <[u8; 32]>::try_from(mk.as_slice())
    {
        let conv_id = group_conversation_id(&mk_arr);
        if ctx.app_db.get_conversation(&conv_id).await?.is_none() {
            ctx.app_db
                .upsert_conversation(
                    &ConversationRecord {
                        id: conv_id.clone(),
                        kind: "group".to_string(),
                        title: "Group".to_string(),
                        phone_number: None,
                        username: None,
                        avatar_path: None,
                        avatar_color: None,
                        group_master_key_hex: Some(hex::encode(mk_arr)),
                        group_v2_id_hex: Some(derive_group_v2_id_hex(mk_arr)),
                        archived: false,
                        pinned_order: None,
                        muted_until_ms: None,
                        marked_unread: false,
                        unread_count: 0,
                        expire_timer_seconds: 0,
                        blocked: false,
                        last_message_ts: None,
                        last_message_preview: None,
                        last_message_sender: None,
                        member_count: None,
                        members_json: None,
                        updated_at: now_ms(),
                    },
                    true,
                )
                .await?;
        }
        return Ok(conv_id);
    }

    let conv_id = format!("contact:{peer_aci}");
    if ctx.app_db.get_conversation(&conv_id).await?.is_none() {
        let is_self = peer_aci == own_aci;
        let title = if is_self {
            "Note to Self".to_string()
        } else {
            ctx.app_db
                .contact_display_name(peer_aci)
                .await?
                .unwrap_or_else(|| peer_aci.to_string())
        };
        ctx.app_db
            .upsert_conversation(
                &ConversationRecord {
                    id: conv_id.clone(),
                    kind: if is_self { "self" } else { "contact" }.to_string(),
                    title,
                    phone_number: None,
                    username: None,
                    avatar_path: None,
                    avatar_color: None,
                    group_master_key_hex: None,
                    group_v2_id_hex: None,
                    archived: false,
                    pinned_order: None,
                    muted_until_ms: None,
                    marked_unread: false,
                    unread_count: 0,
                    expire_timer_seconds: 0,
                    blocked: false,
                    last_message_ts: None,
                    last_message_preview: None,
                    last_message_sender: None,
                    member_count: None,
                    members_json: None,
                    updated_at: now_ms(),
                },
                true,
            )
            .await?;
    }
    Ok(conv_id)
}

#[allow(clippy::too_many_arguments)]
async fn process_data_message(
    ctx: &EngineCtx,
    conv_id: &str,
    sender_aci: &str,
    own_aci: &str,
    timestamp_ms: i64,
    received_at_ms: i64,
    is_outgoing: bool,
    dm: DataMessage,
) -> Result<()> {
    if let Some(react) = dm.reaction {
        if let Some(target_ts) = react.target_sent_timestamp {
            let target_author = react
                .parse_target_author_aci()
                .map(|a| a.service_id_string())
                .or(react.target_author_aci)
                .unwrap_or_default();
            let target_id = make_message_id(conv_id, &target_author, target_ts as i64);
            let emoji = react.emoji.unwrap_or_default();
            let remove = react.remove.unwrap_or(false);
            ctx.app_db
                .upsert_reaction(&target_id, sender_aci, &emoji, timestamp_ms, remove)
                .await?;
            let _ = ctx.events_tx.send(ServerEvent::ReactionUpdated {
                conversation_id: conv_id.to_string(),
                message_id: target_id,
                author_aci: sender_aci.to_string(),
                emoji,
                removed: remove,
            });
        }
        return Ok(());
    }

    if let Some(delete) = dm.delete {
        if let Some(target_ts) = delete.target_sent_timestamp {
            let target_id = make_message_id(conv_id, sender_aci, target_ts as i64);
            let (marked, blobs) = ctx.app_db.mark_message_deleted(&target_id).await?;
            ctx.remove_blob_files(&blobs);
            if marked {
                let _ = ctx.app_db.refresh_conversation_preview(conv_id).await;
                let _ = ctx.events_tx.send(ServerEvent::MessageDeleted {
                    conversation_id: conv_id.to_string(),
                    message_id: target_id,
                });
            }
        }
        return Ok(());
    }

    if dm.body.is_none() && dm.attachments.is_empty() && dm.sticker.is_none() {
        return Ok(());
    }

    let msg_id = make_message_id(conv_id, sender_aci, timestamp_ms);
    let sender_name = if sender_aci == own_aci {
        Some("You".to_string())
    } else {
        ctx.app_db.contact_display_name(sender_aci).await?
    };

    let (quote_ts, quote_author, quote_text) = match dm.quote {
        Some(q) => (
            q.id.map(|v| v as i64),
            q.parse_author_aci().map(|a| a.service_id_string()),
            q.text.clone(),
        ),
        None => (None, None, None),
    };

    let is_view_once = dm.is_view_once.unwrap_or(false);
    // Never persist view-once attachment pointers or media blobs; keep a privacy-safe placeholder.
    let (body, attachments, message_kind) = if is_view_once {
        (
            Some("View-once media (open on your phone)".to_string()),
            Vec::new(),
            "view_once".to_string(),
        )
    } else {
        let atts: Vec<NewAttachment> = dm
            .attachments
            .iter()
            .enumerate()
            .map(|(idx, ptr)| proto_ptr_to_new_attachment(ptr, &msg_id, conv_id, idx))
            .collect();
        let kind = if dm.sticker.is_some() {
            "sticker"
        } else {
            "standard"
        };
        (dm.body, atts, kind.to_string())
    };

    let expires_in_seconds = dm.expire_timer.filter(|t| *t > 0).map(i64::from);
    // Start disappearing clock immediately for outgoing messages (and for incoming if unread/read later).
    let expire_start_ms = if expires_in_seconds.is_some() && is_outgoing {
        Some(timestamp_ms)
    } else {
        None
    };

    let newly_inserted = ctx
        .app_db
        .insert_message(
            &NewMessage {
                id: msg_id.clone(),
                conversation_id: conv_id.to_string(),
                sender_aci: sender_aci.to_string(),
                sender_name,
                timestamp_ms,
                received_at_ms,
                is_outgoing,
                body,
                quote_timestamp_ms: quote_ts,
                quote_author_aci: quote_author,
                quote_text,
                delivery_status: if is_outgoing { "sent" } else { "delivered" }.to_string(),
                edited: false,
                deleted: false,
                expires_in_seconds,
                expire_start_ms,
                message_kind,
            },
            &attachments,
        )
        .await?;

    if newly_inserted && !is_outgoing {
        ctx.app_db.increment_unread(conv_id).await?;
    }
    ctx.app_db.refresh_conversation_preview(conv_id).await?;

    if let Some(conv) = ctx.app_db.get_conversation(conv_id).await? {
        let _ = ctx
            .events_tx
            .send(ServerEvent::ConversationUpdated { conversation: conv });
    }
    if let Some(view) = ctx.app_db.get_message(&msg_id).await? {
        let _ = ctx.events_tx.send(ServerEvent::MessageNew { message: view });
    }

    Ok(())
}

fn proto_ptr_to_new_attachment(
    ptr: &AttachmentPointer,
    message_id: &str,
    conv_id: &str,
    index: usize,
) -> NewAttachment {
    let flags = ptr.flags.unwrap_or(0);
    NewAttachment {
        id: deterministic_attachment_id(message_id, index),
        message_id: message_id.to_string(),
        conversation_id: conv_id.to_string(),
        content_type: ptr
            .content_type
            .clone()
            .unwrap_or_else(|| "application/octet-stream".to_string()),
        file_name: ptr.file_name.clone(),
        caption: ptr.caption.clone(),
        size_bytes: ptr.size.map(i64::from),
        width: ptr.width.map(i64::from),
        height: ptr.height.map(i64::from),
        is_voice_note: (flags & 1) != 0,
        is_gif: (flags & 8) != 0,
        blur_hash: ptr.blur_hash.clone(),
        pointer_json: serde_json::to_string(&SerializableAttachmentPointer::from_proto(ptr)).ok(),
        local_blob_path: None,
        downloaded: false,
    }
}

async fn resolve_group_context_for_send(
    ctx: &EngineCtx,
    mgr: &Manager<SqliteStore, presage::manager::Registered>,
    conversation_id: &str,
) -> Result<([u8; 32], u32)> {
    let mk = ctx
        .app_db
        .get_group_master_key(conversation_id)
        .await?
        .ok_or_else(|| anyhow!("group master key not found for conversation"))?;
    // Require authoritative group state from live presage store (never send to stale backup snapshots).
    let group = mgr
        .store()
        .group(mk)
        .await
        .map_err(|e| anyhow!("load group state: {e}"))?
        .ok_or_else(|| {
            anyhow!("group membership has not synced from Signal yet; run Sync Contacts & Groups first")
        })?;
    let own_aci = mgr.registration_data().service_ids.aci();
    if !group.is_member(&own_aci) {
        bail!("you are no longer a member of this group");
    }
    Ok((mk, group.revision))
}

#[allow(clippy::too_many_arguments)]
async fn send_message_impl(
    ctx: &EngineCtx,
    mgr: &mut Manager<SqliteStore, presage::manager::Registered>,
    conversation_id: String,
    body: Option<String>,
    quote_timestamp_ms: Option<i64>,
    quote_author_aci: Option<String>,
    quote_text: Option<String>,
    uploads: Vec<StagedUpload>,
) -> Result<MessageView> {
    let ts = now_ms() as u64;
    let own_aci = mgr.registration_data().service_ids.aci().service_id_string();
    let msg_id = make_message_id(&conversation_id, &own_aci, ts as i64);

    let mut uploaded_pointers: Vec<AttachmentPointer> = Vec::new();
    let mut local_attachments: Vec<NewAttachment> = Vec::new();

    if !uploads.is_empty() {
        ensure_private_dir(&ctx.config.attachments_dir())?;
        let specs: Vec<(AttachmentSpec, Vec<u8>)> = uploads
            .iter()
            .map(|u| {
                (
                    AttachmentSpec {
                        content_type: u.content_type.clone(),
                        length: u.bytes.len(),
                        file_name: u.file_name.clone(),
                        preview: None,
                        voice_note: None,
                        borderless: None,
                        width: None,
                        height: None,
                        caption: None,
                        blur_hash: None,
                    },
                    u.bytes.clone(),
                )
            })
            .collect();

        let results = mgr
            .upload_attachments(specs)
            .await
            .map_err(|e| anyhow!("upload attachments failed: {e}"))?;

        for (idx, (res, upload)) in results.into_iter().zip(uploads).enumerate() {
            let ptr = res.map_err(|e| anyhow!("attachment CDN upload failed: {e}"))?;
            let att_id = deterministic_attachment_id(&msg_id, idx);
            let blob_rel = format!("{att_id}.enc");
            let blob_path = ctx.config.attachments_dir().join(&blob_rel);
            let enc = ctx.keys.encrypt_blob(att_id.as_bytes(), &upload.bytes)?;
            write_private_file_atomic(&blob_path, &enc)?;

            local_attachments.push(NewAttachment {
                id: att_id,
                message_id: msg_id.clone(),
                conversation_id: conversation_id.clone(),
                content_type: upload.content_type,
                file_name: upload.file_name,
                caption: None,
                size_bytes: Some(upload.bytes.len() as i64),
                width: None,
                height: None,
                is_voice_note: false,
                is_gif: false,
                blur_hash: None,
                pointer_json: serde_json::to_string(&SerializableAttachmentPointer::from_proto(&ptr))
                    .ok(),
                local_blob_path: Some(blob_rel),
                downloaded: true,
            });
            uploaded_pointers.push(ptr);
        }
    }

    let quote = match (quote_timestamp_ms, quote_author_aci.clone()) {
        (Some(qts), Some(qauth)) => {
            let author_bin = Uuid::parse_str(&qauth).ok().map(|u| u.as_bytes().to_vec());
            Some(data_message::Quote {
                id: Some(qts as u64),
                author_aci: Some(qauth),
                author_aci_binary: author_bin,
                text: quote_text.clone(),
                ..Default::default()
            })
        }
        _ => None,
    };

    let mut dm = DataMessage {
        body: body.clone(),
        timestamp: Some(ts),
        quote,
        attachments: uploaded_pointers,
        ..Default::default()
    };

    let sent_content = if conversation_id.starts_with("group:") {
        let (mk, revision) = resolve_group_context_for_send(ctx, mgr, &conversation_id).await?;
        dm.group_v2 = Some(GroupContextV2 {
            master_key: Some(mk.to_vec()),
            revision: Some(revision),
            ..Default::default()
        });
        mgr.send_message_to_group(&mk, ContentBody::DataMessage(dm), ts)
            .await
            .map_err(|e| anyhow!("send group message failed: {e}"))?
    } else if let Some(sid_str) = conversation_id.strip_prefix("contact:") {
        let recipient = ServiceId::parse_from_service_id_string(sid_str)
            .ok_or_else(|| anyhow!("invalid recipient ServiceId: {sid_str}"))?;
        mgr.send_message(recipient, ContentBody::DataMessage(dm), ts)
            .await
            .map_err(|e| anyhow!("send direct message failed: {e}"))?
    } else {
        bail!("unknown conversation_id format: {conversation_id}");
    };

    let applied_expire_secs = match &sent_content.body {
        ContentBody::DataMessage(sent_dm) => sent_dm.expire_timer.filter(|t| *t > 0).map(i64::from),
        _ => None,
    };
    let expire_start_ms = applied_expire_secs.map(|_| ts as i64);

    ctx.app_db
        .insert_message(
            &NewMessage {
                id: msg_id.clone(),
                conversation_id: conversation_id.clone(),
                sender_aci: own_aci,
                sender_name: Some("You".to_string()),
                timestamp_ms: ts as i64,
                received_at_ms: ts as i64,
                is_outgoing: true,
                body,
                quote_timestamp_ms,
                quote_author_aci,
                quote_text,
                delivery_status: "sent".to_string(),
                edited: false,
                deleted: false,
                expires_in_seconds: applied_expire_secs,
                expire_start_ms,
                message_kind: "standard".to_string(),
            },
            &local_attachments,
        )
        .await?;
    ctx.app_db.refresh_conversation_preview(&conversation_id).await?;

    let view = ctx
        .app_db
        .get_message(&msg_id)
        .await?
        .ok_or_else(|| anyhow!("sent message missing from DB"))?;
    let _ = ctx.events_tx.send(ServerEvent::MessageNew {
        message: view.clone(),
    });
    if let Some(conv) = ctx.app_db.get_conversation(&conversation_id).await? {
        let _ = ctx
            .events_tx
            .send(ServerEvent::ConversationUpdated { conversation: conv });
    }
    Ok(view)
}

async fn send_reaction_impl(
    ctx: &EngineCtx,
    mgr: &mut Manager<SqliteStore, presage::manager::Registered>,
    conversation_id: String,
    target_author_aci: String,
    target_timestamp_ms: i64,
    emoji: String,
    remove: bool,
) -> Result<()> {
    let ts = now_ms() as u64;
    let own_aci = mgr.registration_data().service_ids.aci().service_id_string();
    let target_uuid = Uuid::parse_str(&target_author_aci).ok();
    let mut dm = DataMessage {
        timestamp: Some(ts),
        reaction: Some(data_message::Reaction {
            emoji: Some(emoji.clone()),
            remove: Some(remove),
            target_author_aci: Some(target_author_aci.clone()),
            target_author_aci_binary: target_uuid.map(|u| u.as_bytes().to_vec()),
            target_sent_timestamp: Some(target_timestamp_ms as u64),
        }),
        ..Default::default()
    };

    send_content_body(ctx, mgr, &conversation_id, &mut dm, ts).await?;

    let msg_id = make_message_id(&conversation_id, &target_author_aci, target_timestamp_ms);
    ctx.app_db
        .upsert_reaction(&msg_id, &own_aci, &emoji, ts as i64, remove)
        .await?;
    let _ = ctx.events_tx.send(ServerEvent::ReactionUpdated {
        conversation_id,
        message_id: msg_id,
        author_aci: own_aci,
        emoji,
        removed: remove,
    });
    Ok(())
}

async fn edit_message_impl(
    ctx: &EngineCtx,
    mgr: &mut Manager<SqliteStore, presage::manager::Registered>,
    conversation_id: String,
    target_timestamp_ms: i64,
    new_body: String,
) -> Result<MessageView> {
    let ts = now_ms() as u64;
    let own_aci = mgr.registration_data().service_ids.aci().service_id_string();
    let mut dm = DataMessage {
        body: Some(new_body.clone()),
        timestamp: Some(ts),
        ..Default::default()
    };
    if conversation_id.starts_with("group:") {
        let (mk, revision) = resolve_group_context_for_send(ctx, mgr, &conversation_id).await?;
        dm.group_v2 = Some(GroupContextV2 {
            master_key: Some(mk.to_vec()),
            revision: Some(revision),
            ..Default::default()
        });
        let edit = EditMessage {
            target_sent_timestamp: Some(target_timestamp_ms as u64),
            data_message: Some(dm),
        };
        mgr.send_message_to_group(&mk, ContentBody::EditMessage(edit), ts)
            .await
            .map_err(|e| anyhow!("edit group message failed: {e}"))?;
    } else if let Some(sid_str) = conversation_id.strip_prefix("contact:") {
        let recipient = ServiceId::parse_from_service_id_string(sid_str)
            .ok_or_else(|| anyhow!("invalid recipient: {sid_str}"))?;
        let edit = EditMessage {
            target_sent_timestamp: Some(target_timestamp_ms as u64),
            data_message: Some(dm),
        };
        mgr.send_message(recipient, ContentBody::EditMessage(edit), ts)
            .await
            .map_err(|e| anyhow!("edit message failed: {e}"))?;
    } else {
        bail!("unknown conversation_id");
    }

    let target_id = make_message_id(&conversation_id, &own_aci, target_timestamp_ms);
    ctx.app_db.edit_message_body(&target_id, &new_body).await?;
    ctx.app_db.refresh_conversation_preview(&conversation_id).await?;
    let updated = ctx
        .app_db
        .get_message(&target_id)
        .await?
        .ok_or_else(|| anyhow!("edited message not found"))?;
    let _ = ctx.events_tx.send(ServerEvent::MessageUpdated {
        message: updated.clone(),
    });
    Ok(updated)
}

async fn delete_message_impl(
    ctx: &EngineCtx,
    mgr: &mut Manager<SqliteStore, presage::manager::Registered>,
    conversation_id: String,
    target_timestamp_ms: i64,
) -> Result<()> {
    let ts = now_ms() as u64;
    let own_aci = mgr.registration_data().service_ids.aci().service_id_string();
    let mut dm = DataMessage {
        timestamp: Some(ts),
        delete: Some(data_message::Delete {
            target_sent_timestamp: Some(target_timestamp_ms as u64),
        }),
        ..Default::default()
    };
    send_content_body(ctx, mgr, &conversation_id, &mut dm, ts).await?;

    let target_id = make_message_id(&conversation_id, &own_aci, target_timestamp_ms);
    let (_marked, blobs) = ctx.app_db.mark_message_deleted(&target_id).await?;
    ctx.remove_blob_files(&blobs);
    ctx.app_db.refresh_conversation_preview(&conversation_id).await?;
    let _ = ctx.events_tx.send(ServerEvent::MessageDeleted {
        conversation_id,
        message_id: target_id,
    });
    Ok(())
}

async fn send_read_receipt_impl(
    mgr: &mut Manager<SqliteStore, presage::manager::Registered>,
    sender_aci: &str,
    timestamps: Vec<u64>,
) -> Result<()> {
    if timestamps.is_empty() {
        return Ok(());
    }
    let settings = mgr.store().load_settings().await.ok().flatten().unwrap_or_default();
    let ts = now_ms() as u64;

    if settings.read_receipts {
        let recipient = ServiceId::parse_from_service_id_string(sender_aci)
            .ok_or_else(|| anyhow!("invalid sender_aci: {sender_aci}"))?;
        let receipt = ReceiptMessage {
            r#type: Some(receipt_message::Type::Read as i32),
            timestamp: timestamps.clone(),
        };
        mgr.send_message(recipient, ContentBody::ReceiptMessage(receipt), ts)
            .await
            .map_err(|e| anyhow!("send read receipt failed: {e}"))?;
    }

    // Always sync read state to own primary device.
    let own_aci = mgr.registration_data().service_ids.aci();
    let sender_bin = Uuid::parse_str(sender_aci).ok().map(|u| u.as_bytes().to_vec());
    let sync = presage::proto::SyncMessage {
        read: timestamps
            .into_iter()
            .map(|t| sync_message::Read {
                sender_aci: Some(sender_aci.to_string()),
                sender_aci_binary: sender_bin.clone(),
                timestamp: Some(t),
            })
            .collect(),
        ..Default::default()
    };
    let _ = mgr
        .send_message(ServiceId::Aci(own_aci), ContentBody::SynchronizeMessage(sync), ts)
        .await;
    Ok(())
}

async fn send_typing_impl(
    ctx: &EngineCtx,
    mgr: &mut Manager<SqliteStore, presage::manager::Registered>,
    conversation_id: &str,
    started: bool,
) -> Result<()> {
    let settings = mgr.store().load_settings().await.ok().flatten().unwrap_or_default();
    if !settings.typing_indicators {
        return Ok(());
    }

    let ts = now_ms() as u64;
    let action = if started {
        typing_message::Action::Started
    } else {
        typing_message::Action::Stopped
    } as i32;

    if conversation_id.starts_with("group:") {
        let (mk, _rev) = resolve_group_context_for_send(ctx, mgr, conversation_id).await?;
        let gv2_id = hex::decode(derive_group_v2_id_hex(mk))?;
        let typing = TypingMessage {
            timestamp: Some(ts),
            action: Some(action),
            group_id: Some(gv2_id),
        };
        mgr.send_message_to_group(&mk, ContentBody::TypingMessage(typing), ts)
            .await
            .map_err(|e| anyhow!("send group typing failed: {e}"))?;
    } else if let Some(sid_str) = conversation_id.strip_prefix("contact:") {
        let recipient = ServiceId::parse_from_service_id_string(sid_str)
            .ok_or_else(|| anyhow!("invalid recipient: {sid_str}"))?;
        let typing = TypingMessage {
            timestamp: Some(ts),
            action: Some(action),
            group_id: None,
        };
        mgr.send_message(recipient, ContentBody::TypingMessage(typing), ts)
            .await
            .map_err(|e| anyhow!("send typing failed: {e}"))?;
    }
    Ok(())
}

fn looks_like_signal_username(raw: &str) -> bool {
    if raw.starts_with('@') {
        return true;
    }
    if raw.starts_with('+') || raw.contains(char::is_whitespace) {
        return false;
    }
    if let Some((base, disc)) = raw.rsplit_once('.') {
        !base.is_empty()
            && disc.len() >= 2
            && disc.chars().all(|c| c.is_ascii_digit())
            && base
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_')
    } else {
        false
    }
}

async fn start_chat_impl(
    ctx: &EngineCtx,
    mgr: &mut Manager<SqliteStore, presage::manager::Registered>,
    identifier: &str,
) -> Result<ConversationRecord> {
    let trimmed = identifier.trim();
    if trimmed.is_empty() {
        bail!("contact identifier cannot be empty");
    }

    let (aci_str, title, phone, username) =
        if let Some(sid) = ServiceId::parse_from_service_id_string(trimmed) {
            let s = sid.service_id_string();
            let name = ctx
                .app_db
                .contact_display_name(&s)
                .await?
                .unwrap_or_else(|| s.clone());
            (s, name, None, None)
        } else if looks_like_signal_username(trimmed) {
            // Always resolve explicit Signal usernames live so stale cached usernames or
            // spoofed contact display names cannot hijack a reassigned username.
            let uname = trimmed.trim_start_matches('@');
            let aci = mgr
                .lookup_username(uname)
                .await
                .map_err(|e| anyhow!("Signal username lookup failed for '{uname}': {e}"))?
                .ok_or_else(|| anyhow!("Signal username '{uname}' not found"))?;
            let aci_s = aci.service_id_string();
            let name = ctx
                .app_db
                .contact_display_name(&aci_s)
                .await?
                .unwrap_or_else(|| uname.to_string());
            (aci_s, name, None, Some(uname.to_string()))
        } else if trimmed.starts_with('+') {
            if let Some(found) = ctx
                .app_db
                .list_contacts()
                .await?
                .into_iter()
                .find(|c| c.phone_number.as_deref() == Some(trimmed))
            {
                (
                    found.aci,
                    found.display_name,
                    found.phone_number,
                    found.username,
                )
            } else {
                bail!(
                    "phone number '{trimmed}' not found in synced contacts (build with --features cdsi for arbitrary phone discovery, or enter a Signal username like name.01)"
                );
            }
        } else if let Some(found) = ctx
            .app_db
            .list_contacts()
            .await?
            .into_iter()
            .find(|c| c.display_name.eq_ignore_ascii_case(trimmed))
        {
            (
                found.aci,
                found.display_name,
                found.phone_number,
                found.username,
            )
        } else {
            let aci = mgr
                .lookup_username(trimmed)
                .await
                .map_err(|e| anyhow!("Signal username lookup failed for '{trimmed}': {e}"))?
                .ok_or_else(|| anyhow!("Signal contact or username '{trimmed}' not found"))?;
            (
                aci.service_id_string(),
                trimmed.to_string(),
                None,
                Some(trimmed.to_string()),
            )
        };

    let conv_id = format!("contact:{aci_str}");
    if let Some(existing) = ctx.app_db.get_conversation(&conv_id).await? {
        return Ok(existing);
    }

    let conv = ConversationRecord {
        id: conv_id.clone(),
        kind: "contact".to_string(),
        title,
        phone_number: phone,
        username,
        avatar_path: None,
        avatar_color: None,
        group_master_key_hex: None,
        group_v2_id_hex: None,
        archived: false,
        pinned_order: None,
        muted_until_ms: None,
        marked_unread: false,
        unread_count: 0,
        expire_timer_seconds: 0,
        blocked: false,
        last_message_ts: Some(now_ms()),
        last_message_preview: None,
        last_message_sender: None,
        member_count: None,
        members_json: None,
        updated_at: now_ms(),
    };
    ctx.app_db.upsert_conversation(&conv, true).await?;
    let _ = ctx.events_tx.send(ServerEvent::ConversationUpdated {
        conversation: conv.clone(),
    });
    Ok(conv)
}

async fn send_content_body(
    ctx: &EngineCtx,
    mgr: &mut Manager<SqliteStore, presage::manager::Registered>,
    conversation_id: &str,
    dm: &mut DataMessage,
    ts: u64,
) -> Result<()> {
    if conversation_id.starts_with("group:") {
        let (mk, revision) = resolve_group_context_for_send(ctx, mgr, conversation_id).await?;
        dm.group_v2 = Some(GroupContextV2 {
            master_key: Some(mk.to_vec()),
            revision: Some(revision),
            ..Default::default()
        });
        mgr.send_message_to_group(&mk, ContentBody::DataMessage(dm.clone()), ts)
            .await
            .map_err(|e| anyhow!("send group action failed: {e}"))?;
    } else if let Some(sid_str) = conversation_id.strip_prefix("contact:") {
        let recipient = ServiceId::parse_from_service_id_string(sid_str)
            .ok_or_else(|| anyhow!("invalid recipient: {sid_str}"))?;
        mgr.send_message(recipient, ContentBody::DataMessage(dm.clone()), ts)
            .await
            .map_err(|e| anyhow!("send direct action failed: {e}"))?;
    } else {
        bail!("unknown conversation_id");
    }
    Ok(())
}

pub fn render_qr_svg(data: &str) -> Result<String> {
    let code = QrCode::new(data.as_bytes()).context("encode linking QR")?;
    Ok(code
        .render::<svg::Color>()
        .min_dimensions(260, 260)
        .dark_color(svg::Color("#111827"))
        .light_color(svg::Color("#ffffff"))
        .quiet_zone(true)
        .build())
}

fn reply_unlinked_error(cmd: EngineCommand) {
    let err = || anyhow!("Signal device is not linked yet");
    reply_all_cmd_errors(cmd, err);
}

fn reply_reconnecting_error(cmd: EngineCommand) {
    let err = || anyhow!("Signal connection is reconnecting; please retry in a moment");
    reply_all_cmd_errors(cmd, err);
}

fn reply_queue_not_drained(cmd: EngineCommand) {
    let err = || anyhow!("still syncing startup messages from Signal; retry in a moment");
    reply_all_cmd_errors(cmd, err);
}

fn reply_busy_error(cmd: EngineCommand) {
    let err = || anyhow!("history transfer in progress; wait or click Skip");
    reply_all_cmd_errors(cmd, err);
}

fn reply_all_cmd_errors(cmd: EngineCommand, err: impl Fn() -> anyhow::Error) {
    match cmd {
        EngineCommand::StartLink { reply, .. } => { let _ = reply.send(Err(err())); }
        EngineCommand::CancelLink { reply } => { let _ = reply.send(Err(err())); }
        EngineCommand::SkipHistoryTransfer { reply } => { let _ = reply.send(Err(err())); }
        EngineCommand::SyncStorage { reply } => { let _ = reply.send(Err(err())); }
        EngineCommand::SendMessage { reply, .. } => { let _ = reply.send(Err(err())); }
        EngineCommand::SendReaction { reply, .. } => { let _ = reply.send(Err(err())); }
        EngineCommand::EditMessage { reply, .. } => { let _ = reply.send(Err(err())); }
        EngineCommand::DeleteMessage { reply, .. } => { let _ = reply.send(Err(err())); }
        EngineCommand::SendReadReceipt { reply, .. } => { let _ = reply.send(Err(err())); }
        EngineCommand::SendTyping { reply, .. } => { let _ = reply.send(Err(err())); }
        EngineCommand::StartChat { reply, .. } => { let _ = reply.send(Err(err())); }
        EngineCommand::FetchAvatar { reply, .. } => { let _ = reply.send(Err(err())); }
        EngineCommand::Unlink { reply, .. } => { let _ = reply.send(Err(err())); }
        EngineCommand::Shutdown => {}
    }
}

fn avatar_cache_key(conversation_id: &str) -> String {
    let digest = Sha256::digest(conversation_id.as_bytes());
    hex::encode(digest)
}

async fn fetch_avatar_impl(
    app_db: &AppStore,
    mgr: &mut Manager<SqliteStore, presage::manager::Registered>,
    conversation_id: &str,
) -> Result<Option<Vec<u8>>> {
    if conversation_id == "self" {
        let reg = mgr.registration_data().clone();
        let aci = reg.service_ids.aci;
        return mgr
            .retrieve_profile_avatar_by_uuid(aci, reg.profile_key())
            .await
            .map_err(|e| anyhow!("fetch own avatar failed: {e}"));
    }

    if let Some(sid_str) = conversation_id.strip_prefix("contact:") {
        let Some(sid) = ServiceId::parse_from_service_id_string(sid_str) else {
            return Ok(None);
        };
        let uuid = sid.raw_uuid();

        let pk_bytes: Option<[u8; 32]> = if let Ok(Some(pk_b64)) =
            app_db.get_contact_profile_key(sid_str).await
        {
            base64::engine::general_purpose::STANDARD
                .decode(&pk_b64)
                .ok()
                .and_then(|v| v.try_into().ok())
        } else {
            None
        };

        let pk_bytes = match pk_bytes {
            Some(arr) => Some(arr),
            None => mgr
                .store()
                .contact_by_id(&sid)
                .await
                .ok()
                .flatten()
                .and_then(|c| c.profile_key.try_into().ok()),
        };

        let Some(arr) = pk_bytes else {
            return Ok(None);
        };
        let profile_key = ProfileKey::create(arr);
        return mgr
            .retrieve_profile_avatar_by_uuid(uuid, profile_key)
            .await
            .map_err(|e| anyhow!("fetch contact avatar failed: {e}"));
    }

    if conversation_id.starts_with("group:") {
        let Some(mk) = app_db.get_group_master_key(conversation_id).await? else {
            return Ok(None);
        };
        let rev = mgr
            .store()
            .group(mk)
            .await
            .ok()
            .flatten()
            .map(|g| g.revision)
            .unwrap_or(0);
        let gctx = GroupContextV2 {
            master_key: Some(mk.to_vec()),
            revision: Some(rev),
            ..Default::default()
        };
        return mgr
            .retrieve_group_avatar(gctx)
            .await
            .map_err(|e| anyhow!("fetch group avatar failed: {e}"));
    }

    Ok(None)
}
