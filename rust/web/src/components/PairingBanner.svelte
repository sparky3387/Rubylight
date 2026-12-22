<script lang="ts">
  import type { PendingPairing } from '../lib/api';
  import { pairingSource } from '../lib/format';
  import { link } from '../lib/router.svelte';
  import { pendingKey } from '../lib/session.svelte';
  import PairingActions from './devices/PairingActions.svelte';
  import Icon from './Icon.svelte';

  let { requests }: { requests: PendingPairing[] } = $props();

  const first = $derived(requests[0]);
</script>

{#if first}
  <div class="banner">
    <Icon name="link" />
    <div class="text">
      <!-- The address first and apart: the name is the device's to choose, and could name one. -->
      {#if first.address}<span class="from">Pairing request from {pairingSource(first.address)}</span>{/if}
      <strong class="name">{first.name} wants to pair{first.internet ? ' from the internet' : ''}.</strong>
      <span class="muted">{first.internet
          ? 'Enter its PIN only if you expect this device.'
          : 'Enter the four-digit PIN shown on that device.'}{requests.length > 1
          ? ` ${requests.length - 1} more waiting.`
          : ''}</span>
    </div>
    {#key pendingKey(first)}
      <PairingActions request={first} compact />
    {/key}
    <a class="review" href="/devices?pair=pin" use:link>
      {requests.length > 1 ? 'View all in Devices' : 'Review in Devices'} <Icon name="chevron" size={14} />
    </a>
  </div>
{/if}

<style>
  .banner {
    display: grid;
    grid-template-columns: auto minmax(0, 1fr) minmax(0, 19rem) auto;
    align-items: center;
    gap: var(--space-3);
    padding: var(--space-3) var(--space-4);
    border-radius: var(--radius-lg);
    background: var(--accent-soft);
    border: 1px solid var(--accent);
    overflow-wrap: anywhere;
  }
  .text {
    display: grid;
    min-width: 0;
    font-size: var(--text-sm);
  }
  .from {
    font-weight: var(--weight-semibold);
  }
  .name {
    unicode-bidi: isolate;
  }
  .review {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    color: var(--accent-text);
    font-weight: var(--weight-semibold);
    font-size: var(--text-sm);
    min-height: var(--control-height);
  }
  .review:hover { text-decoration: underline; }
  @media (max-width: 1080px) {
    .banner { grid-template-columns: auto minmax(0, 1fr) auto; }
    .text { grid-column: 2 / -1; }
    .banner :global(.entry) { grid-column: 2; }
    .review { grid-column: 3; }
  }
  @media (max-width: 600px) {
    .banner { grid-template-columns: auto minmax(0, 1fr); gap: var(--space-2); }
    .banner :global(.entry), .review { grid-column: 1 / -1; }
    .review { justify-self: start; }
  }
</style>
