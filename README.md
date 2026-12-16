# signal-web-rs

A lightweight, self-hosted **Signal Web client** written in Rust (`presage` + `libsignal-message-backup` + `axum`) with a fast Svelte 5 browser UI and **linked-device Message History Transfer** (`capabilities=backup5`).

Built as a lean replacement for both Electron Signal Desktop (~1.15 GiB RAM) and multi-container Java `signal-cli` web wrappers (~336 MB RAM, no history transfer).

> **Unofficial software disclaimer:** `signal-web-rs` is independent, community-built software and is **not** affiliated with, endorsed by, or maintained by the Signal Foundation or Signal Messenger LLC. Signal is a trademark of Signal Messenger LLC. Use at your own risk.

---

## Highlights

- **Full Link-and-Sync Message History Transfer:** Advertises `capabilities=backup5` in the linking QR code, polls `/v1/devices/transfer_archive`, downloads and verifies the encrypted archive using Signal's official `libsignal-message-backup` crate, and imports all historical text messages, contacts, groups, reactions, quotes, edits, and last-45-day media pointers directly into your encrypted local database.
- **Single Binary, Tiny Footprint:** Rust backend + embedded Svelte 5 SPA (`rust-embed`). No JVM, no Node runtime, no Electron, no VNC streaming — ~35–60 MB idle RAM.
- **Encrypted at Rest:** Single `DB_KEY` derives domain-separated subkeys via HKDF-SHA256 for:
  - `presage.db` (SQLCipher — Signal sessions, identity keys, pre-keys)
  - `app.db` (SQLCipher + SQLite FTS5 full-text message search)
  - `attachments/*.enc` (AES-256-GCM per-blob encryption bound to attachment ID via AAD)
- **Dual Auth Model:**
  - **Cloudflare Access Zero Trust (`AUTH_MODE=cloudflare`):** Verifies `Cf-Access-Jwt-Assertion` JWTs directly against your team's JWKS + AUD + optional email allowlist.
  - **Standalone Self-Host (`AUTH_MODE=password` or `both`):** Built-in Argon2id password login, `HttpOnly; SameSite=Strict` hashed sessions, per-IP login rate limiting, strict CSP, and Origin/CSRF validation.
- **Real-Time Browser UX:** Single WebSocket (`/api/ws`) for live messages, typing indicators, delivery/read receipts, reactions, edits, deletes, and history-transfer progress; lazy on-demand media download with HTTP `Range` streaming for audio/video.

---

## Architecture

```
Browser (Svelte 5 SPA, embedded via rust-embed)
   │  HTTPS + 1 WebSocket (/api/ws)
   ▼
Cloudflare Tunnel + Cloudflare Access  (or reverse proxy + built-in password auth)
   │  127.0.0.1:8080
   ▼
signal-web-rs (Single Rust Binary)
   ├── Axum HTTP/WS server + Dual Auth middleware (CF Access JWKS / Argon2id)
   ├── Dedicated Signal Engine thread (presage + libsignal-service-rs, serialized Double Ratchet)
   ├── Link-and-Sync History Importer (libsignal-message-backup FramesReader -> Backup.proto)
   └── Encrypted Storage (SQLCipher presage.db + SQLCipher app.db w/ FTS5 + AES-256-GCM media)
```

---

## Quick Start (Docker)

1. **Configure `.env`:**

   ```bash
   cp .env.example .env
   ```

   Generate a 32-byte `DB_KEY` and set your auth mode:

   ```bash
   openssl rand -base64 32
   ```

   - For **standalone password auth**: set `AUTH_MODE=password` and `ADMIN_PASSWORD=...`.
   - For **Cloudflare Tunnel + Access**: set `AUTH_MODE=cloudflare`, `CF_ACCESS_TEAM_DOMAIN=https://<team>.cloudflareaccess.com`, `CF_ACCESS_AUD=<aud-tag>`, `CF_ACCESS_ALLOWED_EMAILS=you@example.com`, and `PUBLIC_URL=https://signal.yourdomain.com`.

2. **Start the container:**

   ```bash
   docker compose up -d --build
   ```

   Or with the optional `cloudflared` sidecar:

   ```bash
   CLOUDFLARED_TUNNEL_TOKEN=... docker compose -f docker-compose.yml -f docker-compose.tunnel.yml up -d --build
   ```

3. **Link your phone & transfer history:**
   - Open `PUBLIC_URL` in your browser.
   - Click **Generate Linking QR Code**.
   - On your phone: **Signal → Settings → Linked Devices → Link New Device**, scan the QR code, and accept **Transfer Message History**.
   - Keep Signal open on your phone while the progress bar downloads and imports your chat history.

---

## Security & Operational Notes

- **Trust boundary:** `signal-web-rs` is your Signal endpoint — it holds your Signal identity keys and decrypts messages on your host. Your browser and whatever TLS terminator sits in front of it (e.g. Cloudflare Tunnel, which terminates TLS at Cloudflare's edge) are part of that trust boundary. For strict end-to-end TLS directly to your host without an edge intermediary, use Tailscale / Caddy instead of Cloudflare Tunnel.
- **Keep `DB_KEY` backed up and stable.** `DB_KEY` is stretched via Argon2id (with a persisted random salt in `DATA_DIR/.kdf_salt`) and split via HKDF-SHA256 into separate keys for `presage.db`, `app.db`, and `attachments/*.enc`. Losing `DB_KEY` or `.kdf_salt` permanently locks your local databases and media cache.
- **Bind loopback-only (`127.0.0.1:8080`).** Expose externally only over TLS (Cloudflare Tunnel + Access, Caddy, or Tailscale). Set `TRUST_PROXY_HEADERS=true` when behind Cloudflare Tunnel / a trusted reverse proxy so login rate limiting uses client IPs.
- **Signal 90-day client expiration:** Signal servers reject outdated client builds roughly every 90 days. Rebuild/pull updated releases regularly as upstream `libsignal` and `presage` advance.
- **Why not Cloudflare Workers / Containers?** `libsignal` requires native Rust/C crypto and a persistent outbound WebSocket (not supported by Durable Object hibernation), and Signal's Double Ratchet state requires durable atomic local storage that cannot safely roll back on ephemeral container restarts. Self-hosting the tiny Rust binary behind Cloudflare Tunnel + Access gives you Zero Trust edge security with rock-solid stateful cryptography.
- **Phone-number contact discovery (`cdsi`):** By default, you can start chats with any synced contact, group, Signal username (`name.01`), or ACI UUID. If you need arbitrary phone-number discovery, compile with `--features cdsi` (requires `cmake` + `clang`).

---

## Building from Source

```bash
# 1. Build Svelte 5 frontend
cd web && npm install && npm run check && npm run build && cd ..

# 2. Run tests & build Rust binary
cargo test
cargo build --release
```

---

## License

Licensed under **AGPL-3.0-only** ([LICENSE](./LICENSE)) in compliance with upstream `signalapp/libsignal` and `whisperfish/presage`.
