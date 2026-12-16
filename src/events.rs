use serde::{Deserialize, Serialize};

use crate::db::{ConversationRecord, MessageView};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "phase", rename_all = "snake_case")]
pub enum HistoryTransferPhase {
    Idle,
    WaitingForPhone,
    Downloading {
        bytes_downloaded: u64,
        total_bytes: Option<u64>,
    },
    Importing {
        messages_imported: u64,
        contacts_imported: u64,
        groups_imported: u64,
    },
    Completed {
        messages_imported: u64,
        contacts_imported: u64,
        groups_imported: u64,
    },
    Skipped {
        reason: String,
    },
    Failed {
        error: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum LinkState {
    Unlinked,
    AwaitingQrScan,
    LinkedSyncingHistory,
    Connected,
    Reconnecting,
    Error,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceStatus {
    pub state: LinkState,
    pub linked: bool,
    pub phone_number: Option<String>,
    pub aci: Option<String>,
    pub device_name: Option<String>,
    pub device_id: Option<u32>,
    pub qr_svg: Option<String>,
    pub qr_url: Option<String>,
    pub history_transfer: HistoryTransferPhase,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerEvent {
    Status {
        status: DeviceStatus,
    },
    LinkQr {
        qr_svg: String,
        qr_url: String,
    },
    HistoryTransfer {
        progress: HistoryTransferPhase,
    },
    ConversationUpdated {
        conversation: ConversationRecord,
    },
    MessageNew {
        message: MessageView,
    },
    MessageUpdated {
        message: MessageView,
    },
    MessageDeleted {
        conversation_id: String,
        message_id: String,
    },
    ReactionUpdated {
        conversation_id: String,
        message_id: String,
        author_aci: String,
        emoji: String,
        removed: bool,
    },
    ReceiptUpdated {
        conversation_id: String,
        message_id: String,
        delivery_status: String,
    },
    Typing {
        conversation_id: String,
        sender_aci: String,
        started: bool,
    },
    SyncCompleted {
        contacts: usize,
        groups: usize,
    },
    Notice {
        level: String,
        message: String,
    },
}
