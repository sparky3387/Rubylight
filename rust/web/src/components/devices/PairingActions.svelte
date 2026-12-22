<script lang="ts" module>
  export type Decision = 'sent' | 'declined';
</script>

<script lang="ts">
  import { onMount, tick } from 'svelte';
  import Button from '../Button.svelte';
  import { api, watchSession, type PairingAccess, type PendingPairing } from '../../lib/api';
  import { errorMessage } from '../../lib/errors';
  import { failed, notify } from '../../lib/feedback.svelte';
  import { pairingSource } from '../../lib/format';
  import { finishPending, pendingKey, refreshPending, session } from '../../lib/session.svelte';

  // Both parents key the controls by the wait, so a replacement always starts empty.
  let { request, access, compact = false, onresult }: {
    request: PendingPairing;
    access?: PairingAccess;
    compact?: boolean;
    onresult?: (target: PendingPairing, result: Decision) => void;
  } = $props();

  const uid = $props.id();
  let pin = $state('');
  let busy = $state<'pair' | 'decline' | null>(null);
  let rejected = $state(false);
  let declineError = $state('');
  let input: HTMLInputElement;
  let form: HTMLFormElement;
  let position = -1;
  let resolved = false;
  const complete = $derived(/^\d{4}$/.test(pin));

  // Removal can come from our action, another console or an expired request.
  // Stop at the next request, never inside another device's editable PIN.
  onMount(() => {
    const main = form.closest('main');
    const current = watchSession();
    return () => {
      if (position < 0 || !main) return;
      void tick().then(() => {
        if (!current() || !main.isConnected || document.activeElement !== document.body) return;
        const requests = main.querySelectorAll<HTMLElement>('[data-pairing-request]');
        const next = requests[Math.min(position, requests.length - 1)];
        if (!resolved && (compact || next)) notify('That pairing request ended. Check for a new request before entering a PIN.');
        (next ?? main.querySelector<HTMLElement>('#pair-pin, #pair-welcome') ?? main).focus();
      });
    };
  });

  function typed(event: Event & { currentTarget: HTMLInputElement }) {
    rejected = false;
    declineError = '';
    pin = event.currentTarget.value.replace(/\D/g, '').slice(0, 4);
    event.currentTarget.value = pin;
  }

  async function decide(action: 'pair' | 'decline') {
    const target = request;
    if (busy || (action === 'pair' && !complete)) return;
    const current = watchSession();
    const waiting = () => session.pending.some(item => pendingKey(item) === pendingKey(target));
    busy = action;
    rejected = false;
    declineError = '';
    // Keep keyboard focus here when the pressed button becomes disabled.
    if (form.contains(document.activeElement) && document.activeElement !== input) form.focus({ preventScroll: true });
    try {
      if (action === 'decline') {
        if (!target.request_id) return;
        const answer = await api.clients.denyPending(target.uniqueid, target.request_id);
        if (answer?.status !== true) throw new Error('The host didn’t confirm the decision. Try again.');
      } else {
        // A WebRTC device keeps its own default permissions.
        await api.clients.pin(pin, target.uniqueid, target.name, target.webrtc ? undefined : access, target.request_id);
      }
      if (!current() || !waiting()) return;
      resolved = true;
      finishPending(target);
      if (action === 'decline') {
        onresult?.(target, 'declined');
        if (compact || session.pending.length) {
          notify(`Declined the request from ${target.name}. Paired devices keep their access.`);
        }
      } else {
        onresult?.(target, 'sent');
        notify(`PIN sent to ${target.name}. Check the device for the result. If it rejects the PIN, start pairing again on the device and enter its new PIN.`, 'info', 8000);
      }
    } catch (error) {
      if (!current() || !waiting()) return;
      if (action === 'decline') {
        declineError = errorMessage(error) || 'Try again.';
      } else {
        failed('Pairing failed', error, 'danger');
        pin = '';
        rejected = true;
      }
    } finally {
      // A refused request can already be gone. Only offer a retry for the same wait.
      if (current()) await refreshPending().catch(() => {});
      busy = null;
    }
    await tick();
    if (!current() || !waiting() || !form?.contains(document.activeElement)) return;
    if (declineError) form.querySelector<HTMLButtonElement>('button[type="button"]')?.focus();
    else if (rejected) input.focus();
  }
</script>

<form
  bind:this={form}
  data-pairing-request
  class="entry"
  class:compact
  aria-label="Pairing request for {request.name}"
  tabindex="-1"
  onfocusin={() => { position = Array.from(document.querySelectorAll('[data-pairing-request]')).indexOf(form); }}
  onfocusout={(event) => { if (event.relatedTarget) position = -1; }}
  onsubmit={(event) => { event.preventDefault(); void decide('pair'); }}
>
  <input
    bind:this={input}
    class="input pin num"
    inputmode="numeric"
    enterkeyhint="send"
    readonly={!!busy}
    aria-label="{compact ? 'PIN for' : 'PIN shown on'} {request.name}"
    aria-invalid={rejected || undefined}
    aria-describedby={[request.address && uid + '-source', rejected && uid + '-error'].filter(Boolean).join(' ') || undefined}
    autocomplete="one-time-code"
    placeholder="PIN"
    value={pin}
    oninput={typed}
  />
  {#if request.address}
    <span class="visually-hidden" id="{uid}-source">Request from {pairingSource(request.address)}</span>
  {/if}
  <div class="actions">
    <Button type="submit" variant="primary" busy={busy === 'pair'} disabled={!!busy || !complete}>
      {request.request_id ? 'Approve' : compact ? 'Pair' : 'Pair device'}
    </Button>
    {#if request.request_id}
      <Button type="button" busy={busy === 'decline'} disabled={!!busy}
        title="End only this request. Paired devices keep their access." onclick={() => decide('decline')}>
        Decline<span class="visually-hidden"> request from {request.name}</span>
      </Button>
    {/if}
  </div>
  {#if rejected}
    <p class="retry" id="{uid}-error" role="alert">Check the PIN on your device and try again. If it expired, start pairing again on the device.</p>
  {:else if declineError}
    <p class="retry" role="alert">Couldn’t decline this request. {declineError}</p>
  {/if}
</form>

<style>
  .entry {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    flex-wrap: wrap;
    min-width: 0;
    border-radius: var(--radius);
  }
  .actions {
    display: flex;
    flex: 1 1 max-content;
    flex-wrap: wrap;
    gap: var(--space-2);
    min-width: 0;
  }
  .actions :global(.button) {
    flex: 1 1 auto;
    min-height: 52px;
    padding-inline: var(--space-3);
  }
  .pin {
    /* Leave room for all four spaced digits and the field's padding before wrapping. */
    flex: 1 1 auto;
    width: 9rem;
    min-width: 0;
    height: 52px;
    border-color: var(--line-strong);
    background: var(--field);
    font-size: var(--text-xl);
    font-weight: var(--weight-semibold);
    letter-spacing: 0.32em;
    text-align: center;
    text-indent: 0.32em;
  }
  .pin::placeholder {
    color: var(--muted);
    font-family: var(--font);
    font-size: var(--text-md);
    font-weight: var(--weight-regular);
    letter-spacing: var(--tracking-label);
  }
  .compact .pin {
    width: 8rem;
    height: var(--control-height);
    font-size: var(--text-lg);
  }
  .compact .actions :global(.button) { min-height: var(--control-height); }
  .retry {
    flex: 1 0 100%;
    font-size: var(--text-sm);
    color: var(--danger);
    overflow-wrap: anywhere;
  }
</style>
