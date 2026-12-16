<script lang="ts">
  import { api } from '../api';
  import type { AuthStatus, DeviceStatus } from '../types';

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

  async function logout(all = false) {
    try {
      if (all) await api.logoutAll();
      else await api.logout();
      onLoggedOut();
      onClose();
    } catch (err) {
      onToast(err instanceof Error ? err.message : 'Logout failed', true);
    }
  }
</script>

<!-- svelte-ignore a11y_click_events_have_key_events -->
<!-- svelte-ignore a11y_no_static_element_interactions -->
<div class="modal-backdrop" onclick={onClose}>
  <div class="modal-card" onclick={(e) => e.stopPropagation()}>
    <div class="modal-header">
      <h2>Settings</h2>
      <button class="btn btn-ghost" onclick={onClose}>✕</button>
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

    <div class="btn-col">
      <button class="btn" onclick={onToggleTheme}>
        Switch to {theme === 'dark' ? 'Light' : 'Dark'} theme
      </button>

      {#if status.linked}
        <button class="btn" onclick={syncNow} disabled={syncing}>
          {syncing ? 'Syncing contacts & groups…' : 'Sync Contacts & Groups'}
        </button>
      {/if}

      {#if auth.password_enabled}
        <button class="btn" onclick={() => logout(false)}>Log out</button>
        <button class="btn" onclick={() => logout(true)}>Log out all browsers</button>
      {/if}

      {#if status.linked}
        <button class="btn btn-danger" onclick={unlinkDevice} disabled={unlinking}>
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
    margin-bottom: 1rem;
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
  .btn-col {
    display: flex;
    flex-direction: column;
    gap: 0.5rem;
  }
</style>
