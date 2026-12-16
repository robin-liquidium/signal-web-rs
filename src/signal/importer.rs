//! Streaming importer for Signal's encrypted Link-and-Sync backup archive (`Backup.proto`).
//!
//! Uses Signal's official `libsignal-message-backup` crate (`FramesReader` + `VarintDelimitedReader`)
//! to authenticate (HMAC-SHA256), decrypt (AES-256-CBC), decompress (gzip), and parse every
//! length-delimited `Frame` into both `AppStore` (SQLCipher + FTS5) and optionally `presage::SqliteStore`.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use anyhow::{Context, Result};
use base64::Engine;
use futures::AsyncReadExt;
use libsignal_account_keys::BackupKey;
use libsignal_message_backup::frame::{FileReaderFactory, FramesReader, VerifyHmac};
use libsignal_message_backup::key::MessageBackupKey;
use libsignal_message_backup::parse::VarintDelimitedReader;
use libsignal_message_backup::proto::backup as bp;
use presage::libsignal_service::groups_v2::{AccessRequired, Role, Timer};
use presage::libsignal_service::prelude::{ProfileKey, Uuid};
use presage::libsignal_service::protocol::Aci;
use presage::model::contacts::Contact as PresageContact;
use presage::model::groups::{AccessControl, Group as PresageGroup, Member as PresageMember};
use presage::proto::{AttachmentPointer, attachment_pointer};
use presage::store::ContentsStore;
use presage_store_sqlite::SqliteStore;
use protobuf::Message as _;
use tracing::{debug, info, warn};

use crate::db::{
    AppStore, ContactRecord, ConversationRecord, NewAttachment, NewMessage, make_message_id, now_ms,
};

#[derive(Debug, Default, Clone)]
pub struct ImportStats {
    pub contacts: u64,
    pub groups: u64,
    pub chats: u64,
    pub messages: u64,
    pub reactions: u64,
    pub attachments: u64,
    pub skipped_frames: u64,
}

#[derive(Debug, Clone)]
enum ResolvedRecipient {
    SelfUser {
        aci: String,
    },
    Contact {
        aci: Option<String>,
        pni: Option<String>,
        phone: Option<String>,
        username: Option<String>,
        display_name: String,
        profile_key: Option<Vec<u8>>,
        blocked: bool,
        avatar_color: Option<String>,
    },
    Group {
        master_key: [u8; 32],
        master_key_hex: String,
        title: String,
        avatar_url: Option<String>,
        blocked: bool,
        avatar_color: Option<String>,
        members: Vec<GroupMemberSeed>,
        revision: u32,
        description: Option<String>,
        invite_link_password: Vec<u8>,
        expire_timer_seconds: u32,
    },
    Unsupported,
}

#[derive(Debug, Clone)]
struct GroupMemberSeed {
    aci_bytes: [u8; 16],
    role_i32: i32,
    joined_at_version: u32,
    label_emoji: Option<String>,
    label_string: Option<String>,
}

#[derive(Debug, Clone)]
struct ChatMeta {
    conversation_id: String,
}

pub fn derive_transfer_backup_key(ephemeral_key: [u8; 32], aci: &Aci) -> MessageBackupKey {
    let backup_key: BackupKey = BackupKey(ephemeral_key);
    let backup_id = backup_key.derive_backup_id(aci);
    MessageBackupKey::derive(&backup_key, &backup_id, None)
}

/// Decrypt, verify HMAC, and stream-import a Signal Link-and-Sync backup archive.
pub async fn import_archive_file<F>(
    ephemeral_key: [u8; 32],
    own_aci: &Aci,
    archive_path: &Path,
    app_db: &AppStore,
    mut presage_store: Option<&mut SqliteStore>,
    mut on_progress: F,
) -> Result<ImportStats>
where
    F: FnMut(&ImportStats),
{
    let key = derive_transfer_backup_key(ephemeral_key, own_aci);
    let frames = FramesReader::new(&key, FileReaderFactory { path: archive_path })
        .await
        .map_err(|e| anyhow::anyhow!("failed to decrypt/validate history archive: {e}"))?;
    let mut reader = VarintDelimitedReader::new(frames);

    let own_aci_str = own_aci.service_id_string();
    let mut stats = ImportStats::default();
    let mut recipients: HashMap<u64, ResolvedRecipient> = HashMap::new();
    let mut profile_keys_by_aci: HashMap<[u8; 16], ProfileKey> = HashMap::new();
    let mut chats: HashMap<u64, ChatMeta> = HashMap::new();
    let mut touched_conversations: HashSet<String> = HashSet::new();
    let mut deferred_groups: Vec<(u64, ResolvedRecipient)> = Vec::new();

    let mut is_first_frame = true;
    let mut last_reported_msgs = 0u64;

    while let Some(raw_frame) = reader
        .read_next()
        .await
        .context("read next frame from history archive")?
    {
        if is_first_frame {
            is_first_frame = false;
            if let Ok(info_msg) = bp::BackupInfo::parse_from_bytes(&raw_frame) {
                info!(
                    version = info_msg.version,
                    backup_time_ms = info_msg.backupTimeMs,
                    "decoded Signal backup header"
                );
            }
            continue;
        }

        let frame = match bp::Frame::parse_from_bytes(&raw_frame) {
            Ok(f) => f,
            Err(err) => {
                warn!(error = %err, "skipping malformed Backup.proto frame");
                stats.skipped_frames += 1;
                continue;
            }
        };

        match frame.item {
            Some(bp::frame::Item::Recipient(r)) => {
                let id = r.id;
                let resolved = resolve_recipient(&r, &own_aci_str);
                match &resolved {
                    ResolvedRecipient::Contact {
                        aci,
                        pni,
                        phone,
                        username,
                        display_name,
                        profile_key,
                        blocked,
                        ..
                    } => {
                        if let Some(aci_s) = aci {
                            if let Some(pk_bytes) = profile_key
                                && let Ok(pk_arr) = <[u8; 32]>::try_from(pk_bytes.as_slice())
                                && let Ok(u) = Uuid::parse_str(aci_s)
                            {
                                profile_keys_by_aci.insert(*u.as_bytes(), ProfileKey::create(pk_arr));
                            }
                            let pk_b64 = profile_key
                                .as_ref()
                                .map(|b| base64::engine::general_purpose::STANDARD.encode(b));
                            app_db
                                .upsert_contact(&ContactRecord {
                                    aci: aci_s.clone(),
                                    pni: pni.clone(),
                                    phone_number: phone.clone(),
                                    username: username.clone(),
                                    display_name: display_name.clone(),
                                    profile_key_b64: pk_b64,
                                    avatar_path: None,
                                    blocked: *blocked,
                                    updated_at: now_ms(),
                                })
                                .await?;

                            if let Some(ps) = presage_store.as_deref_mut()
                                && let Ok(uuid) = Uuid::parse_str(aci_s)
                            {
                                let contact = PresageContact {
                                    uuid,
                                    phone_number: phone.as_deref().and_then(|p| p.parse().ok()),
                                    name: display_name.clone(),
                                    verified: Default::default(),
                                    profile_key: profile_key.clone().unwrap_or_default(),
                                    expire_timer: 0,
                                    expire_timer_version: 2,
                                    inbox_position: 0,
                                    avatar: None,
                                };
                                if let Err(err) = ps.save_contact(&contact).await {
                                    debug!(error = %err, "failed to save imported contact into presage store");
                                }
                            }
                            stats.contacts += 1;
                        }
                    }
                    ResolvedRecipient::Group { .. } => {
                        deferred_groups.push((id, resolved.clone()));
                        stats.groups += 1;
                    }
                    ResolvedRecipient::SelfUser { aci } => {
                        app_db
                            .upsert_contact(&ContactRecord {
                                aci: aci.clone(),
                                pni: None,
                                phone_number: None,
                                username: None,
                                display_name: "Note to Self".to_string(),
                                profile_key_b64: None,
                                avatar_path: None,
                                blocked: false,
                                updated_at: now_ms(),
                            })
                            .await?;
                    }
                    ResolvedRecipient::Unsupported => {
                        stats.skipped_frames += 1;
                    }
                }
                recipients.insert(id, resolved);
            }
            Some(bp::frame::Item::Chat(chat)) => {
                if let Some(recipient) = recipients.get(&chat.recipientId) {
                    if let Some(conv) = build_conversation_from_chat(&chat, recipient, &recipients) {
                        let conv_id = conv.id.clone();
                        app_db.upsert_conversation(&conv).await?;
                        touched_conversations.insert(conv_id.clone());
                        chats.insert(
                            chat.id,
                            ChatMeta {
                                conversation_id: conv_id,
                            },
                        );
                        stats.chats += 1;
                    } else {
                        stats.skipped_frames += 1;
                    }
                } else {
                    stats.skipped_frames += 1;
                }
            }
            Some(bp::frame::Item::ChatItem(item)) => {
                if let Some(chat_meta) = chats.get(&item.chatId) {
                    import_chat_item(
                        &item,
                        chat_meta,
                        &own_aci_str,
                        &recipients,
                        app_db,
                        &mut stats,
                    )
                    .await?;
                    touched_conversations.insert(chat_meta.conversation_id.clone());
                    if stats.messages >= last_reported_msgs + 250 {
                        last_reported_msgs = stats.messages;
                        on_progress(&stats);
                    }
                } else {
                    stats.skipped_frames += 1;
                }
            }
            _ => {
                stats.skipped_frames += 1;
            }
        }
    }

    // Drain any trailing zero padding and re-verify full-stream HMAC.
    let mut rest = reader.into_inner();
    let mut drain = Vec::new();
    rest.read_to_end(&mut drain)
        .await
        .context("drain trailing archive padding")?;
    rest.verify_hmac()
        .await
        .map_err(|e| anyhow::anyhow!("history archive final HMAC verification failed: {e}"))?;

    // Persist deferred groups into presage store once all contact profile keys are collected.
    if let Some(ps) = presage_store {
        for (_rid, resolved) in deferred_groups {
            if let ResolvedRecipient::Group {
                master_key,
                title,
                avatar_url,
                members,
                revision,
                description,
                invite_link_password,
                expire_timer_seconds,
                ..
            } = resolved
            {
                let presage_members: Vec<PresageMember> = members
                    .into_iter()
                    .map(|m| {
                        let aci = Aci::from_uuid_bytes(m.aci_bytes);
                        let profile_key = profile_keys_by_aci
                            .get(&m.aci_bytes)
                            .copied()
                            .unwrap_or_else(|| ProfileKey::create([0u8; 32]));
                        let role = if m.role_i32 == 2 {
                            Role::Administrator
                        } else {
                            Role::Default
                        };
                        PresageMember {
                            aci,
                            role,
                            profile_key,
                            joined_at_revision: m.joined_at_version,
                            label: m.label_string,
                            label_emoji: m.label_emoji,
                        }
                    })
                    .collect();

                let group = PresageGroup {
                    title,
                    avatar: avatar_url.unwrap_or_default(),
                    disappearing_messages_timer: if expire_timer_seconds > 0 {
                        Some(Timer {
                            duration: expire_timer_seconds,
                        })
                    } else {
                        None
                    },
                    access_control: Some(AccessControl {
                        attributes: AccessRequired::Member,
                        members: AccessRequired::Member,
                        add_from_invite_link: AccessRequired::Administrator,
                        member_label: AccessRequired::Member,
                    }),
                    revision,
                    members: presage_members,
                    pending_members: vec![],
                    requesting_members: vec![],
                    invite_link_password,
                    description,
                };
                if let Err(err) = ps.save_group(master_key, group).await {
                    debug!(error = %err, "failed to save imported group into presage store");
                }
            }
        }
    }

    // Refresh last-message previews for every imported conversation.
    for conv_id in touched_conversations {
        let _ = app_db.refresh_conversation_preview(&conv_id).await;
    }

    on_progress(&stats);
    info!(?stats, "completed link-and-sync history archive import");
    Ok(stats)
}

fn resolve_recipient(r: &bp::Recipient, own_aci: &str) -> ResolvedRecipient {
    match &r.destination {
        Some(bp::recipient::Destination::Self_(_)) => ResolvedRecipient::SelfUser {
            aci: own_aci.to_string(),
        },
        Some(bp::recipient::Destination::Contact(c)) => {
            let aci = c
                .aci
                .as_deref()
                .and_then(|b| Uuid::from_slice(b).ok())
                .map(|u| u.to_string());
            let pni = c
                .pni
                .as_deref()
                .and_then(|b| Uuid::from_slice(b).ok())
                .map(|u| format!("PNI:{u}"));
            let phone = c.e164.map(|n| format!("+{n}"));
            let username = c.username.clone().filter(|s| !s.is_empty());
            let display_name = contact_display_name(c, phone.as_deref(), username.as_deref(), aci.as_deref());
            let profile_key = c.profileKey.clone().filter(|b| b.len() == 32);
            let avatar_color = c.avatarColor.map(|col| format!("{col:?}"));
            ResolvedRecipient::Contact {
                aci,
                pni,
                phone,
                username,
                display_name,
                profile_key,
                blocked: c.blocked,
                avatar_color,
            }
        }
        Some(bp::recipient::Destination::Group(g)) => {
            let Ok(master_key) = <[u8; 32]>::try_from(g.masterKey.as_slice()) else {
                return ResolvedRecipient::Unsupported;
            };
            let master_key_hex = hex::encode(master_key);
            let snap = g.snapshot.as_ref();
            let title = snap
                .and_then(|s| s.title.as_ref())
                .and_then(|blob| match &blob.content {
                    Some(bp::group::group_attribute_blob::Content::Title(t)) => Some(t.clone()),
                    _ => None,
                })
                .filter(|t| !t.is_empty())
                .unwrap_or_else(|| "Group".to_string());
            let description = snap
                .and_then(|s| s.description.as_ref())
                .and_then(|blob| match &blob.content {
                    Some(bp::group::group_attribute_blob::Content::DescriptionText(t)) => Some(t.clone()),
                    _ => None,
                });
            let expire_timer_seconds = snap
                .and_then(|s| s.disappearingMessagesTimer.as_ref())
                .and_then(|blob| match &blob.content {
                    Some(bp::group::group_attribute_blob::Content::DisappearingMessagesDuration(d)) => Some(*d),
                    _ => None,
                })
                .unwrap_or(0);
            let avatar_url = snap
                .map(|s| s.avatarUrl.clone())
                .filter(|s| !s.is_empty());
            let revision = snap.map(|s| s.version).unwrap_or(0);
            let invite_link_password = snap
                .map(|s| s.inviteLinkPassword.clone())
                .unwrap_or_default();
            let members: Vec<GroupMemberSeed> = snap
                .map(|s| {
                    s.members
                        .iter()
                        .filter_map(|m| {
                            let aci_bytes = <[u8; 16]>::try_from(m.userId.as_slice()).ok()?;
                            Some(GroupMemberSeed {
                                aci_bytes,
                                role_i32: m.role.value(),
                                joined_at_version: m.joinedAtVersion,
                                label_emoji: if m.labelEmoji.is_empty() {
                                    None
                                } else {
                                    Some(m.labelEmoji.clone())
                                },
                                label_string: if m.labelString.is_empty() {
                                    None
                                } else {
                                    Some(m.labelString.clone())
                                },
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();

            ResolvedRecipient::Group {
                master_key,
                master_key_hex,
                title,
                avatar_url,
                blocked: g.blocked,
                avatar_color: g.avatarColor.map(|col| format!("{col:?}")),
                members,
                revision,
                description,
                invite_link_password,
                expire_timer_seconds,
            }
        }
        _ => ResolvedRecipient::Unsupported,
    }
}

fn contact_display_name(
    c: &bp::Contact,
    phone: Option<&str>,
    username: Option<&str>,
    aci: Option<&str>,
) -> String {
    let join_name = |given: &str, family: &str| -> String {
        match (given.trim(), family.trim()) {
            (g, "") => g.to_string(),
            ("", f) => f.to_string(),
            (g, f) => format!("{g} {f}"),
        }
    };
    let candidates = [
        c.nickname
            .as_ref()
            .map(|n| join_name(&n.given, &n.family))
            .unwrap_or_default(),
        join_name(&c.systemGivenName, &c.systemFamilyName),
        join_name(
            c.profileGivenName.as_deref().unwrap_or(""),
            c.profileFamilyName.as_deref().unwrap_or(""),
        ),
        phone.unwrap_or("").to_string(),
        username.unwrap_or("").to_string(),
        aci.unwrap_or("Unknown").to_string(),
    ];
    candidates
        .into_iter()
        .find(|s| !s.is_empty())
        .unwrap_or_else(|| "Unknown".to_string())
}

fn build_conversation_from_chat(
    chat: &bp::Chat,
    recipient: &ResolvedRecipient,
    all_recipients: &HashMap<u64, ResolvedRecipient>,
) -> Option<ConversationRecord> {
    let expire_secs = chat.expirationTimerMs.map(|ms| (ms / 1000) as i64).unwrap_or(0);
    let pinned_order = chat.pinnedOrder.map(i64::from);
    let muted_until_ms = chat.muteUntilMs.map(|v| v as i64);

    match recipient {
        ResolvedRecipient::SelfUser { aci } => Some(ConversationRecord {
            id: format!("contact:{aci}"),
            kind: "self".to_string(),
            title: "Note to Self".to_string(),
            phone_number: None,
            username: None,
            avatar_path: None,
            avatar_color: None,
            archived: chat.archived,
            pinned_order,
            muted_until_ms,
            marked_unread: chat.markedUnread,
            unread_count: if chat.markedUnread { 1 } else { 0 },
            expire_timer_seconds: expire_secs,
            blocked: false,
            last_message_ts: None,
            last_message_preview: None,
            last_message_sender: None,
            member_count: None,
            members_json: None,
            updated_at: now_ms(),
        }),
        ResolvedRecipient::Contact {
            aci,
            pni,
            phone,
            username,
            display_name,
            blocked,
            avatar_color,
            ..
        } => {
            let sid = aci.as_deref().or(pni.as_deref())?;
            Some(ConversationRecord {
                id: format!("contact:{sid}"),
                kind: "contact".to_string(),
                title: display_name.clone(),
                phone_number: phone.clone(),
                username: username.clone(),
                avatar_path: None,
                avatar_color: avatar_color.clone(),
                archived: chat.archived,
                pinned_order,
                muted_until_ms,
                marked_unread: chat.markedUnread,
                unread_count: if chat.markedUnread { 1 } else { 0 },
                expire_timer_seconds: expire_secs,
                blocked: *blocked,
                last_message_ts: None,
                last_message_preview: None,
                last_message_sender: None,
                member_count: None,
                members_json: None,
                updated_at: now_ms(),
            })
        }
        ResolvedRecipient::Group {
            master_key_hex,
            title,
            blocked,
            avatar_color,
            members,
            expire_timer_seconds,
            ..
        } => {
            let member_list: Vec<serde_json::Value> = members
                .iter()
                .map(|m| {
                    let aci_str = Uuid::from_bytes(m.aci_bytes).to_string();
                    let name = lookup_name_by_aci(&aci_str, all_recipients)
                        .unwrap_or_else(|| aci_str.clone());
                    serde_json::json!({
                        "aci": aci_str,
                        "name": name,
                        "role": if m.role_i32 == 2 { "admin" } else { "member" },
                    })
                })
                .collect();
            Some(ConversationRecord {
                id: format!("group:{master_key_hex}"),
                kind: "group".to_string(),
                title: title.clone(),
                phone_number: None,
                username: None,
                avatar_path: None,
                avatar_color: avatar_color.clone(),
                archived: chat.archived,
                pinned_order,
                muted_until_ms,
                marked_unread: chat.markedUnread,
                unread_count: if chat.markedUnread { 1 } else { 0 },
                expire_timer_seconds: if expire_secs > 0 {
                    expire_secs
                } else {
                    i64::from(*expire_timer_seconds)
                },
                blocked: *blocked,
                last_message_ts: None,
                last_message_preview: None,
                last_message_sender: None,
                member_count: Some(members.len() as i64),
                members_json: Some(serde_json::to_string(&member_list).unwrap_or_default()),
                updated_at: now_ms(),
            })
        }
        ResolvedRecipient::Unsupported => None,
    }
}

fn lookup_name_by_aci(
    aci: &str,
    recipients: &HashMap<u64, ResolvedRecipient>,
) -> Option<String> {
    for r in recipients.values() {
        match r {
            ResolvedRecipient::Contact {
                aci: Some(a),
                display_name,
                ..
            } if a == aci => return Some(display_name.clone()),
            ResolvedRecipient::SelfUser { aci: a } if a == aci => return Some("You".to_string()),
            _ => {}
        }
    }
    None
}

fn recipient_aci_and_name(
    recipient_id: u64,
    own_aci: &str,
    recipients: &HashMap<u64, ResolvedRecipient>,
) -> (String, Option<String>) {
    match recipients.get(&recipient_id) {
        Some(ResolvedRecipient::SelfUser { aci }) => (aci.clone(), Some("You".to_string())),
        Some(ResolvedRecipient::Contact {
            aci,
            pni,
            display_name,
            ..
        }) => {
            let id = aci
                .clone()
                .or_else(|| pni.clone())
                .unwrap_or_else(|| format!("recipient:{recipient_id}"));
            (id, Some(display_name.clone()))
        }
        _ => (own_aci.to_string(), None),
    }
}

async fn import_chat_item(
    item: &bp::ChatItem,
    chat_meta: &ChatMeta,
    own_aci: &str,
    recipients: &HashMap<u64, ResolvedRecipient>,
    app_db: &AppStore,
    stats: &mut ImportStats,
) -> Result<()> {
    let (is_outgoing, received_at_ms, delivery_status) = match &item.directionalDetails {
        Some(bp::chat_item::DirectionalDetails::Outgoing(out)) => {
            let status = compute_outgoing_status(&out.sendStatus);
            (true, out.dateReceived as i64, status)
        }
        Some(bp::chat_item::DirectionalDetails::Incoming(inc)) => {
            let status = if inc.read { "read" } else { "delivered" };
            (false, inc.dateReceived as i64, status.to_string())
        }
        Some(bp::chat_item::DirectionalDetails::Directionless(_)) => {
            (false, item.dateSent as i64, "sent".to_string())
        }
        _ => {
            stats.skipped_frames += 1;
            return Ok(());
        }
    };

    let (sender_aci, sender_name) = recipient_aci_and_name(item.authorId, own_aci, recipients);
    let ts_ms = item.dateSent as i64;
    let msg_id = make_message_id(&chat_meta.conversation_id, &sender_aci, ts_ms);

    // If the message has edit revisions, Signal puts older versions in `revisions` and latest in `item`.
    let edited = !item.revisions.is_empty();
    let expires_in_seconds = item.expiresInMs.map(|ms| (ms / 1000) as i64);
    let expire_start_ms = item.expireStartDate.map(|v| v as i64);

    let body: Option<String>;
    let mut quote_ts: Option<i64> = None;
    let mut quote_author: Option<String> = None;
    let mut quote_text: Option<String> = None;
    let mut deleted = false;
    let mut message_kind = "standard".to_string();
    let mut attachments: Vec<NewAttachment> = Vec::new();
    let mut reactions: Vec<(String, String, i64)> = Vec::new();

    match &item.item {
        Some(bp::chat_item::Item::StandardMessage(std_msg)) => {
            body = std_msg.text.as_ref().map(|t| t.body.clone());
            if let Some(q) = std_msg.quote.as_ref() {
                quote_ts = q.targetSentTimestamp.map(|v| v as i64);
                let (q_aci, _) = recipient_aci_and_name(q.authorId, own_aci, recipients);
                quote_author = Some(q_aci);
                quote_text = q.text.as_ref().map(|t| t.body.clone());
            }
            for att in &std_msg.attachments {
                if let Some(new_att) = convert_backup_attachment(att, &msg_id, &chat_meta.conversation_id) {
                    attachments.push(new_att);
                }
            }
            for react in &std_msg.reactions {
                let (r_aci, _) = recipient_aci_and_name(react.authorId, own_aci, recipients);
                reactions.push((r_aci, react.emoji.clone(), react.sentTimestamp as i64));
            }
        }
        Some(bp::chat_item::Item::StickerMessage(sticker)) => {
            message_kind = "sticker".to_string();
            body = sticker
                .sticker
                .as_ref()
                .and_then(|s| s.emoji.clone())
                .or_else(|| Some("[Sticker]".to_string()));
            for react in &sticker.reactions {
                let (r_aci, _) = recipient_aci_and_name(react.authorId, own_aci, recipients);
                reactions.push((r_aci, react.emoji.clone(), react.sentTimestamp as i64));
            }
        }
        Some(bp::chat_item::Item::ContactMessage(cm)) => {
            message_kind = "contact".to_string();
            let name = cm
                .contact
                .as_ref()
                .and_then(|c| c.name.as_ref())
                .map(|n| format!("{} {}", n.givenName, n.familyName).trim().to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "Shared contact".to_string());
            body = Some(format!("Contact: {name}"));
            for react in &cm.reactions {
                let (r_aci, _) = recipient_aci_and_name(react.authorId, own_aci, recipients);
                reactions.push((r_aci, react.emoji.clone(), react.sentTimestamp as i64));
            }
        }
        Some(bp::chat_item::Item::ViewOnceMessage(_)) => {
            message_kind = "view_once".to_string();
            body = Some("View-once media".to_string());
        }
        Some(bp::chat_item::Item::RemoteDeletedMessage(_))
        | Some(bp::chat_item::Item::AdminDeletedMessage(_)) => {
            deleted = true;
            body = None;
        }
        Some(bp::chat_item::Item::Poll(poll)) => {
            message_kind = "standard".to_string();
            let q = if poll.question.is_empty() {
                "Poll"
            } else {
                &poll.question
            };
            body = Some(format!("Poll: {q}"));
        }
        Some(bp::chat_item::Item::UpdateMessage(_)) => {
            // Skip noisy low-level chat update notices during history import.
            stats.skipped_frames += 1;
            return Ok(());
        }
        _ => {
            stats.skipped_frames += 1;
            return Ok(());
        }
    }

    let att_count = attachments.len() as u64;
    app_db
        .insert_message(
            &NewMessage {
                id: msg_id.clone(),
                conversation_id: chat_meta.conversation_id.clone(),
                sender_aci,
                sender_name,
                timestamp_ms: ts_ms,
                received_at_ms,
                is_outgoing,
                body,
                quote_timestamp_ms: quote_ts,
                quote_author_aci: quote_author,
                quote_text,
                delivery_status,
                edited,
                deleted,
                expires_in_seconds,
                expire_start_ms,
                message_kind,
            },
            &attachments,
        )
        .await?;

    for (r_aci, emoji, r_ts) in reactions {
        app_db
            .upsert_reaction(&msg_id, &r_aci, &emoji, r_ts, false)
            .await?;
        stats.reactions += 1;
    }

    stats.messages += 1;
    stats.attachments += att_count;
    Ok(())
}

fn compute_outgoing_status(statuses: &[bp::SendStatus]) -> String {
    let mut best = "sent";
    let mut best_rank = 1u8;
    for s in statuses {
        let (label, rank) = match &s.deliveryStatus {
            Some(bp::send_status::DeliveryStatus::Read(_))
            | Some(bp::send_status::DeliveryStatus::Viewed(_)) => ("read", 4),
            Some(bp::send_status::DeliveryStatus::Delivered(_)) => ("delivered", 3),
            Some(bp::send_status::DeliveryStatus::Sent(_)) => ("sent", 2),
            Some(bp::send_status::DeliveryStatus::Pending(_)) => ("pending", 1),
            Some(bp::send_status::DeliveryStatus::Failed(_)) => ("failed", 0),
            _ => ("sent", 1),
        };
        if rank > best_rank {
            best = label;
            best_rank = rank;
        }
    }
    best.to_string()
}

fn convert_backup_attachment(
    att: &bp::MessageAttachment,
    message_id: &str,
    conversation_id: &str,
) -> Option<NewAttachment> {
    let fp = att.pointer.as_ref()?;
    let content_type = fp
        .contentType
        .clone()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "application/octet-stream".to_string());

    let flag_val = att.flag.value();
    let is_voice_note = flag_val == 1;
    let is_gif = flag_val == 3;

    // Build a Signal AttachmentPointer if transit CDN info is present (last 45 days media).
    let pointer_json = fp.locatorInfo.as_ref().and_then(|loc| {
        let cdn_key = loc.transitCdnKey.clone()?;
        let cdn_number = loc.transitCdnNumber?;
        if loc.key.len() != 64 {
            return None;
        }
        let digest = match &loc.integrityCheck {
            Some(bp::file_pointer::locator_info::IntegrityCheck::EncryptedDigest(d)) => {
                Some(d.clone())
            }
            _ => None,
        };
        let flags = match flag_val {
            1 => Some(attachment_pointer::Flags::VoiceMessage as u32),
            2 => Some(attachment_pointer::Flags::Borderless as u32),
            3 => Some(attachment_pointer::Flags::Gif as u32),
            _ => None,
        };
        let ptr = AttachmentPointer {
            content_type: Some(content_type.clone()),
            key: Some(loc.key.clone()),
            size: Some(loc.size),
            digest,
            incremental_mac: fp.incrementalMac.clone(),
            chunk_size: fp.incrementalMacChunkSize,
            file_name: fp.fileName.clone(),
            flags,
            width: fp.width,
            height: fp.height,
            caption: fp.caption.clone(),
            blur_hash: fp.blurHash.clone(),
            upload_timestamp: loc.transitTierUploadTimestamp,
            cdn_number: Some(cdn_number),
            attachment_identifier: Some(attachment_pointer::AttachmentIdentifier::CdnKey(cdn_key)),
            ..Default::default()
        };
        serde_json::to_string(&SerializableAttachmentPointer::from_proto(&ptr)).ok()
    });

    let size_bytes = fp.locatorInfo.as_ref().map(|l| i64::from(l.size));

    Some(NewAttachment {
        id: Uuid::new_v4().to_string(),
        message_id: message_id.to_string(),
        conversation_id: conversation_id.to_string(),
        content_type,
        file_name: fp.fileName.clone(),
        caption: fp.caption.clone(),
        size_bytes,
        width: fp.width.map(i64::from),
        height: fp.height.map(i64::from),
        is_voice_note,
        is_gif,
        blur_hash: fp.blurHash.clone(),
        pointer_json,
        local_blob_path: None,
        downloaded: false,
    })
}

/// Clean JSON-serializable wrapper around `presage::proto::AttachmentPointer` for lazy CDN download.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SerializableAttachmentPointer {
    pub content_type: Option<String>,
    pub key_b64: Option<String>,
    pub size: Option<u32>,
    pub digest_b64: Option<String>,
    pub file_name: Option<String>,
    pub flags: Option<u32>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub caption: Option<String>,
    pub blur_hash: Option<String>,
    pub upload_timestamp: Option<u64>,
    pub cdn_number: Option<u32>,
    pub cdn_id: Option<u64>,
    pub cdn_key: Option<String>,
}

impl SerializableAttachmentPointer {
    pub fn from_proto(ptr: &AttachmentPointer) -> Self {
        let b64 = |b: &[u8]| base64::engine::general_purpose::STANDARD.encode(b);
        let (cdn_id, cdn_key) = match &ptr.attachment_identifier {
            Some(attachment_pointer::AttachmentIdentifier::CdnId(id)) => (Some(*id), None),
            Some(attachment_pointer::AttachmentIdentifier::CdnKey(k)) => (None, Some(k.clone())),
            None => (None, None),
        };
        Self {
            content_type: ptr.content_type.clone(),
            key_b64: ptr.key.as_deref().map(b64),
            size: ptr.size,
            digest_b64: ptr.digest.as_deref().map(b64),
            file_name: ptr.file_name.clone(),
            flags: ptr.flags,
            width: ptr.width,
            height: ptr.height,
            caption: ptr.caption.clone(),
            blur_hash: ptr.blur_hash.clone(),
            upload_timestamp: ptr.upload_timestamp,
            cdn_number: ptr.cdn_number,
            cdn_id,
            cdn_key,
        }
    }

    pub fn to_proto(&self) -> Result<AttachmentPointer> {
        let dec = |s: &str| base64::engine::general_purpose::STANDARD.decode(s);
        let attachment_identifier = if let Some(k) = &self.cdn_key {
            Some(attachment_pointer::AttachmentIdentifier::CdnKey(k.clone()))
        } else {
            self.cdn_id
                .map(attachment_pointer::AttachmentIdentifier::CdnId)
        };
        Ok(AttachmentPointer {
            content_type: self.content_type.clone(),
            key: self.key_b64.as_deref().map(dec).transpose()?,
            size: self.size,
            digest: self.digest_b64.as_deref().map(dec).transpose()?,
            file_name: self.file_name.clone(),
            flags: self.flags,
            width: self.width,
            height: self.height,
            caption: self.caption.clone(),
            blur_hash: self.blur_hash.clone(),
            upload_timestamp: self.upload_timestamp,
            cdn_number: self.cdn_number,
            attachment_identifier,
            ..Default::default()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use libsignal_message_backup::frame::AES_KEY_SIZE;

    /// Build a real Signal-format encrypted backup archive (IV + AES-256-CBC(gzip(varint frames)) + HMAC-SHA256)
    /// and verify full decryption, HMAC check, frame import, reactions, quotes, and FTS5 indexing.
    #[tokio::test]
    async fn end_to_end_encrypted_backup_archive_import() {
        use aes::Aes256;
        use aes::cipher::{BlockModeEncrypt, KeyIvInit, block_padding::Pkcs7};
        use hmac::{Hmac, KeyInit as _, Mac};
        use sha2::Sha256;
        use std::io::Write;

        let own_aci = Aci::from_uuid_bytes([0x11; 16]);
        let alice_uuid = [0x22u8; 16];
        let ephemeral_key = [0x42u8; 32];
        let mbk = derive_transfer_backup_key(ephemeral_key, &own_aci);
        assert_eq!(mbk.aes_key.len(), AES_KEY_SIZE);

        // 1. Construct BackupInfo + Recipient(Self) + Recipient(Alice) + Chat + ChatItem frames
        let mut raw_frames: Vec<u8> = Vec::new();
        let push_varint_msg = |out: &mut Vec<u8>, bytes: &[u8]| {
            let mut len = bytes.len() as u64;
            loop {
                let mut byte = (len & 0x7F) as u8;
                len >>= 7;
                if len != 0 {
                    byte |= 0x80;
                }
                out.push(byte);
                if len == 0 {
                    break;
                }
            }
            out.extend_from_slice(bytes);
        };

        let mut info = bp::BackupInfo::new();
        info.version = 1;
        info.backupTimeMs = 1_750_000_000_000;
        push_varint_msg(&mut raw_frames, &info.write_to_bytes().unwrap());

        let mut self_rec = bp::Recipient::new();
        self_rec.id = 1;
        self_rec.destination = Some(bp::recipient::Destination::Self_(bp::Self_::new()));
        let mut f1 = bp::Frame::new();
        f1.item = Some(bp::frame::Item::Recipient(self_rec));
        push_varint_msg(&mut raw_frames, &f1.write_to_bytes().unwrap());

        let mut alice_contact = bp::Contact::new();
        alice_contact.aci = Some(alice_uuid.to_vec());
        alice_contact.e164 = Some(15551234567);
        alice_contact.profileGivenName = Some("Alice".into());
        alice_contact.profileFamilyName = Some("Builder".into());
        let mut alice_rec = bp::Recipient::new();
        alice_rec.id = 2;
        alice_rec.destination = Some(bp::recipient::Destination::Contact(alice_contact));
        let mut f2 = bp::Frame::new();
        f2.item = Some(bp::frame::Item::Recipient(alice_rec));
        push_varint_msg(&mut raw_frames, &f2.write_to_bytes().unwrap());

        let mut chat = bp::Chat::new();
        chat.id = 10;
        chat.recipientId = 2;
        chat.pinnedOrder = Some(1);
        let mut f3 = bp::Frame::new();
        f3.item = Some(bp::frame::Item::Chat(chat));
        push_varint_msg(&mut raw_frames, &f3.write_to_bytes().unwrap());

        let mut std_msg = bp::StandardMessage::new();
        let mut txt = bp::Text::new();
        txt.body = "Historical Signal message imported via backup5!".into();
        std_msg.text = protobuf::MessageField::some(txt);

        let mut react = bp::Reaction::new();
        react.emoji = "⚡".into();
        react.authorId = 1;
        react.sentTimestamp = 1_750_000_005_000;
        std_msg.reactions.push(react);

        let mut att = bp::MessageAttachment::new();
        let mut fp = bp::FilePointer::new();
        fp.contentType = Some("image/jpeg".into());
        fp.fileName = Some("photo.jpg".into());
        let mut loc = bp::file_pointer::LocatorInfo::new();
        loc.key = vec![0xAB; 64];
        loc.size = 12345;
        loc.transitCdnKey = Some("cdn-key-xyz".into());
        loc.transitCdnNumber = Some(3);
        fp.locatorInfo = protobuf::MessageField::some(loc);
        att.pointer = protobuf::MessageField::some(fp);
        std_msg.attachments.push(att);

        let mut inc = bp::chat_item::IncomingMessageDetails::new();
        inc.dateReceived = 1_750_000_000_500;
        inc.read = true;

        let mut item = bp::ChatItem::new();
        item.chatId = 10;
        item.authorId = 2;
        item.dateSent = 1_750_000_000_000;
        item.directionalDetails = Some(bp::chat_item::DirectionalDetails::Incoming(inc));
        item.item = Some(bp::chat_item::Item::StandardMessage(std_msg));
        let mut f4 = bp::Frame::new();
        f4.item = Some(bp::frame::Item::ChatItem(item));
        push_varint_msg(&mut raw_frames, &f4.write_to_bytes().unwrap());

        // 2. Gzip compress
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        gz.write_all(&raw_frames).unwrap();
        let compressed = gz.finish().unwrap();

        // 3. Encrypt with AES-256-CBC + PKCS7 and append HMAC-SHA256(iv || ciphertext)
        let iv = [0x49u8; 16];
        type Aes256CbcEnc = cbc::Encryptor<Aes256>;
        let ciphertext = Aes256CbcEnc::new(&mbk.aes_key.into(), &iv.into())
            .encrypt_padded_vec::<Pkcs7>(&compressed);

        let mut mac = Hmac::<Sha256>::new_from_slice(&mbk.hmac_key).unwrap();
        mac.update(&iv);
        mac.update(&ciphertext);
        let tag = mac.finalize().into_bytes();

        let dir = tempfile::tempdir().unwrap();
        let archive_path = dir.path().join("transfer.bin");
        let mut encrypted = Vec::with_capacity(iv.len() + ciphertext.len() + tag.len());
        encrypted.extend_from_slice(&iv);
        encrypted.extend_from_slice(&ciphertext);
        encrypted.extend_from_slice(&tag);
        std::fs::write(&archive_path, &encrypted).unwrap();

        // 4. Import into encrypted AppStore
        let app_db = AppStore::open(&dir.path().join("app.db"), "test-pass").await.unwrap();
        let stats = import_archive_file(ephemeral_key, &own_aci, &archive_path, &app_db, None, |_| {})
            .await
            .unwrap();

        assert_eq!(stats.contacts, 1);
        assert_eq!(stats.chats, 1);
        assert_eq!(stats.messages, 1);
        assert_eq!(stats.reactions, 1);
        assert_eq!(stats.attachments, 1);

        let convs = app_db.list_conversations().await.unwrap();
        assert_eq!(convs.len(), 1);
        assert_eq!(convs[0].title, "Alice Builder");
        assert_eq!(convs[0].pinned_order, Some(1));

        let msgs = app_db.list_messages(&convs[0].id, None, 50).await.unwrap();
        assert_eq!(msgs.len(), 1);
        assert_eq!(
            msgs[0].body.as_deref(),
            Some("Historical Signal message imported via backup5!")
        );
        assert_eq!(msgs[0].reactions.len(), 1);
        assert_eq!(msgs[0].reactions[0].emoji, "⚡");
        assert_eq!(msgs[0].attachments.len(), 1);
        assert_eq!(msgs[0].attachments[0].file_name.as_deref(), Some("photo.jpg"));

        // Verify FTS5 indexed the imported message!
        let hits = app_db.search_messages("backup5", None, 10).await.unwrap();
        assert_eq!(hits.len(), 1);
    }
}
