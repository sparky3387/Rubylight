<script lang="ts">
  import { onMount, tick } from 'svelte';
  import Button from '../components/Button.svelte';
  import AuthLayout from '../components/AuthLayout.svelte';
  import SessionDisplay from '../components/overview/SessionDisplay.svelte';
  import Disclosure from '../components/Disclosure.svelte';
  import Field from '../components/Field.svelte';
  import PasswordField from '../components/shell/PasswordField.svelte';
  import { api } from '../lib/api';
  import { navigate, query } from '../lib/router.svelte';
  import { checkSession } from '../lib/session.svelte';

  let remember = $state(false);
  let busy = $state(false);
  let error = $state('');
  /** Set on this PC: the program that sets a new sign-in. */
  let program = $state('');

  onMount(async () => {
    try {
      program = (await api.auth.status()).creds_program ?? '';
    } catch {
      // The sign-in form works without the reset help.
    }
  });

  async function submit(event: SubmitEvent) {
    event.preventDefault();
    if (busy) return;
    // Read the fields themselves: a browser can fill saved values in
    // without the input events a binding relies on.
    const form = new FormData(event.currentTarget as HTMLFormElement);
    busy = true;
    error = '';
    try {
      await api.auth.login(String(form.get('username') ?? '').trim(), String(form.get('password') ?? ''), remember);
      const next = query('next');
      navigate(next && next.startsWith('/') && !next.startsWith('//') ? next : '/', { replace: true });
      await checkSession();
    } catch (failure) {
      error = failure instanceof Error ? failure.message : String(failure);
      void tick().then(() => {
        const password = document.getElementById('password') as HTMLInputElement | null;
        password?.focus();
        password?.select();
      });
    } finally {
      busy = false;
    }
  }
</script>

<AuthLayout>
  {#snippet illustration()}<SessionDisplay idle />{/snippet}
  <form onsubmit={submit}>
    <h1>Sign in</h1>
    <p>Use your Rubylight account for this PC. An imported profile keeps its original sign-in.</p>
    <Field label="Username" id="username">
      <input id="username" name="username" class="input" autocomplete="username" autocapitalize="none" spellcheck="false" required readonly={busy} />
    </Field>
    <PasswordField id="password" name="password" label="Password" {busy} />
    <label class="remember" inert={busy}><input type="checkbox" bind:checked={remember} /> Keep me signed in on this browser</label>
    {#if error}<p class="notice danger" role="alert">{error}</p>{/if}
    <Button type="submit" variant="primary" {busy}>Sign in</Button>
    {#if program}
      <div class="forgot">
        <Disclosure variant="inline" title="Forgot your sign-in?">
          <p>
            On this PC, open PowerShell as administrator and run this with a new username and a password of at least 8
            characters. Then sign in here with them.
          </p>
          <code>&amp; "{program}" --creds NAME PASSWORD</code>
        </Disclosure>
      </div>
    {/if}
  </form>
</AuthLayout>

<style>
  .forgot {
    font-size: var(--text-sm);
    color: var(--ink-2);
  }
  .forgot p {
    margin-bottom: var(--space-2);
  }
  .forgot code {
    display: block;
    padding: var(--space-2) var(--space-3);
    border: 1px solid var(--line);
    border-radius: var(--radius-sm);
    background: var(--sunken);
    color: var(--ink);
    overflow-wrap: anywhere;
    user-select: all;
  }
</style>
