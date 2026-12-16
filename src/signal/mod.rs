pub mod importer;
pub mod transfer;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine;
use futures::{StreamExt, channel::oneshot as futures_oneshot, future, pin_mut};
use presage::libsignal_service::content::{Content, ContentBody, DataMessage, GroupContextV2};
use presage::libsignal_service::protocol::ServiceId;
use presage::libsignal_service::sender::AttachmentSpec;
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
use tokio::sync::{RwLock, broadcast, mpsc, oneshot, watch};
use tracing::{debug, error, info, warn};
use uuid::Uuid;

use crate::config::Config;
use crate::crypto::MasterKeys;
use crate::db::{
    AppStore, ContactRecord, ConversationRecord, MessageView, NewAttachment, NewMessage,
    make_message_id, now_ms,
};
use crate::events::{DeviceStatus, HistoryTransferPhase, LinkState, ServerEvent};
use crate::signal::importer::{SerializableAttachmentPointer, import_archive_file};
use crate::signal::transfer::{
    LINK_CAPABILITY, TempArchiveGuard, TransferArchive, download_transfer_archive,
    wait_for_transfer_archive,
};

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
    DownloadAttachment {
        attachment_id: String,
        reply: oneshot::Sender<Result<Vec<u8>>>,
    },
    Unlink {
        reply: oneshot::Sender<Result<()>>,
    },
    Shutdown,
}

#[derive(Clone)]
pub struct SignalEngineHandle {
    cmd_tx: mpsc::Sender<EngineCommand>,
    status: Arc<RwLock<DeviceStatus>>,
    events_tx: broadcast::Sender<ServerEvent>,
}

impl SignalEngineHandle {
    pub fn spawn(
        config: Config,
        keys: MasterKeys,
        app_db: AppStore,
        events_tx: broadcast::Sender<ServerEvent>,
    ) -> Result<Self> {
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

        let status_clone = status.clone();
        let events_clone = events_tx.clone();
        std::thread::Builder::new()
            .name("signal-engine".to_string())
            .spawn(move || {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("build signal-engine Tokio runtime");
                let local = tokio::task::LocalSet::new();
                local.block_on(&rt, async move {
                    run_engine_loop(config, keys, app_db, status_clone, events_clone, cmd_rx).await;
                });
            })
            .context("spawn signal-engine thread")?;

        Ok(Self {
            cmd_tx,
            status,
            events_tx,
        })
    }

    pub async fn status(&self) -> DeviceStatus {
        self.status.read().await.clone()
    }

    pub fn subscribe(&self) -> broadcast::Receiver<ServerEvent> {
        self.events_tx.subscribe()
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

    pub async fn download_attachment(&self, attachment_id: String) -> Result<Vec<u8>> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(EngineCommand::DownloadAttachment {
                attachment_id,
                reply: tx,
            })
            .await
            .map_err(|_| anyhow!("signal engine stopped"))?;
        rx.await.map_err(|_| anyhow!("signal engine dropped reply"))?
    }

    pub async fn unlink(&self) -> Result<()> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(EngineCommand::Unlink { reply: tx })
            .await
            .map_err(|_| anyhow!("signal engine stopped"))?;
        rx.await.map_err(|_| anyhow!("signal engine dropped reply"))?
    }

    pub async fn shutdown(&self) {
        let _ = self.cmd_tx.send(EngineCommand::Shutdown).await;
    }
}

struct EngineCtx {
    config: Config,
    keys: MasterKeys,
    app_db: AppStore,
    status: Arc<RwLock<DeviceStatus>>,
    events_tx: broadcast::Sender<ServerEvent>,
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
            tokio::fs::create_dir_all(parent).await?;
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
}

async fn run_engine_loop(
    config: Config,
    keys: MasterKeys,
    app_db: AppStore,
    status: Arc<RwLock<DeviceStatus>>,
    events_tx: broadcast::Sender<ServerEvent>,
    mut cmd_rx: mpsc::Receiver<EngineCommand>,
) {
    let ctx = Arc::new(EngineCtx {
        config,
        keys,
        app_db,
        status,
        events_tx,
    });

    let store = match ctx.open_presage_store().await {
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

    loop {
        if let Some(mut mgr) = manager.take() {
            // Sync contacts & groups from Signal Storage Service right after boot/link.
            if let Err(err) = sync_and_mirror(&ctx, &mgr).await {
                warn!(error = %err, "initial storage service sync failed");
            }

            let exit_action = run_connected_loop(&ctx, &mut mgr, &mut cmd_rx).await;
            match exit_action {
                ConnectedExit::Reconnect => {
                    manager = Some(mgr);
                    tokio::time::sleep(Duration::from_secs(3)).await;
                }
                ConnectedExit::Unlinked => {
                    let _ = mgr.store().close().await;
                    ctx.update_status(|s| {
                        s.state = LinkState::Unlinked;
                        s.linked = false;
                        s.phone_number = None;
                        s.aci = None;
                        s.device_id = None;
                        s.qr_svg = None;
                        s.qr_url = None;
                        s.history_transfer = HistoryTransferPhase::Idle;
                        s.last_error = None;
                    })
                    .await;
                }
                ConnectedExit::Shutdown => {
                    let _ = mgr.store().close().await;
                    return;
                }
            }
        } else {
            // Unlinked loop: wait for StartLink or Shutdown.
            let Some(cmd) = cmd_rx.recv().await else {
                return;
            };
            match cmd {
                EngineCommand::Shutdown => return,
                EngineCommand::StartLink { device_name, reply } => {
                    let dev_name = device_name
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or_else(|| ctx.config.device_name.clone());
                    let _ = reply.send(Ok(()));
                    match perform_linking_and_history(&ctx, dev_name, &mut cmd_rx).await {
                        Ok(Some(mgr)) => {
                            manager = Some(mgr);
                        }
                        Ok(None) => {
                            // Cancelled by user or Shutdown
                        }
                        Err(err) => {
                            error!(error = %err, "device linking failed");
                            ctx.update_status(|s| {
                                s.state = LinkState::Unlinked;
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
    device_name: String,
    cmd_rx: &mut mpsc::Receiver<EngineCommand>,
) -> Result<Option<Manager<SqliteStore, presage::manager::Registered>>> {
    let store = ctx.open_presage_store().await?;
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
            // Advertise backup5 so Signal iOS/Android prompts "Transfer message history".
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

    if let Some(key) = ephemeral_key {
        apply_registered_status(ctx, &linked_mgr, LinkState::LinkedSyncingHistory).await;
        ctx.set_history_phase(HistoryTransferPhase::WaitingForPhone)
            .await;

        let (skip_tx, mut skip_rx) = watch::channel(false);
        let reg = linked_mgr.registration_data().clone();
        let own_aci = reg.service_ids.aci();
        let mut presage_store = linked_mgr.store().clone();
        let archive_path: PathBuf = ctx.config.data_dir.join("history-transfer.bin");
        let _guard = TempArchiveGuard(archive_path.clone());

        let transfer_fut = async {
            let answer = wait_for_transfer_archive(&reg, &mut skip_rx).await?;
            match answer {
                TransferArchive::ContinueWithoutUpload => {
                    ctx.set_history_phase(HistoryTransferPhase::Skipped {
                        reason: "Continued without history upload".to_string(),
                    })
                    .await;
                    return Ok::<(), anyhow::Error>(());
                }
                TransferArchive::RelinkRequested => {
                    ctx.set_history_phase(HistoryTransferPhase::Skipped {
                        reason: "Phone requested relink".to_string(),
                    })
                    .await;
                    return Ok(());
                }
                TransferArchive::Uploaded { cdn, key: cdn_key } => {
                    ctx.set_history_phase(HistoryTransferPhase::Downloading {
                        bytes_downloaded: 0,
                        total_bytes: None,
                    })
                    .await;
                    download_transfer_archive(&reg, cdn, &cdn_key, &archive_path, |got, total| {
                        let _ = ctx.events_tx.send(ServerEvent::HistoryTransfer {
                            progress: HistoryTransferPhase::Downloading {
                                bytes_downloaded: got,
                                total_bytes: total,
                            },
                        });
                    })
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
            Ok(())
        };
        pin_mut!(transfer_fut);

        loop {
            tokio::select! {
                res = &mut transfer_fut => {
                    if let Err(err) = res {
                        error!(error = %err, "link-and-sync history transfer failed");
                        ctx.set_history_phase(HistoryTransferPhase::Failed {
                            error: err.to_string(),
                        }).await;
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

    apply_registered_status(ctx, &linked_mgr, LinkState::Connected).await;
    Ok(Some(linked_mgr))
}

enum ConnectedExit {
    Reconnect,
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

    // Clone manager handle for sending while the receive stream runs, or multiplex via stream + commands.
    // presage's receive_messages takes &mut self, so we open a second Manager loaded on the same SqliteStore
    // for outbound RPCs while `recv_mgr` owns the receive WebSocket stream!
    let mut send_mgr = match Manager::load_registered(mgr.store().clone()).await {
        Ok(m) => m,
        Err(err) => {
            error!(error = %err, "failed to open secondary manager handle");
            return ConnectedExit::Reconnect;
        }
    };

    let stream = match mgr.receive_messages().await {
        Ok(s) => s,
        Err(err) => {
            error!(error = %err, "failed to start Signal receive stream");
            ctx.update_status(|s| {
                s.state = LinkState::Reconnecting;
                s.last_error = Some(err.to_string());
            })
            .await;
            return ConnectedExit::Reconnect;
        }
    };
    pin_mut!(stream);
    info!("Signal receive WebSocket connected");

    loop {
        tokio::select! {
            maybe_item = stream.next() => {
                match maybe_item {
                    Some(Received::QueueEmpty) => {
                        debug!("Signal receive queue drained");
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
                        return ConnectedExit::Reconnect;
                    }
                }
            }
            maybe_cmd = cmd_rx.recv() => {
                let Some(cmd) = maybe_cmd else {
                    return ConnectedExit::Shutdown;
                };
                match cmd {
                    EngineCommand::Shutdown => return ConnectedExit::Shutdown,
                    EngineCommand::Unlink { reply } => {
                        let res = async {
                            let _ = send_mgr.unlink_self().await;
                            let mut s = send_mgr.store().clone();
                            s.clear_registration().await.map_err(|e| anyhow!("{e}"))?;
                            ctx.app_db.clear_signal_data().await?;
                            Ok(())
                        }.await;
                        let _ = reply.send(res);
                        return ConnectedExit::Unlinked;
                    }
                    cmd => {
                        handle_connected_command(ctx, &mut send_mgr, cmd).await;
                    }
                }
            }
        }
    }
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
            let res = send_typing_impl(mgr, &conversation_id, started).await;
            let _ = reply.send(res);
        }
        EngineCommand::StartChat { identifier, reply } => {
            let res = start_chat_impl(ctx, mgr, &identifier).await;
            let _ = reply.send(res);
        }
        EngineCommand::DownloadAttachment {
            attachment_id,
            reply,
        } => {
            let res = download_attachment_impl(ctx, mgr, &attachment_id).await;
            let _ = reply.send(res);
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
                .upsert_contact(&ContactRecord {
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
            // Update existing conversation titles/phones if already present
            let conv_id = format!("contact:{aci}");
            if let Some(mut existing) = ctx.app_db.get_conversation(&conv_id).await?
                && (existing.title != title || existing.phone_number != phone)
            {
                existing.title = title;
                existing.phone_number = phone;
                existing.updated_at = now_ms();
                ctx.app_db.upsert_conversation(&existing).await?;
            }
            contacts_count += 1;
        }
    }

    if let Ok(iter) = store.groups().await {
        for item in iter {
            let Ok((master_key, g)) = item else { continue };
            let mk_hex = hex::encode(master_key);
            let conv_id = format!("group:{mk_hex}");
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
                .upsert_conversation(&ConversationRecord {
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
                })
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

async fn handle_incoming_content(
    ctx: &EngineCtx,
    mgr: &Manager<SqliteStore, presage::manager::Registered>,
    content: Content,
) -> Result<()> {
    let own_aci = mgr.registration_data().service_ids.aci().service_id_string();
    let sender_aci = content.metadata.sender.service_id_string();
    let received_ms = now_ms();

    let meta_ts = content.metadata.client_timestamp.timestamp_millis() as u64;

    match content.body {
        ContentBody::DataMessage(dm) => {
            let conv_id = resolve_dm_conversation(ctx, &dm, &sender_aci, &own_aci).await?;
            let ts = dm.timestamp.unwrap_or(meta_ts) as i64;
            process_data_message(ctx, &conv_id, &sender_aci, &own_aci, ts, received_ms, false, dm)
                .await?;
        }
        ContentBody::EditMessage(edit) => {
            let target_ts = edit.target_sent_timestamp.unwrap_or(0) as i64;
            if let Some(dm) = edit.data_message {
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
            match sync.content {
                Some(sync_message::Content::Sent(sent)) => {
                    let ts = sent.timestamp.unwrap_or(meta_ts) as i64;
                    if let Some(edit) = sent.edit_message {
                        let target_ts = edit.target_sent_timestamp.unwrap_or(0) as i64;
                        if let Some(dm) = edit.data_message {
                            let peer_aci = sent
                                .destination_service_id
                                .clone()
                                .unwrap_or_else(|| own_aci.clone());
                            let conv_id =
                                resolve_dm_conversation(ctx, &dm, &peer_aci, &own_aci).await?;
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
                        let peer_aci = sent
                            .destination_service_id
                            .clone()
                            .unwrap_or_else(|| own_aci.clone());
                        let conv_id =
                            resolve_dm_conversation(ctx, &dm, &peer_aci, &own_aci).await?;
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
                let sender = read.sender_aci.or_else(|| {
                    read.sender_aci_binary
                        .as_deref()
                        .and_then(|b| Uuid::from_slice(b).ok())
                        .map(|u| u.to_string())
                });
                if let Some(sender) = sender
                    && let Some(ts) = read.timestamp
                {
                    let conv_id = format!("contact:{sender}");
                    let _ = ctx.app_db.mark_conversation_read(&conv_id).await;
                    let _ = ctx
                        .app_db
                        .update_delivery_status(&sender, ts as i64, "read")
                        .await;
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
                    .update_delivery_status(&own_aci, ts as i64, status)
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
                // Find group by matching or fallback to sender contact
                format!("group:{}", hex::encode(gid))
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

async fn resolve_dm_conversation(
    ctx: &EngineCtx,
    dm: &DataMessage,
    peer_aci: &str,
    own_aci: &str,
) -> Result<String> {
    if let Some(gv2) = &dm.group_v2
        && let Some(mk) = &gv2.master_key
        && mk.len() == 32
    {
        let conv_id = format!("group:{}", hex::encode(mk));
        if ctx.app_db.get_conversation(&conv_id).await?.is_none() {
            ctx.app_db
                .upsert_conversation(&ConversationRecord {
                    id: conv_id.clone(),
                    kind: "group".to_string(),
                    title: "Group".to_string(),
                    phone_number: None,
                    username: None,
                    avatar_path: None,
                    avatar_color: None,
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
                })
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
            .upsert_conversation(&ConversationRecord {
                id: conv_id.clone(),
                kind: if is_self { "self" } else { "contact" }.to_string(),
                title,
                phone_number: None,
                username: None,
                avatar_path: None,
                avatar_color: None,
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
            })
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
    // Handle reaction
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

    // Handle remote delete
    if let Some(delete) = dm.delete {
        if let Some(target_ts) = delete.target_sent_timestamp {
            let target_id = make_message_id(conv_id, sender_aci, target_ts as i64);
            if ctx.app_db.mark_message_deleted(&target_id).await? {
                let _ = ctx.app_db.refresh_conversation_preview(conv_id).await;
                let _ = ctx.events_tx.send(ServerEvent::MessageDeleted {
                    conversation_id: conv_id.to_string(),
                    message_id: target_id,
                });
            }
        }
        return Ok(());
    }

    // Ignore empty control-only DataMessages (e.g. timer updates with no body/attachments/sticker)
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
            q.author_aci.clone(),
            q.text.clone(),
        ),
        None => (None, None, None),
    };

    let attachments: Vec<NewAttachment> = dm
        .attachments
        .iter()
        .map(|ptr| proto_ptr_to_new_attachment(ptr, &msg_id, conv_id))
        .collect();

    let message_kind = if dm.sticker.is_some() {
        "sticker"
    } else if dm.is_view_once.unwrap_or(false) {
        "view_once"
    } else {
        "standard"
    };

    ctx.app_db
        .insert_message(
            &NewMessage {
                id: msg_id.clone(),
                conversation_id: conv_id.to_string(),
                sender_aci: sender_aci.to_string(),
                sender_name,
                timestamp_ms,
                received_at_ms,
                is_outgoing,
                body: dm.body,
                quote_timestamp_ms: quote_ts,
                quote_author_aci: quote_author,
                quote_text,
                delivery_status: if is_outgoing { "sent" } else { "delivered" }.to_string(),
                edited: false,
                deleted: false,
                expires_in_seconds: dm.expire_timer.map(i64::from),
                expire_start_ms: None,
                message_kind: message_kind.to_string(),
            },
            &attachments,
        )
        .await?;

    if !is_outgoing {
        ctx.app_db.increment_unread(conv_id).await?;
    }
    ctx.app_db.refresh_conversation_preview(conv_id).await?;

    if let Some(view) = ctx.app_db.get_message(&msg_id).await? {
        let _ = ctx.events_tx.send(ServerEvent::MessageNew { message: view });
    }
    if let Some(conv) = ctx.app_db.get_conversation(conv_id).await? {
        let _ = ctx
            .events_tx
            .send(ServerEvent::ConversationUpdated { conversation: conv });
    }

    Ok(())
}

fn proto_ptr_to_new_attachment(
    ptr: &AttachmentPointer,
    message_id: &str,
    conv_id: &str,
) -> NewAttachment {
    let flags = ptr.flags.unwrap_or(0);
    NewAttachment {
        id: Uuid::new_v4().to_string(),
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
        tokio::fs::create_dir_all(ctx.config.attachments_dir()).await?;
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

        for (res, upload) in results.into_iter().zip(uploads) {
            let ptr = res.map_err(|e| anyhow!("attachment CDN upload failed: {e}"))?;
            let att_id = Uuid::new_v4().to_string();
            let blob_rel = format!("{att_id}.enc");
            let blob_path = ctx.config.attachments_dir().join(&blob_rel);
            let enc = ctx.keys.encrypt_blob(att_id.as_bytes(), &upload.bytes)?;
            tokio::fs::write(&blob_path, &enc).await?;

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
        (Some(qts), Some(qauth)) => Some(data_message::Quote {
            id: Some(qts as u64),
            author_aci: Some(qauth),
            text: quote_text.clone(),
            ..Default::default()
        }),
        _ => None,
    };

    let mut dm = DataMessage {
        body: body.clone(),
        timestamp: Some(ts),
        quote,
        attachments: uploaded_pointers,
        ..Default::default()
    };

    if let Some(mk_hex) = conversation_id.strip_prefix("group:") {
        let mk_bytes = hex::decode(mk_hex).context("invalid group conversation id")?;
        if mk_bytes.len() != 32 {
            bail!("invalid group master key length");
        }
        dm.group_v2 = Some(GroupContextV2 {
            master_key: Some(mk_bytes.clone()),
            revision: Some(0),
            ..Default::default()
        });
        mgr.send_message_to_group(&mk_bytes, ContentBody::DataMessage(dm), ts)
            .await
            .map_err(|e| anyhow!("send group message failed: {e}"))?;
    } else if let Some(sid_str) = conversation_id.strip_prefix("contact:") {
        let recipient = ServiceId::parse_from_service_id_string(sid_str)
            .ok_or_else(|| anyhow!("invalid recipient ServiceId: {sid_str}"))?;
        mgr.send_message(recipient, ContentBody::DataMessage(dm), ts)
            .await
            .map_err(|e| anyhow!("send direct message failed: {e}"))?;
    } else {
        bail!("unknown conversation_id format: {conversation_id}");
    }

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
                expires_in_seconds: None,
                expire_start_ms: None,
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

    send_content_body(mgr, &conversation_id, &mut dm, ts).await?;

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
    if let Some(mk_hex) = conversation_id.strip_prefix("group:") {
        let mk_bytes = hex::decode(mk_hex)?;
        dm.group_v2 = Some(GroupContextV2 {
            master_key: Some(mk_bytes.clone()),
            revision: Some(0),
            ..Default::default()
        });
        let edit = EditMessage {
            target_sent_timestamp: Some(target_timestamp_ms as u64),
            data_message: Some(dm),
        };
        mgr.send_message_to_group(&mk_bytes, ContentBody::EditMessage(edit), ts)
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
    send_content_body(mgr, &conversation_id, &mut dm, ts).await?;

    let target_id = make_message_id(&conversation_id, &own_aci, target_timestamp_ms);
    ctx.app_db.mark_message_deleted(&target_id).await?;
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
    let ts = now_ms() as u64;
    let recipient = ServiceId::parse_from_service_id_string(sender_aci)
        .ok_or_else(|| anyhow!("invalid sender_aci: {sender_aci}"))?;
    let receipt = ReceiptMessage {
        r#type: Some(receipt_message::Type::Read as i32),
        timestamp: timestamps.clone(),
    };
    mgr.send_message(recipient, ContentBody::ReceiptMessage(receipt), ts)
        .await
        .map_err(|e| anyhow!("send read receipt failed: {e}"))?;

    // Also sync read status to own primary device.
    let own_aci = mgr.registration_data().service_ids.aci();
    let sync = presage::proto::SyncMessage {
        read: timestamps
            .into_iter()
            .map(|t| sync_message::Read {
                sender_aci: Some(sender_aci.to_string()),
                timestamp: Some(t),
                ..Default::default()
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
    mgr: &mut Manager<SqliteStore, presage::manager::Registered>,
    conversation_id: &str,
    started: bool,
) -> Result<()> {
    let ts = now_ms() as u64;
    let action = if started {
        typing_message::Action::Started
    } else {
        typing_message::Action::Stopped
    } as i32;

    if let Some(mk_hex) = conversation_id.strip_prefix("group:") {
        let mk_bytes = hex::decode(mk_hex)?;
        let typing = TypingMessage {
            timestamp: Some(ts),
            action: Some(action),
            group_id: None,
        };
        mgr.send_message_to_group(&mk_bytes, ContentBody::TypingMessage(typing), ts)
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

async fn start_chat_impl(
    ctx: &EngineCtx,
    mgr: &mut Manager<SqliteStore, presage::manager::Registered>,
    identifier: &str,
) -> Result<ConversationRecord> {
    let trimmed = identifier.trim();
    if trimmed.is_empty() {
        bail!("contact identifier cannot be empty");
    }

    // 1. Direct UUID / ServiceId
    let (aci_str, title, phone, username) =
        if let Some(sid) = ServiceId::parse_from_service_id_string(trimmed) {
            let s = sid.service_id_string();
            let name = ctx
                .app_db
                .contact_display_name(&s)
                .await?
                .unwrap_or_else(|| s.clone());
            (s, name, None, None)
        } else if let Some(found) = ctx
            .app_db
            .list_contacts()
            .await?
            .into_iter()
            .find(|c| {
                c.phone_number.as_deref() == Some(trimmed)
                    || c.username
                        .as_deref()
                        .is_some_and(|u| u.eq_ignore_ascii_case(trimmed.trim_start_matches('@')))
                    || c.display_name.eq_ignore_ascii_case(trimmed)
            })
        {
            (
                found.aci,
                found.display_name,
                found.phone_number,
                found.username,
            )
        } else if !trimmed.starts_with('+') {
            // 2. Try Signal username lookup (e.g. alice.01)
            let uname = trimmed.trim_start_matches('@');
            let aci = mgr
                .lookup_username(uname)
                .await
                .map_err(|e| anyhow!("Signal username lookup failed for '{uname}': {e}"))?
                .ok_or_else(|| anyhow!("Signal username '{uname}' not found"))?;
            (
                aci.service_id_string(),
                uname.to_string(),
                None,
                Some(uname.to_string()),
            )
        } else {
            bail!(
                "phone number '{trimmed}' not found in synced contacts (build with --features cdsi for arbitrary phone discovery, or enter a Signal username like name.01)"
            );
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
    ctx.app_db.upsert_conversation(&conv).await?;
    let _ = ctx.events_tx.send(ServerEvent::ConversationUpdated {
        conversation: conv.clone(),
    });
    Ok(conv)
}

async fn download_attachment_impl(
    ctx: &EngineCtx,
    mgr: &Manager<SqliteStore, presage::manager::Registered>,
    attachment_id: &str,
) -> Result<Vec<u8>> {
    let row = ctx
        .app_db
        .get_attachment(attachment_id)
        .await?
        .ok_or_else(|| anyhow!("attachment not found"))?;

    if row.view.downloaded
        && let Some(rel) = &row.local_blob_path
    {
        let full = ctx.config.attachments_dir().join(rel);
        if let Ok(enc) = tokio::fs::read(&full).await {
            return ctx.keys.decrypt_blob(attachment_id.as_bytes(), &enc);
        }
    }

    let ptr_json = row
        .pointer_json
        .as_deref()
        .ok_or_else(|| anyhow!("attachment has no Signal CDN pointer (likely older than 45 days)"))?;
    let ser_ptr: SerializableAttachmentPointer = serde_json::from_str(ptr_json)?;
    let proto_ptr = ser_ptr.to_proto()?;

    match mgr.get_attachment(&proto_ptr).await {
        Ok(plaintext) => {
            tokio::fs::create_dir_all(ctx.config.attachments_dir()).await?;
            let blob_rel = format!("{attachment_id}.enc");
            let blob_path = ctx.config.attachments_dir().join(&blob_rel);
            let enc = ctx.keys.encrypt_blob(attachment_id.as_bytes(), &plaintext)?;
            tokio::fs::write(&blob_path, &enc).await?;
            ctx.app_db
                .mark_attachment_downloaded(attachment_id, &blob_rel, plaintext.len() as i64)
                .await?;
            Ok(plaintext)
        }
        Err(err) => {
            let msg = format!("CDN download failed: {err}");
            let _ = ctx.app_db.mark_attachment_error(attachment_id, &msg).await;
            Err(anyhow!(msg))
        }
    }
}

async fn send_content_body(
    mgr: &mut Manager<SqliteStore, presage::manager::Registered>,
    conversation_id: &str,
    dm: &mut DataMessage,
    ts: u64,
) -> Result<()> {
    if let Some(mk_hex) = conversation_id.strip_prefix("group:") {
        let mk_bytes = hex::decode(mk_hex)?;
        dm.group_v2 = Some(GroupContextV2 {
            master_key: Some(mk_bytes.clone()),
            revision: Some(0),
            ..Default::default()
        });
        mgr.send_message_to_group(&mk_bytes, ContentBody::DataMessage(dm.clone()), ts)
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
    match cmd {
        EngineCommand::SyncStorage { reply } => { let _ = reply.send(Err(err())); }
        EngineCommand::SendMessage { reply, .. } => { let _ = reply.send(Err(err())); }
        EngineCommand::SendReaction { reply, .. } => { let _ = reply.send(Err(err())); }
        EngineCommand::EditMessage { reply, .. } => { let _ = reply.send(Err(err())); }
        EngineCommand::DeleteMessage { reply, .. } => { let _ = reply.send(Err(err())); }
        EngineCommand::SendReadReceipt { reply, .. } => { let _ = reply.send(Err(err())); }
        EngineCommand::SendTyping { reply, .. } => { let _ = reply.send(Err(err())); }
        EngineCommand::StartChat { reply, .. } => { let _ = reply.send(Err(err())); }
        EngineCommand::DownloadAttachment { reply, .. } => { let _ = reply.send(Err(err())); }
        EngineCommand::Unlink { reply } => { let _ = reply.send(Err(err())); }
        _ => {}
    }
}

fn reply_busy_error(cmd: EngineCommand) {
    let err = || anyhow!("history transfer in progress; wait or click Skip");
    match cmd {
        EngineCommand::StartLink { reply, .. } => { let _ = reply.send(Err(err())); }
        EngineCommand::CancelLink { reply } => { let _ = reply.send(Err(err())); }
        EngineCommand::SyncStorage { reply } => { let _ = reply.send(Err(err())); }
        EngineCommand::SendMessage { reply, .. } => { let _ = reply.send(Err(err())); }
        EngineCommand::SendReaction { reply, .. } => { let _ = reply.send(Err(err())); }
        EngineCommand::EditMessage { reply, .. } => { let _ = reply.send(Err(err())); }
        EngineCommand::DeleteMessage { reply, .. } => { let _ = reply.send(Err(err())); }
        EngineCommand::SendReadReceipt { reply, .. } => { let _ = reply.send(Err(err())); }
        EngineCommand::SendTyping { reply, .. } => { let _ = reply.send(Err(err())); }
        EngineCommand::StartChat { reply, .. } => { let _ = reply.send(Err(err())); }
        EngineCommand::DownloadAttachment { reply, .. } => { let _ = reply.send(Err(err())); }
        EngineCommand::Unlink { reply } => { let _ = reply.send(Err(err())); }
        _ => {}
    }
}
