use std::sync::Arc;

use axum::{
    Json,
    extract::{FromRequest, Multipart, Path, Query, Request, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Deserializer};
use serde_json::json;

use crate::api::{AppState, api_error};
use crate::db::ContactPublicView;
use crate::events::ServerEvent;
use crate::signal::StagedUpload;

pub async fn list_conversations(State(state): State<Arc<AppState>>) -> Response {
    match state.db.list_conversations().await {
        Ok(list) => Json(json!({ "conversations": list })).into_response(),
        Err(err) => api_error(StatusCode::INTERNAL_SERVER_ERROR, err).into_response(),
    }
}

pub async fn list_contacts(State(state): State<Arc<AppState>>) -> Response {
    match state.db.list_contacts().await {
        Ok(list) => {
            let public: Vec<ContactPublicView> = list.into_iter().map(Into::into).collect();
            Json(json!({ "contacts": public })).into_response()
        }
        Err(err) => api_error(StatusCode::INTERNAL_SERVER_ERROR, err).into_response(),
    }
}

#[derive(Debug, Deserialize)]
pub struct StartChatPayload {
    pub identifier: String,
}

pub async fn start_chat(
    State(state): State<Arc<AppState>>,
    Json(payload): Json<StartChatPayload>,
) -> Response {
    match state.engine.start_chat(payload.identifier).await {
        Ok(conv) => (StatusCode::CREATED, Json(json!({ "conversation": conv }))).into_response(),
        Err(err) => api_error(StatusCode::BAD_REQUEST, err).into_response(),
    }
}

/// Distinguishes omitted JSON field (`None`) from explicit `null` (`Some(None)`) so unpinning works.
fn deserialize_nullable<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: Deserializer<'de>,
{
    Deserialize::deserialize(deserializer).map(Some)
}

#[derive(Debug, Deserialize)]
pub struct UpdateConversationPayload {
    pub archived: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_nullable")]
    pub pinned_order: Option<Option<i64>>,
    #[serde(default, deserialize_with = "deserialize_nullable")]
    pub muted_until_ms: Option<Option<i64>>,
}

pub async fn update_conversation(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(payload): Json<UpdateConversationPayload>,
) -> Response {
    match state
        .db
        .update_conversation_flags(
            &id,
            payload.archived,
            payload.pinned_order,
            payload.muted_until_ms,
        )
        .await
    {
        Ok(Some(conv)) => {
            state
                .engine
                .broadcast_event(ServerEvent::ConversationUpdated {
                    conversation: conv.clone(),
                });
            Json(json!({ "conversation": conv })).into_response()
        }
        Ok(None) => api_error(StatusCode::NOT_FOUND, "conversation not found").into_response(),
        Err(err) => api_error(StatusCode::INTERNAL_SERVER_ERROR, err).into_response(),
    }
}

#[derive(Debug, Deserialize)]
pub struct MessagesQuery {
    pub before_ts: Option<i64>,
    pub limit: Option<i64>,
}

pub async fn list_messages(
    State(state): State<Arc<AppState>>,
    Path(conversation_id): Path<String>,
    Query(q): Query<MessagesQuery>,
) -> Response {
    let limit = q.limit.unwrap_or(60).clamp(1, 200);
    match state
        .db
        .list_messages(&conversation_id, q.before_ts, limit)
        .await
    {
        Ok(messages) => {
            let has_more = messages.len() as i64 >= limit;
            Json(json!({ "messages": messages, "has_more": has_more })).into_response()
        }
        Err(err) => api_error(StatusCode::INTERNAL_SERVER_ERROR, err).into_response(),
    }
}

#[derive(Debug, Deserialize)]
pub struct SendMessageJson {
    pub body: Option<String>,
    pub quote_timestamp_ms: Option<i64>,
    pub quote_author_aci: Option<String>,
    pub quote_text: Option<String>,
}

pub async fn send_message(
    State(state): State<Arc<AppState>>,
    Path(conversation_id): Path<String>,
    req: Request,
) -> Response {
    let is_multipart = req
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.starts_with("multipart/form-data"));

    let (body, quote_ts, quote_author, quote_text, uploads) = if is_multipart {
        let mut multipart = match Multipart::from_request(req, &state).await {
            Ok(mp) => mp,
            Err(err) => return api_error(StatusCode::BAD_REQUEST, err).into_response(),
        };
        let mut body: Option<String> = None;
        let mut quote_ts: Option<i64> = None;
        let mut quote_author: Option<String> = None;
        let mut quote_text: Option<String> = None;
        let mut uploads: Vec<StagedUpload> = Vec::new();
        let mut total_upload_bytes: usize = 0;

        loop {
            let field = match multipart.next_field().await {
                Ok(Some(f)) => f,
                Ok(None) => break,
                Err(err) => return api_error(StatusCode::BAD_REQUEST, err).into_response(),
            };
            let name = field.name().unwrap_or_default().to_string();
            match name.as_str() {
                "body" => {
                    if let Ok(txt) = field.text().await
                        && !txt.trim().is_empty()
                    {
                        body = Some(txt);
                    }
                }
                "quote_timestamp_ms" => {
                    if let Ok(txt) = field.text().await {
                        quote_ts = txt.trim().parse().ok();
                    }
                }
                "quote_author_aci" => {
                    if let Ok(txt) = field.text().await
                        && !txt.trim().is_empty()
                    {
                        quote_author = Some(txt.trim().to_string());
                    }
                }
                "quote_text" => {
                    if let Ok(txt) = field.text().await
                        && !txt.trim().is_empty()
                    {
                        quote_text = Some(txt);
                    }
                }
                "file" | "files" | "attachment" | "attachments" => {
                    if uploads.len() >= 10 {
                        return api_error(StatusCode::BAD_REQUEST, "max 10 attachments per message")
                            .into_response();
                    }
                    let file_name = field.file_name().map(ToOwned::to_owned);
                    let content_type = field
                        .content_type()
                        .map(ToOwned::to_owned)
                        .or_else(|| {
                            file_name.as_deref().map(|n| {
                                mime_guess::from_path(n)
                                    .first_or_octet_stream()
                                    .to_string()
                            })
                        })
                        .unwrap_or_else(|| "application/octet-stream".to_string());
                    match field.bytes().await {
                        Ok(bytes) if !bytes.is_empty() => {
                            total_upload_bytes += bytes.len();
                            if total_upload_bytes > 55 * 1024 * 1024 {
                                return api_error(
                                    StatusCode::PAYLOAD_TOO_LARGE,
                                    "total attachment size exceeds 55 MiB limit",
                                )
                                .into_response();
                            }
                            uploads.push(StagedUpload {
                                content_type,
                                file_name,
                                bytes: bytes.to_vec(),
                            });
                        }
                        Ok(_) => {}
                        Err(err) => return api_error(StatusCode::BAD_REQUEST, err).into_response(),
                    }
                }
                _ => {}
            }
        }
        (body, quote_ts, quote_author, quote_text, uploads)
    } else {
        let bytes = match axum::body::to_bytes(req.into_body(), 1024 * 1024).await {
            Ok(b) => b,
            Err(err) => return api_error(StatusCode::BAD_REQUEST, err).into_response(),
        };
        let parsed: SendMessageJson = match serde_json::from_slice(&bytes) {
            Ok(p) => p,
            Err(err) => return api_error(StatusCode::BAD_REQUEST, err).into_response(),
        };
        (
            parsed.body.filter(|s| !s.trim().is_empty()),
            parsed.quote_timestamp_ms,
            parsed.quote_author_aci,
            parsed.quote_text,
            Vec::new(),
        )
    };

    if body.is_none() && uploads.is_empty() {
        return api_error(StatusCode::BAD_REQUEST, "message body or attachment required")
            .into_response();
    }

    match state
        .engine
        .send_message(
            conversation_id,
            body,
            quote_ts,
            quote_author,
            quote_text,
            uploads,
        )
        .await
    {
        Ok(msg) => (StatusCode::CREATED, Json(json!({ "message": msg }))).into_response(),
        Err(err) => api_error(StatusCode::BAD_GATEWAY, err).into_response(),
    }
}

#[derive(Debug, Deserialize, Default)]
pub struct MarkReadPayload {
    pub sender_aci: Option<String>,
    #[serde(default)]
    pub timestamps: Vec<u64>,
}

pub async fn mark_read(
    State(state): State<Arc<AppState>>,
    Path(conversation_id): Path<String>,
    payload: Option<Json<MarkReadPayload>>,
) -> Response {
    if let Err(err) = state.db.mark_conversation_read(&conversation_id).await {
        return api_error(StatusCode::INTERNAL_SERVER_ERROR, err).into_response();
    }
    if let Some(Json(p)) = payload
        && let Some(sender) = p.sender_aci
        && !p.timestamps.is_empty()
    {
        let _ = state.engine.send_read_receipt(sender, p.timestamps).await;
    }
    Json(json!({ "ok": true })).into_response()
}

#[derive(Debug, Deserialize)]
pub struct TypingPayload {
    pub started: bool,
}

pub async fn send_typing(
    State(state): State<Arc<AppState>>,
    Path(conversation_id): Path<String>,
    Json(payload): Json<TypingPayload>,
) -> Response {
    let _ = state.engine.send_typing(conversation_id, payload.started).await;
    Json(json!({ "ok": true })).into_response()
}

#[derive(Debug, Deserialize)]
pub struct ReactPayload {
    pub conversation_id: String,
    pub target_author_aci: String,
    pub target_timestamp_ms: i64,
    pub emoji: String,
    #[serde(default)]
    pub remove: bool,
}

pub async fn react_message(
    State(state): State<Arc<AppState>>,
    Json(payload): Json<ReactPayload>,
) -> Response {
    match state
        .engine
        .send_reaction(
            payload.conversation_id,
            payload.target_author_aci,
            payload.target_timestamp_ms,
            payload.emoji,
            payload.remove,
        )
        .await
    {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(err) => api_error(StatusCode::BAD_GATEWAY, err).into_response(),
    }
}

#[derive(Debug, Deserialize)]
pub struct EditPayload {
    pub conversation_id: String,
    pub target_timestamp_ms: i64,
    pub body: String,
}

pub async fn edit_message(
    State(state): State<Arc<AppState>>,
    Json(payload): Json<EditPayload>,
) -> Response {
    if payload.body.trim().is_empty() {
        return api_error(StatusCode::BAD_REQUEST, "edited body cannot be empty").into_response();
    }
    match state
        .engine
        .edit_message(
            payload.conversation_id,
            payload.target_timestamp_ms,
            payload.body,
        )
        .await
    {
        Ok(msg) => Json(json!({ "message": msg })).into_response(),
        Err(err) => api_error(StatusCode::BAD_GATEWAY, err).into_response(),
    }
}

#[derive(Debug, Deserialize)]
pub struct DeletePayload {
    pub conversation_id: String,
    pub target_timestamp_ms: i64,
}

pub async fn delete_message(
    State(state): State<Arc<AppState>>,
    Json(payload): Json<DeletePayload>,
) -> Response {
    match state
        .engine
        .delete_message(payload.conversation_id, payload.target_timestamp_ms)
        .await
    {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(err) => api_error(StatusCode::BAD_GATEWAY, err).into_response(),
    }
}

#[derive(Debug, Deserialize)]
pub struct SearchQuery {
    pub q: String,
    pub conversation_id: Option<String>,
    pub limit: Option<i64>,
}

pub async fn search_messages(
    State(state): State<Arc<AppState>>,
    Query(q): Query<SearchQuery>,
) -> Response {
    let limit = q.limit.unwrap_or(40).clamp(1, 100);
    match state
        .db
        .search_messages(&q.q, q.conversation_id.as_deref(), limit)
        .await
    {
        Ok(hits) => Json(json!({ "results": hits })).into_response(),
        Err(err) => api_error(StatusCode::INTERNAL_SERVER_ERROR, err).into_response(),
    }
}
