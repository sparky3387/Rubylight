<script lang="ts">
  import { onMount } from 'svelte';
  import Badge from '../Badge.svelte';
  import Button from '../Button.svelte';
  import Panel from '../Panel.svelte';
  import LoadState from '../LoadState.svelte';
  import Toggle from '../Toggle.svelte';
  import { api, type CrashStatus } from '../../lib/api';
  import { failed } from '../../lib/feedback.svelte';
  import { bytes, duration } from '../../lib/format';
  import { localTime, reason } from './util';

  let crash = $state<CrashStatus | null>(null);
  let loadError = $state('');
  let busy = $state(false);
  let includeDump = $state(false);

  function age(seconds: number) {
    if (seconds < 86400) return `${duration(seconds)} ago`;
    const days = Math.floor(seconds / 86400);
    return `${days} ${days === 1 ? 'day' : 'days'} ago`;
  }
  async function load() {
    try {
      crash = await api.health.crash();
      loadError = '';
    } catch (error) {
      loadError = reason(error);
    }
  }

  async function dismiss() {
    if (!crash?.available) return;
    busy = true;
    try {
      await api.health.dismissCrash(crash.filename, crash.captured_at);
      await load();
    } catch (error) {
      failed('Dismissing the crash report failed', error);
    } finally {
      busy = false;
    }
  }

  onMount(load);
</script>

<!-- Troubleshoot's crash reports. The support bundle carries the latest one; Help offers it too. -->
<Panel title="Crash reports" level={3}>
  {#snippet actions()}
    {#if crash?.available && !crash.dismissed}<Badge tone="warn">New crash report</Badge>{/if}
  {/snippet}
  <div class="stack">
    {#if crash && loadError}
      <LoadState error={loadError} what="crash reports" stale onretry={load} />
    {/if}
    {#if !crash}
      <LoadState error={loadError} what="crash reports" onretry={load} />
    {:else if crash.available && !crash.dismissed}
      <dl class="facts">
        <dt>File</dt>
        <dd class="mono">{crash.filename}</dd>
        <dt>Process</dt>
        <dd>{crash.process}</dd>
        <dt>Captured</dt>
        <dd>{localTime(crash.captured_at)} <span class="muted">({age(crash.age_seconds)})</span></dd>
        <dt>Size</dt>
        <dd class="num">{bytes(crash.size_bytes)}</dd>
      </dl>
    {:else if crash.available}
      <p class="muted note">No new crash reports. You dismissed the last one, from {localTime(crash.captured_at)}.</p>
    {:else}
      <p class="muted note">No crash reports from the last 7 days.</p>
    {/if}
    {#if crash?.available}
      <Toggle
        label="Include the crash memory dump"
        hint="A memory dump can hold anything Rubylight had in memory, such as names, addresses and passwords. Include it only when asked, and share it privately."
        bind:checked={includeDump}
      />
    {/if}
    <div class="row">
      <Button href={includeDump && crash?.available ? api.logs.supportBundleWithDumpUrl : api.logs.supportBundleUrl} icon="download">Download support bundle</Button>
      {#if crash?.available && !crash.dismissed}<Button {busy} onclick={dismiss}>Dismiss crash report</Button>{/if}
      <Button href="/logs" variant="ghost" icon="logs">Open logs</Button>
    </div>
  </div>
</Panel>

<style>
  .note {
    font-size: var(--text-sm);
  }
</style>
