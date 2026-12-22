<script lang="ts">
  // The pairing QR code: a one-time PIN and passphrase that work once for three minutes, with
  // this PC's certificate fingerprint. It is asked for only while it can be seen. The host
  // shows the live code again while it has a minute left, so two tabs show the same code,
  // and it has its own slot: a one-time PIN made for Artemis never replaces it.
  import { onDestroy, onMount, untrack, type Snippet } from 'svelte';
  import Button from '../Button.svelte';
  import CopyButton from '../CopyButton.svelte';
  import { api, type PairingAccess, type PairingCode } from '../../lib/api';
  import { SAMPLE_QR } from './sample-qr';

  let {
    access,
    lock,
    lockNote = '',
  }: {
    access?: PairingAccess;
    /** Pairing can't happen yet: a sample code shows behind this (the one-click way to allow it), and no code is made. */
    lock?: Snippet;
    /** Why, beside the code. */
    lockNote?: string;
  } = $props();

  /** Seconds a code lasts: the time line under it is full at this. */
  const LIFETIME = 180;
  const uid = $props.id();
  let root = $state<HTMLElement>();
  let inView = $state(false);
  let pageShown = $state(true);
  let codes = $state<PairingCode[]>([]);
  let chosen = $state('');
  let expires = $state(0);
  let now = $state(Date.now());
  let busy = $state(false);
  let error = $state('');

  const code = $derived(codes.find(c => c.address === chosen) ?? codes[0]);
  const left = $derived(code ? Math.max(0, Math.ceil((expires - now) / 1000)) : 0);
  const expired = $derived(Boolean(code) && left === 0);
  const countdown = $derived(`${Math.floor(left / 60)}:${String(left % 60).padStart(2, '0')}`);
  // The host renders the code; showing it as an image keeps its markup inert.
  const image = $derived(code ? `data:image/svg+xml;charset=utf-8,${encodeURIComponent(code.svg)}` : '');

  $effect(() => {
    if (!code || expired) return;
    const timer = setInterval(() => (now = Date.now()), 1000);
    return () => clearInterval(timer);
  });

  // A choice made while a request is out is sent once it returns.
  let alive = true;
  let again = false;
  onDestroy(() => {
    alive = false;
    again = false;
  });
  async function create() {
    if (!alive) return;
    if (busy) {
      again = true;
      return;
    }
    busy = true;
    error = '';
    try {
      const result = await api.clients.pairingQr(chosen, access);
      if (!alive) return;
      now = Date.now();
      codes = result.codes;
      chosen = result.codes[0]?.address ?? '';
      expires = now + result.expires_in_seconds * 1000;
    } catch (failure) {
      if (!alive) return;
      error = failure instanceof Error ? failure.message : String(failure);
    } finally {
      if (alive) busy = false;
    }
    if (alive && again) {
      again = false;
      await create();
    }
  }
  onMount(() => {
    if (typeof IntersectionObserver === 'undefined') {
      inView = true;
      return;
    }
    const observer = new IntersectionObserver((entries) => (inView = entries.some((entry) => entry.isIntersecting)));
    if (root) observer.observe(root);
    const page = () => (pageShown = document.visibilityState === 'visible');
    page();
    document.addEventListener('visibilitychange', page);
    return () => {
      observer.disconnect();
      document.removeEventListener('visibilitychange', page);
    };
  });
  // On sight, and when the access choice changes while in sight. An expired code waits for
  // Show a new code, so a code left open in a tab is not renewed for nobody.
  $effect(() => {
    if (!inView || !pageShown || lock) return;
    void access;
    untrack(() => {
      if (!expired) void create();
    });
  });
</script>

<div class="qr" bind:this={root}>
  <div class="frame" class:expired={expired && !lock} class:locked={Boolean(lock)} aria-busy={busy && !code}>
    {#if lock}
      <svg class="sample" viewBox={SAMPLE_QR.box} width="200" height="200" shape-rendering="crispEdges" aria-hidden="true"><path d={SAMPLE_QR.path} /></svg>
      <div class="again">{@render lock()}</div>
    {:else if code}
      <img src={image} alt="Pairing QR code for {code.address}" width="200" height="200" />
    {:else}
      <span class="blank" aria-hidden="true"></span>
    {/if}
    {#if expired && !lock}
      <div class="again"><Button variant="primary" size="sm" {busy} onclick={create}>Show a new code</Button></div>
    {/if}
  </div>
  <div class="details" aria-live="polite">
    {#if lock}
      <p class="muted">{lockNote}</p>
    {:else if error}
      <p class="error" role="alert">The QR code could not be made: {error}</p>
      <div><Button size="sm" {busy} onclick={create}>Try again</Button></div>
    {:else if !code}
      <p class="muted">Making a code…</p>
    {:else if expired}
      <p><strong>This code expired.</strong> Codes last three minutes and work once.</p>
    {:else}
      <!-- The code's time runs out under its countdown; the words say the same. -->
      <div class="expiry">
        <p class="muted" aria-live="off">Works once, for <span class="num">{countdown}</span>.</p>
        <span class="time" aria-hidden="true"><span style:inline-size="{Math.min(100, (left / LIFETIME) * 100)}%"></span></span>
      </div>
      <div class="actions">
        <CopyButton value={code.uri} label="Copy pairing link" what="the pairing link" showLabel />
        <Button size="sm" href={code.uri}>Open in Nightjar</Button>
      </div>
    {/if}
    {#if codes.length > 1 && !lock}
      <label for="{uid}-address">Address your device reaches</label>
      <select id="{uid}-address" class="select" bind:value={chosen}>
        {#each codes as option (option.address)}<option value={option.address}>{option.address}</option>{/each}
      </select>
    {/if}
  </div>
</div>

<style>
  .qr {
    display: flex;
    flex-wrap: wrap;
    gap: var(--space-4) var(--space-5);
    align-items: center;
  }
  /* The code on its own paper in both themes, with a quiet zone a camera needs around it. */
  .frame {
    position: relative;
    flex: none;
    width: 232px;
    height: 232px;
    padding: calc(var(--space-4) - 1px);
    border: 1px solid var(--line-strong);
    border-radius: var(--radius-lg);
    background: var(--qr-paper);
    box-shadow: var(--shadow-raised);
  }
  .expiry {
    display: grid;
    gap: var(--space-2);
    inline-size: min(100%, 240px);
  }
  .time {
    display: block;
    inline-size: 100%;
    height: 6px;
    overflow: hidden;
    border: 1px solid var(--line);
    border-radius: var(--radius-pill);
    background: var(--sunken);
  }
  .time span {
    display: block;
    height: 100%;
    border-radius: var(--radius-pill);
    background: var(--accent);
    transition: inline-size var(--duration-slow) linear;
  }
  /* No code is made while pairing is off: its place is a quiet outline, never white paper in the dark theme. */
  .frame.locked {
    border-style: dashed;
    background: var(--sunken);
    box-shadow: none;
  }
  .sample {
    color: var(--muted);
    fill: currentColor;
    opacity: 0.22;
  }
  img,
  .sample,
  .blank {
    display: block;
    width: 200px;
    height: 200px;
    image-rendering: pixelated;
  }
  .blank {
    border-radius: var(--radius-sm);
    background: var(--skeleton);
  }
  .expired img {
    opacity: 0.12;
  }
  .frame:not(.expired) img {
    animation: appear var(--duration-slow) var(--ease-enter);
  }
  @keyframes appear {
    from { opacity: 0; }
  }
  .again {
    position: absolute;
    inset: 0;
    display: grid;
    place-items: center;
  }
  .details {
    display: grid;
    gap: var(--space-2);
    flex: 1 1 180px;
    font-size: var(--text-sm);
  }
  .actions {
    display: flex;
    flex-wrap: wrap;
    gap: var(--space-2);
    align-items: center;
  }
  .actions :global(.copy.labelled) {
    border-color: var(--line-strong);
    background: var(--panel);
    color: var(--ink);
    font-weight: var(--weight-medium);
    padding-inline: var(--space-3);
  }
  .actions :global(.copy.labelled:hover) {
    background: var(--sunken);
    border-color: var(--line-strong);
  }
  .error {
    color: var(--danger);
  }
  @media (prefers-reduced-motion: reduce) {
    .frame:not(.expired) img { animation: none; }
    .time span { transition: none; }
  }
</style>
