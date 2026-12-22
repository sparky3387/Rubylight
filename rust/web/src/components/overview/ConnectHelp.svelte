<script lang="ts">
  import Button from '../Button.svelte';
  import CopyButton from '../CopyButton.svelte';
  import type { Metadata } from '../../lib/api';

  let { metadata }: { metadata: Metadata | null } = $props();

  const others = $derived(metadata ? (metadata.pc_addresses ?? []).filter((address) => address !== metadata.pc_address) : []);
</script>

<div class="idle">
  <ol>
    <li>
      <span class="step num" aria-hidden="true">1</span>
      <span>Open Nightjar, Moonlight or Artemis on your device{#if metadata}{' '}and select <strong>{metadata.host_name}</strong>{/if}.</span>
    </li>
    <li>
      <span class="step num" aria-hidden="true">2</span>
      <span>
        {#if metadata?.pc_address}
          If this PC isn’t listed, add it by address.
          <span class="address"><code>{metadata.pc_address}</code><CopyButton value={metadata.pc_address} label="Copy address" what="the address" /></span>
          {#if others.length}
            <span class="others">
              Other addresses
              {#each others as address, index}{index ? ', ' : ''}<code>{address}</code>{/each}
            </span>
          {/if}
        {:else}
          Rubylight couldn’t read this PC’s address. Check the network connection and retry.
        {/if}
      </span>
    </li>
    <li>
      <span class="step num" aria-hidden="true">3</span>
      <span>
        {#if metadata?.paired_devices}
          Choose a game on a paired device with Play games access. A new device needs to pair first.
        {:else}
          If the app shows a PIN, enter it on this PC. Choose a game on your device once it pairs.
        {/if}
      </span>
    </li>
  </ol>
  <div>
    <Button href="/devices" icon="devices" size="sm">Open Devices</Button>
    <Button href="/troubleshoot" variant="ghost" icon="help" size="sm">Troubleshoot</Button>
  </div>
</div>

<style>
  .idle {
    display: grid;
    gap: var(--space-3);
    font-size: var(--text-sm);
  }
  ol {
    display: grid;
    gap: var(--space-2);
    margin: 0;
    padding: 0;
    list-style: none;
    color: var(--ink-2);
  }
  li {
    display: flex;
    gap: var(--space-3);
    align-items: flex-start;
  }
  li > span:last-child {
    min-width: 0;
    padding-top: 1px;
  }
  .step {
    flex: none;
    display: grid;
    place-items: center;
    width: 22px;
    height: 22px;
    border: 1px solid var(--line-strong);
    border-radius: 50%;
    font-size: var(--text-xs);
    color: var(--ink-2);
  }
  strong {
    font-weight: var(--weight-semibold);
    color: var(--ink);
  }
  code {
    color: var(--ink);
    overflow-wrap: anywhere;
  }
  .address {
    display: inline-flex;
    align-items: center;
    gap: 2px;
    vertical-align: middle;
  }
  .address code {
    padding: 1px var(--space-1-5);
    border: 1px solid var(--line);
    border-radius: var(--radius);
    background: var(--sunken);
  }
  .others {
    display: block;
    margin-top: 2px;
    font-size: var(--text-xs);
    color: var(--muted);
  }
</style>
