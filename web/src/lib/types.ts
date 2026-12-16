export interface AuthStatus {
  authenticated: boolean;
  identity: { method: string; subject: string; email?: string | null } | null;
  auth_mode: 'password' | 'cloudflare' | 'both';
  password_enabled: boolean;
  cloudflare_enabled: boolean;
  cf_logout_url?: string | null;
}

export type PushPreviewMode = 'full' | 'sender_only' | 'generic';

export interface PushConfig {
  vapid_public_key: string;
  subscription_count: number;
}

export interface PushDeliveryReport {
  endpoint_host: string;
  status: number;
  ok: boolean;
  error?: string | null;
}

export type HistoryTransferPhase =
  | { phase: 'idle' }
  | { phase: 'waiting_for_phone' }
  | { phase: 'downloading'; bytes_downloaded: number; total_bytes: number | null }
  | { phase: 'importing'; messages_imported: number; contacts_imported: number; groups_imported: number }
  | { phase: 'completed'; messages_imported: number; contacts_imported: number; groups_imported: number }
  | { phase: 'skipped'; reason: string }
  | { phase: 'failed'; error: string };

export type LinkState =
  | 'unlinked'
  | 'awaiting_qr_scan'
  | 'linked_syncing_history'
  | 'connected'
  | 'reconnecting'
  | 'error';

export interface DeviceStatus {
  state: LinkState;
  linked: boolean;
  phone_number: string | null;
  aci: string | null;
  device_name: string | null;
  device_id: number | null;
  qr_svg: string | null;
  qr_url: string | null;
  history_transfer: HistoryTransferPhase;
  last_error: string | null;
}

export interface Conversation {
  id: string;
  kind: 'contact' | 'group' | 'self';
  title: string;
  phone_number: string | null;
  username: string | null;
  avatar_path: string | null;
  avatar_color: string | null;
  archived: boolean;
  pinned_order: number | null;
  muted_until_ms: number | null;
  marked_unread: boolean;
  unread_count: number;
  expire_timer_seconds: number;
  blocked: boolean;
  last_message_ts: number | null;
  last_message_preview: string | null;
  last_message_sender: string | null;
  member_count: number | null;
  members_json: string | null;
  updated_at: number;
}

export interface Contact {
  aci: string;
  pni: string | null;
  phone_number: string | null;
  username: string | null;
  display_name: string;
  blocked: boolean;
}

export interface Reaction {
  author_aci: string;
  emoji: string;
  sent_timestamp_ms: number;
}

export interface Attachment {
  id: string;
  message_id: string;
  conversation_id: string;
  content_type: string;
  file_name: string | null;
  caption: string | null;
  size_bytes: number | null;
  width: number | null;
  height: number | null;
  is_voice_note: boolean;
  is_gif: boolean;
  blur_hash: string | null;
  downloaded: boolean;
  download_error: string | null;
}

export interface ChatMessage {
  id: string;
  conversation_id: string;
  sender_aci: string;
  sender_name: string | null;
  timestamp_ms: number;
  received_at_ms: number;
  is_outgoing: boolean;
  body: string | null;
  quote_timestamp_ms: number | null;
  quote_author_aci: string | null;
  quote_text: string | null;
  delivery_status: string;
  edited: boolean;
  deleted: boolean;
  expires_in_seconds: number | null;
  expire_start_ms: number | null;
  message_kind: string;
  reactions: Reaction[];
  attachments: Attachment[];
}

export interface SearchSegment {
  text: string;
  matched: boolean;
}

export interface SearchHit {
  message_id: string;
  conversation_id: string;
  conversation_title: string;
  sender_name: string | null;
  timestamp_ms: number;
  segments: SearchSegment[];
}

export type ServerEvent =
  | { type: 'status'; status: DeviceStatus }
  | { type: 'link_qr'; qr_svg: string; qr_url: string }
  | { type: 'history_transfer'; progress: HistoryTransferPhase }
  | { type: 'conversation_updated'; conversation: Conversation }
  | { type: 'message_new'; message: ChatMessage }
  | { type: 'message_updated'; message: ChatMessage }
  | { type: 'message_deleted'; conversation_id: string; message_id: string }
  | {
      type: 'reaction_updated';
      conversation_id: string;
      message_id: string;
      author_aci: string;
      emoji: string;
      removed: boolean;
    }
  | {
      type: 'receipt_updated';
      conversation_id: string;
      message_id: string;
      delivery_status: string;
    }
  | { type: 'typing'; conversation_id: string; sender_aci: string; started: boolean }
  | { type: 'sync_completed'; contacts: number; groups: number }
  | { type: 'notice'; level: string; message: string };
