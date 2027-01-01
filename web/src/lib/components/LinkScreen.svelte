<script lang="ts">
  import { api } from '../api';
  import type { DeviceStatus } from '../types';
  import SignalLogo from './SignalLogo.svelte';

  interface Props {
    status: DeviceStatus;
    onToast: (msg: string, isError?: boolean) => void;
  }
  let { status, onToast }: Props = $props();

  let deviceName = $state('');
  let starting = $state(false);

  $effect(() => {
    if (!deviceName && status.device_name) {
      deviceName = status.device_name;
    }
  });

  async function startLink() {
    starting = true;
    try {
      await api.startLink(deviceName.trim() || undefined);
    } catch (err) {
      onToast(err instanceof Error ? err.message : 'Failed to start linking', true);
    } finally {
      starting = false;
    }
  }

  async function cancelLink() {
    try {
      await api.cancelLink();
    } catch (err) {
      onToast(err instanceof Error ? err.message : 'Failed to cancel', true);
    }
  }

  async function skipHistory() {
    try {
      await api.skipHistory();
    } catch (err) {
      onToast(err instanceof Error ? err.message : 'Failed to skip history', true);
    }
  }

  let qrDataUrl = $derived(
    status.qr_svg ? `data:image/svg+xml;charset=utf-8,${encodeURIComponent(status.qr_svg)}` : null
  );

  function formatBytes(n: number): string {
    if (n < 1024) return `${n} B`;
    if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`;
    return `${(n / (1024 * 1024)).toFixed(2)} MB`;
  }
</script>

<div class="link-wrap">
  <div class="link-card">
    <div class="logo">
      <SignalLogo size={52} />
    </div>
    <h1>Link your Signal account</h1>
    <p class="sub">
      Links as a secondary device (just like Signal Desktop) with full
      <strong>Link-and-Sync message history transfer</strong>.
    </p>

    {#if status.state === 'linked_syncing_history'}
      <div class="transfer-box">
        <div class="transfer-head">
          <div class="spinner"></div>
          <strong>Transferring Message History</strong>
        </div>

        {#if status.history_transfer.phase === 'waiting_for_phone'}
          <p class="hint">
            Keep Signal open on your phone while it encrypts and uploads your chat history (all text
            messages + last 45 days of media).
          </p>
        {:else if status.history_transfer.phase === 'downloading'}
          <p class="hint">
            Downloading encrypted archive:
            <strong>{formatBytes(status.history_transfer.bytes_downloaded)}</strong>
            {#if status.history_transfer.total_bytes}
              / {formatBytes(status.history_transfer.total_bytes)}
            {/if}
          </p>
          {#if status.history_transfer.total_bytes}
            <div class="bar">
              <div
                class="bar-fill"
                style="width: {Math.min(
                  100,
                  Math.round(
                    (status.history_transfer.bytes_downloaded /
                      status.history_transfer.total_bytes) *
                      100
                  )
                )}%"
              ></div>
            </div>
          {/if}
        {:else if status.history_transfer.phase === 'importing'}
          <p class="hint">
            Decrypting & indexing into local SQLCipher DB…<br />
            <strong>{status.history_transfer.messages_imported.toLocaleString()}</strong> messages ·
            <strong>{status.history_transfer.contacts_imported}</strong> contacts ·
            <strong>{status.history_transfer.groups_imported}</strong> groups
          </p>
        {:else if status.history_transfer.phase === 'failed'}
          <p class="err">{status.history_transfer.error}</p>
        {/if}

        <button class="btn" onclick={skipHistory}>Skip history &amp; open chats</button>
      </div>
    {:else if status.state === 'awaiting_qr_scan'}
      {#if qrDataUrl}
        <div class="qr-box">
          <img src={qrDataUrl} alt="Signal linking QR code" width="240" height="240" />
        </div>
        <ol class="steps">
          <li>Open <strong>Signal</strong> on your phone</li>
          <li>Go to <strong>Settings → Linked Devices → Link New Device</strong></li>
          <li>Scan this QR code and accept <strong>Transfer Message History</strong></li>
        </ol>
      {:else}
        <div class="loading-row">
          <div class="spinner"></div>
          <span>Connecting to Signal provisioning server…</span>
        </div>
      {/if}
      <button class="btn" onclick={cancelLink}>Cancel</button>
    {:else}
      <label class="field">
        <span>Device name (shown in Signal on your phone)</span>
        <input class="input" bind:value={deviceName} placeholder="signal-web-rs" />
      </label>

      {#if status.last_error}
        <p class="err">{status.last_error}</p>
      {/if}

      <button class="btn btn-primary full" onclick={startLink} disabled={starting}>
        {starting ? 'Generating QR…' : 'Generate Linking QR Code'}
      </button>
    {/if}
  </div>
</div>

<style>
  .link-wrap {
    height: 100%;
    display: flex;
    align-items: center;
    justify-content: center;
    padding: 1.5rem;
    background: var(--bg-elevated);
  }
  .link-card {
    width: 100%;
    max-width: 440px;
    background: var(--surface);
    border: 1px solid var(--border);
    border-radius: 18px;
    padding: 1.8rem;
    box-shadow: var(--shadow);
    display: flex;
    flex-direction: column;
    gap: 1rem;
    text-align: center;
  }
  .logo {
    display: flex;
    justify-content: center;
  }
  h1 {
    margin: 0;
    font-size: 1.3rem;
  }
  .sub {
    margin: 0;
    color: var(--text-muted);
    font-size: 0.9rem;
    line-height: 1.45;
  }
  .field {
    display: flex;
    flex-direction: column;
    gap: 0.35rem;
    text-align: left;
    font-size: 0.85rem;
    color: var(--text-muted);
  }
  .qr-box {
    display: flex;
    justify-content: center;
    background: #ffffff;
    padding: 1rem;
    border-radius: 14px;
    border: 1px solid var(--border);
  }
  .qr-box img {
    display: block;
    width: 240px;
    height: 240px;
  }
  .steps {
    margin: 0;
    padding-left: 1.25rem;
    text-align: left;
    font-size: 0.88rem;
    color: var(--text-muted);
    display: flex;
    flex-direction: column;
    gap: 0.35rem;
  }
  .loading-row {
    display: flex;
    align-items: center;
    justify-content: center;
    gap: 0.6rem;
    padding: 1.5rem 0;
    color: var(--text-muted);
  }
  .transfer-box {
    display: flex;
    flex-direction: column;
    gap: 0.9rem;
    padding: 1rem;
    border-radius: 12px;
    background: var(--bg-elevated);
    border: 1px solid var(--border);
  }
  .transfer-head {
    display: flex;
    align-items: center;
    justify-content: center;
    gap: 0.6rem;
  }
  .hint {
    margin: 0;
    font-size: 0.88rem;
    color: var(--text-muted);
    line-height: 1.45;
  }
  .bar {
    height: 8px;
    background: var(--border);
    border-radius: 999px;
    overflow: hidden;
  }
  .bar-fill {
    height: 100%;
    background: var(--accent);
    transition: width 0.2s;
  }
  .full {
    width: 100%;
    padding: 0.65rem;
  }
  .err {
    margin: 0;
    font-size: 0.85rem;
    color: var(--danger);
  }
</style>
