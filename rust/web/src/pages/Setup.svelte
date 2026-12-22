<script lang="ts">
  import AuthLayout from '../components/AuthLayout.svelte';
  import SessionDisplay from '../components/overview/SessionDisplay.svelte';
  import Button from '../components/Button.svelte';
  import Field from '../components/Field.svelte';
  import PasswordField from '../components/shell/PasswordField.svelte';
  import { api } from '../lib/api';
  import { navigate } from '../lib/router.svelte';
  import { checkSession } from '../lib/session.svelte';

  let username = $state('');
  let password = $state('');
  let confirmation = $state('');
  let busy = $state(false);
  // Preserve first-run sign-in behaviour while letting a shared browser opt out.
  let remember = $state(true);
  let created = $state(false);
  let error = $state('');
  /** Create account was pressed: missing or short values show their message from then on. */
  let tried = $state(false);

  // The button stays a ready primary button; what is missing shows on the field when it is pressed.
  const problems = $derived({
    username: username.trim() ? '' : 'Enter a username.',
    password: password.length >= 8 ? '' : 'Use at least 8 characters.',
    confirmation: confirmation === password ? '' : 'The passwords do not match.',
  });
  const usernameError = $derived(tried ? problems.username : '');
  const passwordError = $derived(tried ? problems.password : '');
  // A different confirmation shows as soon as one is typed.
  const confirmationError = $derived(tried || confirmation.length > 0 ? problems.confirmation : '');

  async function submit(event: SubmitEvent) {
    event.preventDefault();
    if (busy || created) return;
    // Saved values can arrive without input events from a password manager.
    const form = new FormData(event.currentTarget as HTMLFormElement);
    username = String(form.get('username') ?? '');
    password = String(form.get('password') ?? '');
    confirmation = String(form.get('confirmation') ?? '');
    error = '';
    tried = true;
    const first = problems.username ? 'new-username' : problems.password ? 'new-password' : problems.confirmation ? 'confirm-password' : '';
    if (first) {
      document.getElementById(first)?.focus();
      return;
    }
    busy = true;
    const trimmed = username.trim();
    const persist = remember;
    let accountSaved = false;
    try {
      await api.auth.setPassword({ newUsername: trimmed, newPassword: password, confirmNewPassword: confirmation });
      accountSaved = true;
      await api.auth.login(trimmed, password, persist);
      navigate('/', { replace: true });
      await checkSession();
    } catch (failure) {
      // Creating the account and starting the browser session are separate
      // requests. Never repeat a successful password change to retry sign-in.
      if (accountSaved) {
        created = true;
        password = confirmation = '';
      }
      error = failure instanceof Error ? failure.message : String(failure);
    } finally {
      busy = false;
    }
  }

  function signIn() {
    navigate('/login', { replace: true });
    void checkSession();
  }
</script>

<AuthLayout>
  {#snippet illustration()}<SessionDisplay idle />{/snippet}
  {#if created}
    <header>
      <h1>Account created</h1>
      <p>Automatic sign-in failed. Sign in with the username and password you just chose.</p>
    </header>
    <p class="notice danger" role="alert">{error}</p>
    <Button variant="primary" onclick={signIn}>Continue to sign in</Button>
  {:else}
    <header>
      <h1>Set up Rubylight</h1>
      <p>Create a console account on this PC. Next, pair a device with Nightjar or Moonlight.</p>
    </header>
    <ol aria-label="Setup steps">
      <li aria-current="step"><span aria-hidden="true">1</span>Account</li>
      <li><span aria-hidden="true">2</span>Pair</li>
      <li><span aria-hidden="true">3</span>Play</li>
    </ol>
    <form onsubmit={submit} novalidate>
      <Field label="Username" id="new-username" error={usernameError || undefined}>
        <input id="new-username" name="username" class="input" autocomplete="username" autocapitalize="none" spellcheck="false" required readonly={busy}
          aria-invalid={usernameError ? true : undefined} aria-describedby={usernameError ? 'new-username-error' : undefined} bind:value={username} />
      </Field>
      <PasswordField id="new-password" name="password" label="Password" hint="At least 8 characters." error={passwordError} creating {busy} bind:value={password} />
      <PasswordField id="confirm-password" name="confirmation" label="Confirm password" error={confirmationError} creating {busy} bind:value={confirmation} />
      <label class="remember" inert={busy}><input type="checkbox" bind:checked={remember} /> Keep me signed in on this browser</label>
      {#if error}<p class="notice danger" role="alert">{error}</p>{/if}
      <Button type="submit" variant="primary" {busy}>Create account</Button>
    </form>
  {/if}
</AuthLayout>

<style>
  header { display: grid; gap: var(--space-2); }
  ol, li { display: flex; align-items: center; gap: var(--space-2); }
  ol { margin: 0; padding: 0; list-style: none; }
  li { color: var(--muted); font-weight: var(--weight-medium); }
  li:not(:last-child) { flex: 1; }
  li:not(:last-child)::after {
    content: '';
    flex: 1;
    height: 1px;
    background: var(--line-strong);
  }
  li[aria-current] { color: var(--ink); font-weight: var(--weight-semibold); }
  li span {
    display: grid;
    place-items: center;
    width: 26px;
    height: 26px;
    border-radius: 50%;
    background: var(--panel);
    border: 1px solid var(--line-strong);
    color: var(--ink-2);
    font-size: var(--text-xs);
    font-weight: var(--weight-semibold);
  }
  li[aria-current] span {
    border-color: var(--accent);
    background: var(--accent);
    color: var(--accent-ink);
  }
  form :global(.button) { width: 100%; }
  .input[aria-invalid='true'] { border-color: var(--danger); }
</style>
