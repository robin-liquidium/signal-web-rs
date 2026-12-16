<script lang="ts">
  import { api } from '../api';
  import type { Contact, Conversation } from '../types';

  interface Props {
    onClose: () => void;
    onStarted: (conv: Conversation) => void;
    onToast: (msg: string, isError?: boolean) => void;
  }
  let { onClose, onStarted, onToast }: Props = $props();

  let identifier = $state('');
  let contacts = $state<Contact[]>([]);
  let loading = $state(false);

  $effect(() => {
    api
      .listContacts()
      .then((res) => (contacts = res.contacts))
      .catch(() => {});
  });

  let filtered = $derived.by(() => {
    const q = identifier.trim().toLowerCase();
    if (!q) return contacts.slice(0, 30);
    return contacts
      .filter(
        (c) =>
          c.display_name.toLowerCase().includes(q) ||
          (c.phone_number && c.phone_number.includes(q)) ||
          (c.username && c.username.toLowerCase().includes(q))
      )
      .slice(0, 30);
  });

  async function start(id: string) {
    if (!id.trim() || loading) return;
    loading = true;
    try {
      const res = await api.startChat(id.trim());
      onStarted(res.conversation);
      onClose();
    } catch (err) {
      onToast(err instanceof Error ? err.message : 'Could not start chat', true);
    } finally {
      loading = false;
    }
  }
</script>

<!-- svelte-ignore a11y_click_events_have_key_events -->
<!-- svelte-ignore a11y_no_static_element_interactions -->
<div class="modal-backdrop" onclick={onClose}>
  <div class="modal-card" onclick={(e) => e.stopPropagation()}>
    <div class="modal-header">
      <h2>New conversation</h2>
      <button class="btn btn-ghost" onclick={onClose}>✕</button>
    </div>

    <form
      class="row"
      onsubmit={(e) => {
        e.preventDefault();
        start(identifier);
      }}
    >
      <input
        class="input"
        bind:value={identifier}
        placeholder="Contact name, Signal username (name.01), or UUID"
      />
      <button class="btn btn-primary" type="submit" disabled={loading || !identifier.trim()}>
        Start
      </button>
    </form>

    <div class="contacts">
      {#each filtered as c (c.aci)}
        <button class="contact-row" onclick={() => start(c.aci)}>
          <strong>{c.display_name}</strong>
          <span class="muted">{c.phone_number || c.username || c.aci.slice(0, 12)}</span>
        </button>
      {/each}
      {#if filtered.length === 0}
        <p class="muted center">No matching synced contacts</p>
      {/if}
    </div>
  </div>
</div>

<style>
  .row {
    display: flex;
    gap: 0.5rem;
    margin-bottom: 0.9rem;
  }
  .contacts {
    display: flex;
    flex-direction: column;
    gap: 0.25rem;
    max-height: 300px;
    overflow-y: auto;
  }
  .contact-row {
    border: none;
    background: transparent;
    padding: 0.55rem 0.65rem;
    border-radius: 10px;
    display: flex;
    align-items: center;
    justify-content: space-between;
    text-align: left;
  }
  .contact-row:hover {
    background: var(--bg-hover);
  }
  .muted {
    color: var(--text-muted);
    font-size: 0.82rem;
  }
  .center {
    text-align: center;
  }
</style>
