<script lang="ts">
  import { onMount } from 'svelte';
  import { api } from '../api';
  import {
    disablePush,
    enablePush,
    getPushState,
    sendLiveTabTestNotification,
    updatePushPreviewMode,
    type PushUiState,
  } from '../push';
  import type { AuthStatus, DeviceStatus, PushPreviewMode } from '../types';

  interface Props {
    status: DeviceStatus;
    auth: AuthStatus;
    theme: 'light' | 'dark';
    onToggleTheme: () => void;
    onClose: () => void;
    onLoggedOut: () => void;
    onToast: (msg: string, isError?: boolean) => void;
  }
  let { status, auth, theme, onToggleTheme, onClose, onLoggedOut, onToast }: Props = $props();

  let syncing = $state(false);
  let unlinking = $state(false);
  let pushBusy = $state(false);
  let testingPush = $state(false);
  let pushState = $state<PushUiState>({
    supported: false,
    webPushSupported: false,
    permission: 'unsupported',
    mode: 'off',
    subscribed: false,
    endpoint: null,
    previewMode: 'full',
    fallbackReason: null,
  });

  onMount(async () => {
    pushState = await getPushState();
  });

  async function togglePush() {
    pushBusy = true;
    try {
      if (pushState.subscribed) {
        pushState = await disablePush();
        onToast('Notifications disabled');
      } else {
        pushState = await enablePush(pushState.previewMode);
        if (pushState.mode === 'web_push') {
          onToast('Background push notifications enabled (works even when tabs are closed)');
        } else {
          onToast('Live tab notifications enabled (works while Signal Web is open)');
        }
      }
    } catch (err) {
      onToast(err instanceof Error ? err.message : 'Notification setup failed', true);
      pushState = await getPushState();
    } finally {
      pushBusy = false;
    }
  }

  async function retryBackgroundPush() {
    pushBusy = true;
    try {
      pushState = await enablePush(pushState.previewMode);
      if (pushState.mode === 'web_push') {
        onToast('Upgraded to background push notifications (works when tabs are closed)');
      } else {
        onToast('Browser still has no push service — staying on open-tab notifications');
      }
    } catch (err) {
      onToast(err instanceof Error ? err.message : 'Background push retry failed', true);
      pushState = await getPushState();
    } finally {
      pushBusy = false;
    }
  }

  async function onPreviewModeChange(e: Event) {
    const prev = pushState.previewMode;
    const next = (e.currentTarget as HTMLSelectElement).value as PushPreviewMode;
    pushState = { ...pushState, previewMode: next };
    try {
      await updatePushPreviewMode(next);
      if (pushState.subscribed) {
        onToast('Notification preview setting updated');
      }
    } catch (err) {
      pushState = { ...pushState, previewMode: prev };
      onToast(err instanceof Error ? err.message : 'Failed to update preview setting', true);
    }
  }

  async function sendTestPush() {
    testingPush = true;
    try {
      if (pushState.mode === 'live_tab') {
        await sendLiveTabTestNotification();
        onToast('Test notification sent');
        return;
      }
      const res = await api.pushTest(pushState.endpoint);
      const first = res.results[0];
      if (res.ok && first) {
        onToast(`Test push delivered via ${first.endpoint_host} (HTTP ${first.status})`);
      } else {
        const msg = first?.error || `HTTP ${first?.status ?? 0}`;
        onToast(`Test push failed: ${msg}`, true);
      }
    } catch (err) {
      onToast(err instanceof Error ? err.message : 'Test notification failed', true);
    } finally {
      testingPush = false;
    }
  }

  async function syncNow() {
    syncing = true;
    try {
      const res = await api.syncStorage();
      onToast(`Synced ${res.contacts} contacts and ${res.groups} groups`);
    } catch (err) {
      onToast(err instanceof Error ? err.message : 'Sync failed', true);
    } finally {
      syncing = false;
    }
  }

  async function unlinkDevice() {
    if (!confirm('Unlink this device from Signal and clear local messages?')) return;
    unlinking = true;
    try {
      await api.unlink();
      onToast('Device unlinked');
      onClose();
    } catch (err) {
      onToast(err instanceof Error ? err.message : 'Unlink failed', true);
    } finally {
      unlinking = false;
    }
  }

  async function logoutPassword(all = false) {
    try {
      if (all) await api.logoutAll();
      else await api.logout();
      if (!auth.cloudflare_enabled) {
        onLoggedOut();
      } else {
        onToast(
          all
            ? 'Revoked all password sessions (Cloudflare Access session remains active)'
            : 'Cleared password session cookie (Cloudflare Access session remains active)'
        );
      }
      onClose();
    } catch (err) {
      onToast(err instanceof Error ? err.message : 'Logout failed', true);
    }
  }

  function logoutCloudflare() {
    window.location.assign(auth.cf_logout_url || '/cdn-cgi/access/logout');
  }
</script>

<!-- svelte-ignore a11y_click_events_have_key_events -->
<!-- svelte-ignore a11y_no_static_element_interactions -->
<div class="modal-backdrop" onclick={onClose}>
  <div class="modal-card" onclick={(e) => e.stopPropagation()}>
    <div class="modal-header">
      <h2>Settings</h2>
      <button type="button" class="icon-btn" onclick={onClose} aria-label="Close">✕</button>
    </div>

    <div class="kv-list">
      <div class="kv"><span>Status</span><strong>{status.state}</strong></div>
      {#if status.phone_number}
        <div class="kv"><span>Phone</span><strong>{status.phone_number}</strong></div>
      {/if}
      {#if status.device_name}
        <div class="kv"><span>Device</span><strong>{status.device_name}</strong></div>
      {/if}
      <div class="kv">
        <span>Auth</span>
        <strong>{auth.identity?.email || auth.identity?.method || auth.auth_mode}</strong>
      </div>
    </div>

    <div class="push-box">
      <div class="push-top">
        <div>
          <div class="push-title">Notifications</div>
          <div class="push-sub">
            {#if !pushState.supported}
              Not supported in this browser context
            {:else if pushState.mode === 'web_push'}
              Active — works even when tabs are closed
            {:else if pushState.mode === 'live_tab'}
              Active while a tab is open — this browser disables background push services (like Ardia), so closed-tab alerts aren't available
            {:else if pushState.permission === 'denied'}
              Blocked in browser site settings
            {:else}
              Off — enable to receive message alerts
            {/if}
          </div>
        </div>
        <span class="push-pill" class:on={pushState.subscribed}>
          {#if pushState.mode === 'web_push'}
            On
          {:else if pushState.mode === 'live_tab'}
            Open tab
          {:else}
            Off
          {/if}
        </span>
      </div>

      {#if pushState.supported}
        <div class="push-controls">
          <button
            type="button"
            class="btn"
            class:btn-primary={!pushState.subscribed}
            onclick={togglePush}
            disabled={pushBusy}
          >
            {pushBusy
              ? 'Working…'
              : pushState.subscribed
                ? 'Disable Notifications'
                : 'Enable Notifications'}
          </button>

          <label class="preview-row">
            <span>Notification content</span>
            <select
              class="select"
              value={pushState.previewMode}
              onchange={onPreviewModeChange}
            >
              <option value="full">Name &amp; message</option>
              <option value="sender_only">Name only</option>
              <option value="generic">No name or message</option>
            </select>
          </label>

          {#if pushState.subscribed}
            <button
              type="button"
              class="btn"
              onclick={sendTestPush}
              disabled={testingPush}
            >
              {testingPush ? 'Sending test notification…' : 'Send test notification'}
            </button>
          {/if}

          {#if pushState.mode === 'live_tab' && pushState.webPushSupported}
            <button
              type="button"
              class="btn btn-subtle"
              onclick={retryBackgroundPush}
              disabled={pushBusy}
            >
              Retry background push
            </button>
          {/if}
        </div>
      {/if}
    </div>

    <div class="btn-col">
      <button type="button" class="btn" onclick={onToggleTheme}>
        Switch to {theme === 'dark' ? 'Light' : 'Dark'} theme
      </button>

      {#if status.linked}
        <button type="button" class="btn" onclick={syncNow} disabled={syncing}>
          {syncing ? 'Syncing contacts & groups…' : 'Sync Contacts & Groups'}
        </button>
      {/if}

      {#if auth.password_enabled}
        <button type="button" class="btn" onclick={() => logoutPassword(false)}>
          {auth.cloudflare_enabled ? 'Log out password session' : 'Log out'}
        </button>
        <button type="button" class="btn" onclick={() => logoutPassword(true)}>
          {auth.cloudflare_enabled ? 'Revoke all password sessions' : 'Log out all browsers'}
        </button>
      {/if}

      {#if auth.cloudflare_enabled}
        <button type="button" class="btn" onclick={logoutCloudflare}>
          Log out Cloudflare Access
        </button>
      {/if}

      {#if status.linked}
        <button type="button" class="btn btn-danger" onclick={unlinkDevice} disabled={unlinking}>
          {unlinking ? 'Unlinking…' : 'Unlink Signal Device'}
        </button>
      {/if}
    </div>
  </div>
</div>

<style>
  .kv-list {
    display: flex;
    flex-direction: column;
    gap: 0.45rem;
    padding: 0.75rem;
    border-radius: 12px;
    background: var(--bg-elevated);
    border: 1px solid var(--border);
    margin-bottom: 0.85rem;
    font-size: 0.86rem;
  }
  .kv {
    display: flex;
    justify-content: space-between;
    gap: 0.75rem;
  }
  .kv span {
    color: var(--text-muted);
  }
  .push-box {
    padding: 0.8rem;
    border-radius: 12px;
    background: var(--bg-elevated);
    border: 1px solid var(--border);
    margin-bottom: 0.85rem;
  }
  .push-top {
    display: flex;
    align-items: flex-start;
    justify-content: space-between;
    gap: 0.6rem;
    margin-bottom: 0.65rem;
  }
  .push-title {
    font-weight: 600;
    font-size: 0.9rem;
  }
  .push-sub {
    font-size: 0.77rem;
    color: var(--text-muted);
    margin-top: 0.15rem;
  }
  .push-pill {
    font-size: 0.72rem;
    font-weight: 600;
    padding: 0.15rem 0.5rem;
    border-radius: 999px;
    background: var(--bg-hover);
    color: var(--text-muted);
    flex-shrink: 0;
  }
  .push-pill.on {
    background: color-mix(in srgb, var(--success) 20%, transparent);
    color: var(--success);
  }
  .push-controls {
    display: flex;
    flex-direction: column;
    gap: 0.5rem;
  }
  .preview-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 0.6rem;
    font-size: 0.82rem;
    color: var(--text-muted);
  }
  .select {
    background: var(--bg);
    color: var(--text);
    border: 1px solid var(--border);
    border-radius: 8px;
    padding: 0.32rem 0.55rem;
    font-size: 0.82rem;
  }
  .btn-subtle {
    font-size: 0.82rem;
    color: var(--text-muted);
  }
  .btn-col {
    display: flex;
    flex-direction: column;
    gap: 0.5rem;
  }
</style>
