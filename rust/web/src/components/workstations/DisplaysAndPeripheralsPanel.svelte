<script lang="ts">
  import Badge from '../Badge.svelte';
  import Button from '../Button.svelte';
  import Dialog from '../Dialog.svelte';
  import WorkSection from './WorkSection.svelte';
  import {
    PERIPHERAL_CLASS_LABELS,
    type WorkstationDisplay,
    type WorkstationPeripheral,
  } from '../../lib/workstations';

  let {
    displays = [],
    peripherals = [],
    generation = null,
    disabled = false,
    busyKey = '',
    ondetach,
    onrevoke,
  }: {
    displays?: WorkstationDisplay[];
    peripherals?: WorkstationPeripheral[];
    generation?: number | null;
    disabled?: boolean;
    busyKey?: string;
    ondetach: (item: WorkstationPeripheral) => Promise<void> | void;
    onrevoke: (item: WorkstationPeripheral) => Promise<void> | void;
  } = $props();

  let pendingRevoke = $state<WorkstationPeripheral | null>(null);
  const canAct = $derived(generation !== null && !disabled && busyKey === '');

  const summaryMeta = $derived.by(() => {
    const parts: string[] = [];
    parts.push(`${displays.length} ${displays.length === 1 ? 'display' : 'displays'}`);
    parts.push(`${peripherals.length} ${peripherals.length === 1 ? 'peripheral' : 'peripherals'}`);
    return parts.join(' · ');
  });

  function orientationLabel(orientation?: WorkstationDisplay['orientation']): string {
    switch (orientation) {
      case 'portrait':
        return 'Portrait';
      case 'landscape_flipped':
        return 'Landscape (flipped)';
      case 'portrait_flipped':
        return 'Portrait (flipped)';
      case 'landscape':
        return 'Landscape';
      default:
        return '';
    }
  }

  async function confirmRevoke() {
    const target = pendingRevoke;
    if (!target) return;
    pendingRevoke = null;
    await onrevoke(target);
  }
</script>

<WorkSection title="Displays and peripherals" meta={summaryMeta}>
  <div class="sections">
    <div class="block">
      <h3>Workstation display layout</h3>
      {#if displays.length === 0}
        <p class="empty">No workstation displays are currently active.</p>
      {:else}
        <ul class="display-list">
          {#each displays as display (display.id)}
            <li class="display-item">
              <div class="display-head">
                <strong>{display.label}</strong>
                <div class="tags">
                  {#if display.primary}<Badge tone="accent">Primary</Badge>{/if}
                  {#if display.virtual}<Badge tone="neutral">Virtual</Badge>{/if}
                </div>
              </div>
              <p class="display-meta num">
                {display.width} × {display.height}
                {#if display.refresh_hz} · {Math.round(display.refresh_hz)} Hz{/if}
                {#if display.scale_percent} · {Math.round(display.scale_percent)}% scale{/if}
                {#if display.orientation} · {orientationLabel(display.orientation)}{/if}
              </p>
            </li>
          {/each}
        </ul>
      {/if}
    </div>

    <div class="block">
      <h3>Attached workstation peripherals</h3>
      <p class="intro">
        Peripherals are scoped strictly to the workstation session. Detach ends the live attachment; Revoke also removes the device’s saved permission for that class.
      </p>
      {#if peripherals.length === 0}
        <p class="empty">No audio, camera, printer, USB, drawing tablet or security key peripherals are currently attached.</p>
      {:else}
        <ul class="peripheral-list">
          {#each peripherals as item (item.id)}
            <li class="peripheral-item">
              <div class="peripheral-info">
                <div class="peripheral-head">
                  <strong>{item.label}</strong>
                  <Badge tone="neutral">{PERIPHERAL_CLASS_LABELS[item.kind]}</Badge>
                  {#if item.active}
                    <Badge tone="warn">
                      {item.kind === 'microphone' || item.kind === 'webcam' ? 'Recording / live' : 'Active'}
                    </Badge>
                  {/if}
                </div>
                <p class="peripheral-meta">
                  {#if item.device_name}
                    From <bdi>{item.device_name}</bdi>
                  {:else}
                    Attached to active controller
                  {/if}
                  {#if item.direction} · {item.direction}{/if}
                </p>
              </div>
              <div class="peripheral-actions">
                <Button
                  size="sm"
                  variant="secondary"
                  disabled={!canAct}
                  busy={busyKey === `detach:${item.id}`}
                  onclick={() => void ondetach(item)}
                >
                  Detach
                </Button>
                <Button
                  size="sm"
                  variant="danger"
                  disabled={!canAct}
                  busy={busyKey === `revoke:${item.id}`}
                  onclick={() => (pendingRevoke = item)}
                >
                  Revoke class
                </Button>
              </div>
            </li>
          {/each}
        </ul>
      {/if}
    </div>
  </div>
</WorkSection>

<Dialog
  open={pendingRevoke !== null}
  title={pendingRevoke ? `Revoke ${PERIPHERAL_CLASS_LABELS[pendingRevoke.kind]} access?` : ''}
  description="Immediately detaches this peripheral class from the workstation and removes the saved permission so it cannot reattach without re-granting."
  dismissible={busyKey === ''}
  onclose={() => { if (busyKey === '') pendingRevoke = null; }}
>
  {#if pendingRevoke}
    <p class="dialog-note">
      Target: <strong>{pendingRevoke.label}</strong>
      {#if pendingRevoke.device_name} ({pendingRevoke.device_name}){/if}
    </p>
  {/if}
  {#snippet actions()}
    <Button variant="secondary" disabled={busyKey !== ''} onclick={() => (pendingRevoke = null)}>Cancel</Button>
    <Button variant="danger" busy={pendingRevoke !== null && busyKey === `revoke:${pendingRevoke.id}`} onclick={() => void confirmRevoke()}>
      Detach and revoke
    </Button>
  {/snippet}
</Dialog>

<style>
  .sections {
    display: grid;
    gap: var(--space-5);
  }
  .block {
    display: grid;
    gap: var(--space-2);
    min-width: 0;
  }
  h3 {
    font-size: var(--text-sm);
    font-weight: var(--weight-semibold);
    color: var(--ink);
  }
  .intro,
  .empty {
    font-size: var(--text-sm);
    color: var(--muted);
    max-width: 70ch;
  }
  .display-list,
  .peripheral-list {
    list-style: none;
    margin: 0;
    padding: 0;
    display: grid;
    gap: var(--space-2);
  }
  .display-list {
    grid-template-columns: repeat(auto-fit, minmax(min(220px, 100%), 1fr));
  }
  .display-item,
  .peripheral-item {
    padding: var(--space-3);
    border: 1px solid var(--line);
    border-radius: var(--radius);
    background: var(--panel);
    min-width: 0;
  }
  .display-item {
    display: grid;
    gap: var(--space-1);
  }
  .display-head,
  .peripheral-head {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-2);
  }
  .tags {
    display: flex;
    flex-wrap: wrap;
    gap: var(--space-1);
  }
  .display-meta,
  .peripheral-meta {
    font-size: var(--text-xs);
    color: var(--muted);
  }
  .peripheral-item {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-3);
  }
  .peripheral-info {
    display: grid;
    gap: var(--space-1);
    min-width: 0;
  }
  .peripheral-actions {
    display: flex;
    flex-wrap: wrap;
    gap: var(--space-2);
  }
  .dialog-note {
    font-size: var(--text-sm);
    color: var(--ink-2);
  }
</style>
