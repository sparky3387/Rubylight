<script lang="ts">
  // Nightjar can scan this PC's code or show a PIN, as Moonlight does.
  // Submitting a PIN does not confirm pairing. Only the paired list does.
  import { onMount, tick, untrack } from 'svelte';
  import Button from '../Button.svelte';
  import CopyButton from '../CopyButton.svelte';
  import Icon from '../Icon.svelte';
  import Panel from '../Panel.svelte';
  import AccessChoice from './AccessChoice.svelte';
  import OtpPairing from './OtpPairing.svelte';
  import type { Decision } from './PairingActions.svelte';
  import PairingCinema from './PairingCinema.svelte';
  import PendingRequest from './PendingRequest.svelte';
  import QrPairing from './QrPairing.svelte';
  import { ACCESS_CHOICES, accessLabel, type Access } from './access';
  import { knownDevices, newlyPaired } from './paired';
  import { pairLinkTarget, type PairTarget } from './pairLink';
  import { api, PERM, type Client, type PendingPairing } from '../../lib/api';
  import { failed, notify } from '../../lib/feedback.svelte';
  import { poll } from '../../lib/format';
  import { query, route } from '../../lib/router.svelte';
  import { pendingKey, refreshMetadata, refreshPending, session } from '../../lib/session.svelte';

  let {
    title = 'Pair a device',
    bare = false,
    clients,
    onrefresh,
    onpaired,
  }: {
    title?: string;
    bare?: boolean;
    /** The paired devices when the page polls them already; without them the panel polls the list itself, as often as Devices does. */
    clients?: Client[] | null;
    onrefresh?: () => Promise<void>;
    /** A device paired here, or the user returned to the code for another device. */
    onpaired?: (client: Client | null) => void;
  } = $props();

  const others = $derived((session.metadata?.pc_addresses ?? []).filter(address => address !== session.metadata?.pc_address));
  // On unless the settings file turns it off (`qr_pairing = false`).
  const qr = $derived(session.metadata ? session.metadata.qr_pairing !== false : false);
  const qrOff = $derived(session.metadata?.qr_pairing === false);
  const pairingOff = $derived(session.metadata?.enable_pairing === false);
  // The first device always gets Everything, so the choice waits for the second.
  const choosing = $derived((session.metadata?.paired_devices ?? 0) > 0 && !pairingOff);
  // Pairing is approved here, by showing a code or typing a PIN, so the device may play.
  let access = $state<Access>('play');
  let allowing = $state(false);

  // The pairing moment: a device that wasn't in the list the panel saw before.
  let own = $state<Client[] | null>(null);
  /** Why the panel's own device-list poll failed, shown instead of silently going stale. */
  let clientsError = $state('');
  const list = $derived(clients === undefined ? own : clients);
  let known: Set<string> | null = null;
  let welcome = $state<Client | null>(null);
  const asking = $derived(!pairingOff && session.pending.length > 0);
  const preset = $derived(ACCESS_CHOICES.find((choice) => choice.id === access));
  let method = $state<'pin' | 'qr' | null>(null);
  const selected = $derived(pairingOff ? 'qr' : method ?? (qrOff || asking ? 'pin' : 'qr'));
  let receipt = $state<{ device: string; outcome: Decision | 'ended' } | null>(null);
  const result = $derived(!asking && !pairingOff && !welcome ? receipt : null);
  const sent = $derived(result?.outcome === 'sent');
  const pinTitle = $derived(!result ? 'Enter a PIN' : sent ? 'PIN sent'
    : result.outcome === 'declined' ? 'Request declined' : 'Request ended');
  let checking = $state(false);
  let pendingError = $state(false);
  let checked = $state(false);
  let latestList = 0;
  let previousRequest: PendingPairing | undefined;
  let pinHeading = $state<HTMLHeadingElement>();
  let qrHeading = $state<HTMLHeadingElement>();
  let welcomeHeading = $state<HTMLHeadingElement>();

  // A new request brings the PIN method forward on a phone. Keep ordinary
  // polling from ever taking focus or clearing a PIN the user is still typing.
  $effect(() => {
    const first = session.pending[0];
    if (first && (!previousRequest || pendingKey(first) !== pendingKey(previousRequest))) {
      method = 'pin';
      receipt = null;
      checked = false;
      pendingError = false;
      untrack(() => {
        if (welcome) {
          welcome = null;
          onpaired?.(null);
        }
      });
    } else if (previousRequest && !first && !untrack(() => receipt)) {
      receipt = { device: previousRequest.name, outcome: 'ended' };
    }
    previousRequest = first;
  });

  $effect(() => {
    const current = list;
    if (!current) return;
    const added = newlyPaired(known, current);
    known = knownDevices(current);
    if (!added) {
      // The success card must not outlive a removed device or keep an access
      // level that someone has changed in the list below.
      const last = untrack(() => welcome);
      if (last) {
        const updated = current.find((client) => client.uuid === last.uuid);
        if (!updated || updated.enabled !== last.enabled || updated.name !== last.name || updated.perm !== last.perm) {
          welcome = updated ?? null;
          onpaired?.(welcome);
          if (!updated) {
            checked = false;
            refreshMetadata().catch(() => {});
          }
        }
      }
      return;
    }
    // Keep every remaining PIN field mounted and focused while another device pairs.
    if (untrack(() => asking)) {
      notify(`${added.name} is paired.`, 'ok');
      refreshMetadata().catch(() => {});
      return;
    }
    welcome = added;
    receipt = null;
    const wasPairing = document.activeElement?.closest('.ways');
    if (wasPairing) void tick().then(() => welcomeHeading?.focus({ preventScroll: true }));
    untrack(() => {
      refreshMetadata().catch(() => {});
      onpaired?.(added);
    });
  });

  async function loadClients() {
    const id = ++latestList;
    try {
      const current = (await api.clients.list()).clients;
      if (id !== latestList) return;
      own = current;
      clientsError = '';
    } catch (error) {
      if (id === latestList) clientsError = error instanceof Error ? error.message : String(error);
    }
  }

  async function checkRequests(event: MouseEvent) {
    if (checking) return;
    const button = event.currentTarget as HTMLButtonElement;
    const focused = document.activeElement === button;
    if (focused) pinHeading?.focus({ preventScroll: true });
    checking = true;
    try {
      await Promise.all([refreshPending(), sent ? (onrefresh ?? loadClients)() : undefined]);
      if (!sent) receipt = null;
      checked = true;
      pendingError = false;
    } catch {
      pendingError = true;
    } finally {
      checking = false;
    }
    await tick();
    if (focused && document.activeElement === pinHeading) {
      (pinHeading?.parentElement?.querySelector<HTMLInputElement>('.requests input') ?? button).focus();
    }
  }

  onMount(() => {
    refreshMetadata().catch(() => {});
    refreshPending().catch(() => { pendingError = true; });
    if (clients !== undefined) return;
    return poll(loadClients, 5000);
  });

  function pinResult(target: PendingPairing, outcome: Decision) {
    if (session.pending.length) return;
    receipt = { device: target.name, outcome };
    checked = false;
  }

  function pairAnother() {
    welcome = null;
    receipt = null;
    checked = false;
    onpaired?.(null);
    void tick().then(() => (selected === 'qr' ? qrHeading : pinHeading)?.focus());
  }

  // The toast can open before the request arrives. Hand focus from the
  // waiting heading to that first PIN only if the user hasn't moved away.
  let followed: { search: string; target: PairTarget } | null = null;
  $effect(() => {
    const search = route.search;
    const target = pairLinkTarget(query('pair'), session.pending.length, qr, pairingOff);
    if (!target || !session.metadata) {
      followed = null;
      return;
    }
    const previous = followed?.search === search ? followed.target : null;
    if (previous === target || previous === 'pin' || previous === 'qr') return;
    followed = { search, target };
    method = target === 'pin' || target === 'waiting' ? 'pin' : 'qr';
    void tick().then(() => {
      if (followed?.search !== search || followed.target !== target) return;
      if (previous === 'waiting' && document.activeElement !== pinHeading) return;
      const element = target === 'pin' ? pinHeading?.parentElement?.querySelector<HTMLInputElement>('.requests input')
        : target === 'waiting' ? pinHeading
        : target === 'allow' ? qrHeading?.parentElement?.querySelector('button') : qrHeading;
      element?.focus({ preventScroll: true });
      element?.scrollIntoView({ block: 'nearest' });
    });
  });

  // The same keys and call as Allow pairing in Settings. Allowing pairing from the code's
  // place also brings the code back when the settings file turned it off.
  async function allow(values: { enable_pairing?: boolean; qr_pairing?: boolean }) {
    allowing = true;
    try {
      await api.config.patch(values);
      await refreshMetadata();
    } catch (error) {
      failed(values.enable_pairing ? 'Turning on pairing failed' : 'Turning on pairing with a QR code failed', error, 'danger');
    } finally {
      allowing = false;
    }
  }
</script>

{#snippet unlock()}
  {#if pairingOff}
    <Button variant="primary" busy={allowing} onclick={() => allow(qrOff ? { enable_pairing: true, qr_pairing: true } : { enable_pairing: true })}>Allow pairing</Button>
  {:else}
    <Button variant="primary" busy={allowing} onclick={() => allow({ qr_pairing: true })}>Show a QR code</Button>
  {/if}
{/snippet}

{#snippet requests()}
  <ul class="requests" aria-label="Waiting for a PIN">
    {#each session.pending as request (pendingKey(request))}
      <PendingRequest {request} {access} onresult={pinResult} />
    {/each}
  </ul>
{/snippet}

{#snippet body()}
  <PairingCinema
    showLead={!bare || !welcome}
    facts={{ welcome: welcome?.name, pending: session.pending.map((request) => request.name), sent, off: pairingOff, qr }}
  >
    {#if clientsError}
      <p class="notice warn" role="status">Couldn't refresh the paired-device list ({clientsError}). Newly paired devices may be missing.</p>
    {/if}

    {#if choosing && (!welcome || asking)}
      <details class="access">
        <summary>Pairing access <strong>{preset?.label}</strong></summary>
        <AccessChoice legend="This device can" recommend value={access} onchange={(next) => { if (next !== 'custom') access = next; }} />
      </details>
    {:else if !welcome && !pairingOff && session.metadata?.paired_devices === 0}
      <p class="muted">The first device gets Everything. Work access requires separate permission in Workstations.</p>
    {/if}

    {#if !pairingOff && !welcome}
      <div class="methods" role="group" aria-label="Pairing method">
        <button type="button" aria-pressed={selected === 'qr'} aria-controls="qr-method" onclick={() => (method = 'qr')}>
          <Icon name="qr" size={17} />Scan QR code
        </button>
        <button type="button" aria-pressed={selected === 'pin'} aria-controls="pin-method" onclick={() => (method = 'pin')}>
          <Icon name="key" size={17} />Use PIN{#if asking && selected !== 'pin'} <span class="count">{session.pending.length}</span>{/if}
        </button>
      </div>
    {/if}

    <div class="ways" class:bare class:complete={Boolean(welcome)} class:off={pairingOff} class:with-pin={selected === 'pin'}>
      {#if welcome}
        <section class="way welcome" aria-labelledby="pair-welcome">
          <div class="device">
            <span class="mark" aria-hidden="true"><Icon name="check" size={28} /></span>
            <div class="who-paired">
              <h3 id="pair-welcome" bind:this={welcomeHeading} tabindex="-1"><bdi>{welcome.name}</bdi></h3>
              <p class="muted">Paired just now · Access: {accessLabel(welcome.perm)}</p>
            </div>
          </div>
          {#if !bare}
            <p class="next">
              {#if !welcome.enabled}
                This device is disabled. Check its settings below.
              {:else if welcome.perm & PERM.LAUNCH_APPS}
                Pick a game on the device to start playing.
              {:else}
                This device can’t start games. Check its access below.
              {/if}
            </p>
          {/if}
          <div class="next-actions">
            {#if !bare}<Button href="/" icon="gamepad">Game streaming on Home</Button>{/if}
            <Button onclick={pairAnother}>Pair another device</Button>
          </div>
        </section>
        {#if asking}{@render requests()}{/if}
      {:else}
        <section class="way qr-way" id="qr-method" aria-labelledby="pair-qr">
          <h3 id="pair-qr" bind:this={qrHeading} tabindex="-1"><Icon name="qr" size={18} />Scan with Nightjar</h3>
          <QrPairing {access} lock={pairingOff || qrOff ? unlock : undefined}
            lockNote={pairingOff ? 'A code shows here once pairing is allowed.' : 'Pairing with a QR code is off.'} />
        </section>
        <section class="way pin" id="pin-method" aria-labelledby="pair-pin">
          <h3 id="pair-pin" bind:this={pinHeading} tabindex="-1"><Icon name="key" size={18} />{pinTitle}</h3>
          {#if asking}
            {@render requests()}
          {:else if pairingOff}
            <p class="waiting muted">Pairing is turned off</p>
          {:else}
            <div class="waiting" aria-live="polite">
              {#if pendingError}
                <strong>Couldn’t check for pairing requests</strong>
                <p>Check that Rubylight is running and try again.</p>
              {:else if result?.outcome === 'declined'}
                <p>Only this request from <bdi>{result.device}</bdi> ended. Paired devices keep their access.</p>
              {:else if result?.outcome === 'ended'}
                <p>If you’re trying to connect <bdi>{result.device}</bdi>, start pairing again on that device to get a new PIN.</p>
              {:else if result}
                <strong>{checked ? 'Still waiting for confirmation' : 'Waiting for confirmation'}</strong>
                <p>If <bdi>{result.device}</bdi> rejected the PIN, start pairing on that device again and enter the new PIN here.</p>
              {:else}
                <strong>{checked ? 'No request yet' : 'Waiting for a request'}</strong>
                <p>Enter the four-digit PIN shown on your device when its request appears here.</p>
              {/if}
              <Button icon="refresh" size="sm" busy={checking} onclick={checkRequests}>Check again</Button>
            </div>
          {/if}
          {#if session.metadata}
            <div class="host-address">
              <Icon name="monitor" size={20} />
              <span class="who"><bdi>{session.metadata.host_name}</bdi><span class="num">{session.metadata.pc_address}</span></span>
              <span class="copy"><CopyButton value={session.metadata.pc_address} label="Copy address" what="the address" /></span>
            </div>
            {#if others.length}<details class="addresses"><summary>Other addresses</summary><p class="num">{others.join(', ')}</p></details>{/if}
          {:else}
            <p class="muted">Loading this PC's address…</p>
          {/if}
        </section>
      {/if}
    </div>

    {#if bare}<p class="visually-hidden" role="status">{welcome ? `${welcome.name} is paired.` : ''}</p>{/if}
    {#if !pairingOff && !welcome}
      <details class="alternatives">
        <summary>Other ways to pair</summary>
        <p>Want to enter a code on your device instead? Create a one-time PIN for Nightjar or Artemis.</p>
        <OtpPairing {access} />
      </details>
    {/if}
  </PairingCinema>
{/snippet}

<div class="pairing">
  {#if bare}
    {@render body()}
  {:else}
    <Panel {title}>{@render body()}</Panel>
  {/if}
</div>

<style>
  .pairing { container-type: inline-size; min-width: 0; }
  .methods { display: none; }
  .access { border-bottom: 1px solid var(--line); }
  .access summary {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: var(--space-2);
    font-size: var(--text-sm);
    color: var(--ink-2);
  }
  .access summary strong { color: var(--accent-text); }
  .access summary:hover strong { text-decoration: underline; }
  .access[open] { padding-block-end: var(--space-4); }
  .access[open] summary { margin-block-end: var(--space-2); }
  .ways {
    display: grid;
    grid-template-columns: repeat(2, minmax(0, 1fr));
    gap: var(--space-5);
    padding-block: var(--space-2);
  }
  .way {
    animation: console-fade var(--duration-base) var(--ease-enter);
    display: grid;
    align-content: start;
    gap: var(--space-3);
    min-width: 0;
  }
  .way h3 {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    font-size: var(--text-md);
    font-weight: var(--weight-semibold);
    overflow-wrap: anywhere;
    scroll-margin-top: var(--space-5);
  }
  .way h3 :global(svg) { color: var(--accent-text); }
  .ways.complete { grid-template-columns: minmax(0, 1fr); }
  .bare { border-top: 1px solid var(--line); padding-block-start: var(--space-5); }
  .access ~ .bare { border-top: 0; padding-block-start: var(--space-2); }
  .bare .way { gap: var(--space-4); }
  .bare .way > h3 { font-size: var(--text-lg); letter-spacing: var(--tracking-tight); }
  .qr-way { justify-items: center; }
  .qr-way :global(.qr) { justify-content: center; }
  .qr-way :global(.details) { text-align: center; }
  .qr-way :global(.actions) { justify-content: center; }
  .bare .qr-way :global(.frame) {
    border: 0;
    outline: var(--space-1) solid var(--media-panel);
    margin-block: var(--space-1);
    border-radius: var(--radius-xl);
    padding: var(--space-4);
    box-shadow: var(--shadow-raised);
  }
  .welcome {
    display: flex;
    align-items: center;
    justify-content: space-between;
    flex-wrap: wrap;
    gap: var(--space-3);
    animation: welcome var(--duration-slow) var(--ease-enter);
  }
  .welcome h3 { font-family: var(--font-display); font-size: var(--text-lg); letter-spacing: var(--tracking-tight); }
  .device { display: flex; align-items: center; gap: var(--space-4); min-width: 0; }
  .who-paired { display: grid; gap: var(--space-1); min-width: 0; overflow-wrap: anywhere; }
  .next { color: var(--ink-2); font-size: var(--text-sm); }
  .next-actions { display: flex; align-items: center; gap: var(--space-2); flex-wrap: wrap; }
  .mark { display: grid; flex: none; place-items: center; width: 52px; height: 52px; border-radius: 50%; background: var(--ok); color: var(--panel); animation: mark var(--duration-slow) var(--ease-spring) backwards; }
  @keyframes mark { from { transform: scale(0.6); opacity: 0; } }
  @keyframes welcome { from { opacity: 0; transform: scale(0.97); } }
  .host-address { display: flex; align-items: center; gap: var(--space-3); min-width: 0; }
  .host-address > :global(svg) { flex: none; }
  .who { display: flex; flex-wrap: wrap; align-items: baseline; gap: 0 var(--space-3); flex: 1; min-width: 0; overflow-wrap: anywhere; }
  .host-address bdi { font-weight: var(--weight-medium); }
  .host-address .num { color: var(--ink-2); font-size: var(--text-sm); }
  .copy { display: inline-flex; flex: none; align-items: center; }
  .requests { display: grid; gap: var(--space-3); list-style: none; padding: 0; margin: 0; }
  .waiting {
    display: grid;
    gap: var(--space-2);
    justify-items: start;
    padding-block: var(--space-3);
    font-size: var(--text-sm);
    overflow-wrap: anywhere;
  }
  .waiting p { color: var(--ink-2); max-width: 54ch; }
  .waiting > :global(.button) { margin-top: var(--space-1); }
  .host-address { border-top: 1px solid var(--line); padding-block-start: var(--space-2); }
  .alternatives { border-top: 1px solid var(--line); padding-block-start: var(--space-2); font-size: var(--text-sm); }
  .alternatives > p { margin: var(--space-3) 0; font-size: var(--text-sm); }
  .addresses { font-size: var(--text-sm); }
  @container (min-width: 761px) {
    .pin { border-inline-start: 1px solid var(--line); padding-inline-start: var(--space-5); }
    .qr-way { justify-items: start; }
    .qr-way :global(.qr) { justify-self: stretch; }
  }
  @container (max-width: 760px) {
    .ways { grid-template-columns: minmax(0, 1fr); }
    .methods {
      display: grid;
      grid-template-columns: 1fr 1fr;
      background: var(--sunken);
      border: 1px solid var(--line);
      padding: var(--space-1);
      border-radius: var(--radius);
    }
    .methods button {
      transition: background-color var(--duration-fast), color var(--duration-fast), border-color var(--duration-fast);
      background: transparent;
      cursor: pointer;
      display: flex;
      align-items: center;
      justify-content: center;
      gap: var(--space-2);
      min-height: var(--control-height);
      padding: var(--space-1);
      border-radius: var(--radius-sm);
      font-size: var(--text-sm);
      color: var(--ink-2);
      font-weight: var(--weight-medium);
      border: 1px solid transparent;
    }
    .methods button[aria-pressed=true] {
      background: var(--panel);
      border-color: var(--line-strong);
      color: var(--accent-text);
      font-weight: var(--weight-semibold);
    }
    .methods button:hover { color: var(--accent-text); }
    .count {
      padding-inline: var(--space-1-5);
      color: var(--accent-ink);
      background: var(--accent);
      border-radius: var(--radius-pill);
      font-size: var(--text-xs);
    }
    .methods ~ .bare { border-top: 0; padding-block-start: 0; }
    .ways.with-pin .qr-way, .ways:not(.with-pin):not(.off) .pin { display: none; }
    .next-actions { width: 100%; }
  }
  @container (max-width: 350px) {
    .methods button :global(svg) { display: none; }
  }
  @media (prefers-reduced-motion: reduce) {
    .mark, .welcome { animation: none; }
  }
</style>
