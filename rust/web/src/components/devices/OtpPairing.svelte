<script lang="ts">
  import Button from '../Button.svelte';
  import Field from '../Field.svelte';
  import PasswordField from '../shell/PasswordField.svelte';
  import { api, type PairingAccess } from '../../lib/api';
  import { errorMessage } from '../../lib/errors';

  // The host accepts a one-time PIN for three minutes.
  const LIFETIME_MS = 180_000;

  let { access }: { access?: PairingAccess } = $props();

  const uid = $props.id();
  let passphrase = $state('');
  let deviceName = $state('');
  let busy = $state(false);
  let issue = $state<string | null>(null);
  let edited = $state(false);
  let otp = $state<{ pin: string; host: string; address: string; expires: number; access?: PairingAccess } | null>(null);
  let now = $state(Date.now());

  const tooShort = $derived([...passphrase].length < 4);
  const left = $derived(otp ? Math.max(0, Math.ceil((otp.expires - now) / 1000)) : 0);
  const expired = $derived(left === 0);
  const changed = $derived(edited || (otp && otp.access !== access));
  const countdown = $derived(`${Math.floor(left / 60)}:${String(left % 60).padStart(2, '0')}`);

  $effect(() => {
    if (!otp || expired) return;
    const timer = setInterval(() => (now = Date.now()), 1000);
    return () => clearInterval(timer);
  });

  async function create(event: SubmitEvent) {
    event.preventDefault();
    if (tooShort || busy) return;
    busy = true;
    issue = null;
    const requested = access;
    const sentAt = Date.now();
    // A replacement may reach the PC even when its response is lost.
    // Never present the previous PIN after starting a new request.
    otp = null;
    edited = false;
    try {
      const result = await api.clients.otp(passphrase, deviceName.trim(), requested);
      now = Date.now();
      otp = { pin: result.otp, host: result.name, address: result.ip, expires: sentAt + LIFETIME_MS, access: requested };
    } catch (error) {
      issue = errorMessage(error);
    } finally {
      busy = false;
    }
  }
</script>

<div class="otp">
  <form class="form" onsubmit={create} oninput={() => { if (otp) edited = true; }}>
    <div class="form-grid">
      <PasswordField label="Passphrase" id="{uid}-passphrase" name="passphrase" oneTime {busy}
        hint="Choose at least 4 characters. Enter the same passphrase on your device." bind:value={passphrase} />
      <Field label="Device name" id="{uid}-name" hint="Optional. Leave blank to use the name sent by your device.">
        <input id="{uid}-name" class="input" autocomplete="off" aria-describedby="{uid}-name-hint" readonly={busy} bind:value={deviceName} />
      </Field>
    </div>
    {#if issue !== null}
      <p class="notice danger" role="alert">Creating a PIN failed: {issue}</p>
    {/if}
    <div>
      <Button type="submit" variant="primary" {busy} disabled={tooShort}>{otp ? 'Create a new PIN' : 'Create PIN'}</Button>
    </div>
  </form>

  {#if otp}
    <div class="result" aria-live="polite">
      {#if !expired && !changed}
        <span class="code num" aria-label="PIN {otp.pin.split('').join(' ')}">{otp.pin}</span>
      {/if}
      <div class="details">
        {#if expired}
          <p><strong>This PIN expired.</strong> Create a new one.</p>
        {:else if changed}
          <p>These changes don’t apply to the previous PIN. It may still work until it expires. Create a new PIN to replace it.</p>
        {:else}
          <p aria-live="off">Expires in <span class="num">{countdown}</span>. Works once.</p>
          <p>In Nightjar, open this PC’s options and choose <strong>Pair with one-time PIN</strong>. Enter the PIN above and your passphrase.</p>
          <p class="muted">In Artemis, choose “Pair with OTP”.</p>
        {/if}
        {#if !expired && !changed && (otp.host || otp.address)}
          <p class="muted">
            This PC: {otp.host}{otp.host && otp.address ? ', ' : ''}<span class="num">{otp.address}</span>
          </p>
        {/if}
      </div>
    </div>
  {/if}
</div>

<style>
  .otp {
    display: grid;
    gap: var(--space-4);
    align-content: start;
    max-width: 720px;
  }
  .form {
    display: grid;
    gap: var(--space-3);
  }
  .result {
    display: flex;
    gap: var(--space-3) var(--space-4);
    align-items: center;
    flex-wrap: wrap;
    padding: var(--space-3) var(--space-4);
    border: 1px solid var(--line-strong);
    border-radius: var(--radius);
    background: var(--sunken);
  }
  .code {
    font-size: var(--text-2xl);
    font-weight: var(--weight-semibold);
    line-height: 1;
    letter-spacing: 0.18em;
  }
  .details {
    display: grid;
    gap: var(--space-1);
    flex: 1 1 200px;
    font-size: var(--text-sm);
  }
</style>
