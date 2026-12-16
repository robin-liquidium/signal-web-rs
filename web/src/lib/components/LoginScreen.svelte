<script lang="ts">
  import { api } from '../api';

  interface Props {
    onSuccess: () => void;
    authMode: string;
  }
  let { onSuccess, authMode }: Props = $props();

  let password = $state('');
  let loading = $state(false);
  let error = $state('');

  async function submit(e: Event) {
    e.preventDefault();
    if (!password.trim() || loading) return;
    loading = true;
    error = '';
    try {
      await api.login(password);
      password = '';
      onSuccess();
    } catch (err) {
      error = err instanceof Error ? err.message : 'Login failed';
    } finally {
      loading = false;
    }
  }
</script>

<div class="auth-wrap">
  <form class="auth-card" onsubmit={submit}>
    <div class="logo">
      <svg viewBox="0 0 100 100" width="44" height="44" aria-hidden="true">
        <circle cx="50" cy="50" r="44" fill="var(--accent)" />
        <path
          d="M30 48c0-11 9-20 20-20s20 9 20 20-9 20-20 20c-3 0-6-.7-9-2l-10 3 3-9c-2.5-3.3-4-7.5-4-12z"
          fill="white"
        />
      </svg>
    </div>
    <h1>Signal Web</h1>
    <p class="sub">Self-hosted encrypted Signal client</p>

    {#if authMode === 'cloudflare'}
      <p class="error">
        Cloudflare Access authentication required. Open this app through your configured Cloudflare
        Access domain.
      </p>
    {:else}
      <label class="field">
        <span>Password</span>
        <input
          class="input"
          type="password"
          bind:value={password}
          placeholder="Enter admin password"
          autocomplete="current-password"
          required
        />
      </label>

      {#if error}
        <p class="error">{error}</p>
      {/if}

      <button class="btn btn-primary full" type="submit" disabled={loading}>
        {loading ? 'Unlocking…' : 'Sign in'}
      </button>
    {/if}
  </form>
</div>

<style>
  .auth-wrap {
    height: 100%;
    display: flex;
    align-items: center;
    justify-content: center;
    padding: 1.5rem;
    background: var(--bg-elevated);
  }
  .auth-card {
    width: 100%;
    max-width: 380px;
    background: var(--surface);
    border: 1px solid var(--border);
    border-radius: 18px;
    padding: 2rem 1.75rem;
    box-shadow: var(--shadow);
    display: flex;
    flex-direction: column;
    gap: 0.9rem;
    text-align: center;
  }
  .logo {
    display: flex;
    justify-content: center;
  }
  h1 {
    margin: 0;
    font-size: 1.35rem;
  }
  .sub {
    margin: -0.4rem 0 0.4rem;
    color: var(--text-muted);
    font-size: 0.9rem;
  }
  .field {
    display: flex;
    flex-direction: column;
    text-align: left;
    gap: 0.35rem;
    font-size: 0.85rem;
    color: var(--text-muted);
  }
  .full {
    width: 100%;
    padding: 0.65rem;
  }
  .error {
    margin: 0;
    font-size: 0.85rem;
    color: var(--danger);
  }
</style>
