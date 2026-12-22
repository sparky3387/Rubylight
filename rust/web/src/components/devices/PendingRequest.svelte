<script lang="ts">
  import Badge from '../Badge.svelte';
  import PairingActions, { type Decision } from './PairingActions.svelte';
  import type { PairingAccess, PendingPairing } from '../../lib/api';
  import { duration, pairingSource } from '../../lib/format';

  let { request, access, onresult }: {
    request: PendingPairing;
    access?: PairingAccess;
    onresult?: (target: PendingPairing, result: Decision) => void;
  } = $props();
</script>

<li class="request">
  <div class="who">
    <!-- The address first and apart: the name is the device's to choose, and could name one. -->
    {#if request.address}<span class="from">Pairing request from {pairingSource(request.address)}</span>{/if}
    <span class="title">
      <bdi class="name">{request.name}</bdi>
      {#if request.webrtc}<Badge>WebRTC</Badge>{/if}
    </span>
    <span class="muted age">Requested {duration(request.age_seconds)} ago</span>
    {#if request.internet}<span class="muted">From the internet: enter its PIN only if you expect this device.</span>{/if}
    {#if request.webrtc}<span class="muted">Browser requests use their own default permissions.</span>{/if}
  </div>
  <PairingActions {request} {access} {onresult} />
</li>

<style>
  .request {
    list-style: none;
    min-width: 0;
    overflow-wrap: anywhere;
    display: flex;
    align-items: center;
    gap: var(--space-2) var(--space-3);
    flex-wrap: wrap;
    padding: var(--space-4);
    border: 1px solid var(--accent-line);
    border-radius: var(--radius-lg);
    background: var(--accent-soft);
    animation: arrive var(--duration-slow) var(--ease-enter);
  }
  /* A device arrives: its request slides into place once. */
  @keyframes arrive {
    from {
      opacity: 0;
      transform: translateY(6px);
    }
  }
  .who {
    display: grid;
    flex: 1 1 160px;
    min-width: 0;
  }
  .title {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-2);
  }
  .from {
    font-weight: var(--weight-semibold);
  }
  .name {
    font-weight: var(--weight-semibold);
    overflow-wrap: anywhere;
  }
  .age {
    font-size: var(--text-xs);
  }
  .request :global(.entry) {
    flex: 1 1 22rem;
    max-width: 100%;
  }
</style>
