<script module lang="ts">
  import type { PrivacyCurtainMode, PrivacyCurtainStatus } from '../../lib/api';

  export function confirmedMode(status: PrivacyCurtainStatus | null): PrivacyCurtainMode | null {
    if (!status) return null;
    if (status.mode === 'off') return status.active ? null : 'off';
    return status.active && status.monitors_covered > 0 ? status.mode : null;
  }
</script>

<script lang="ts">
  /**
   * Live physical monitor privacy curtain quick-toggle pill for the command stage.
   * Opaque console tokens only (zero backdrop-filter / blur) and >= 44 px hit targets.
   */
  import { api } from '../../lib/api';
  import { failed, notify } from '../../lib/feedback.svelte';

  const MODES: readonly { id: PrivacyCurtainMode; label: string }[] = [
    { id: 'off', label: 'Off' },
    { id: 'blank', label: 'Blank' },
    { id: 'poster', label: 'Poster' },
  ];

  let {
    curtain = null,
    onchange,
  }: {
    curtain?: PrivacyCurtainStatus | null;
    onchange?: () => void;
  } = $props();

  let busy = $state<PrivacyCurtainMode | 'dismiss' | null>(null);
  let override = $state<PrivacyCurtainStatus | null>(null);

  $effect(() => {
    // Clear optimistic state whenever the host poll delivers a fresh snapshot.
    void curtain;
    override = null;
  });

  const shown = $derived(override ?? curtain);
  const selected = $derived(confirmedMode(shown));
  const visible = $derived(Boolean(shown && (shown.can_toggle || shown.active)));

  async function setMode(mode: PrivacyCurtainMode) {
    if (!shown?.can_toggle || busy !== null || selected === mode) return;
    busy = mode;
    try {
      const next = await api.privacyCurtain.setMode(mode);
      override = next;
      if (mode !== 'off' && confirmedMode(next) !== mode) {
        notify('Privacy curtain failed. Coverage was not confirmed. Check the physical displays and try again.', 'danger');
      }
      onchange?.();
    } catch (error) {
      failed('Changing the privacy curtain failed', error);
    } finally {
      busy = null;
    }
  }

  async function dismiss() {
    if (!shown || busy !== null) return;
    busy = 'dismiss';
    try {
      const next = await api.privacyCurtain.dismiss();
      override = next;
      notify('Privacy curtain dismissed.', 'ok');
      onchange?.();
    } catch (error) {
      failed('Dismissing the privacy curtain failed', error);
    } finally {
      busy = null;
    }
  }
</script>

{#if visible && shown}
  <div class="curtain-bar" role="group" aria-label="Privacy curtain">
    <span class="curtain-title">
      <span class="curtain-label">Privacy curtain</span>
      {#if shown.active && shown.monitors_covered > 0}
        <span class="curtain-meta">
          {shown.monitors_covered} {shown.monitors_covered === 1 ? 'display' : 'displays'}
        </span>
      {:else if shown.emergency_dismissed}
        <span class="curtain-meta">Dismissed</span>
      {/if}
    </span>
    <div class="curtain-pills">
      {#each MODES as item (item.id)}
        <button
          type="button"
          class="curtain-pill"
          class:active={selected === item.id}
          aria-pressed={selected === item.id}
          disabled={busy !== null || !shown.can_toggle}
          onclick={() => void setMode(item.id)}
        >
          {item.label}
        </button>
      {/each}
      {#if shown.active}
        <button
          type="button"
          class="curtain-pill dismiss"
          disabled={busy !== null}
          onclick={() => void dismiss()}
        >
          Dismiss
        </button>
      {/if}
    </div>
  </div>
{/if}

<style>
  .curtain-bar {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2) var(--space-3);
    margin-top: var(--space-3);
    padding: var(--space-2) var(--space-3);
    border: 1px solid var(--line);
    border-radius: var(--radius);
    background: var(--sunken);
  }
  .curtain-title {
    display: inline-flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-2);
    min-width: 0;
  }
  .curtain-label {
    color: var(--ink-2);
    font-size: var(--text-xs);
    font-weight: var(--weight-semibold);
    letter-spacing: var(--tracking-tight);
  }
  .curtain-meta {
    color: var(--muted);
    font-size: var(--text-xs);
    font-variant-numeric: tabular-nums;
  }
  .curtain-pills {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-1-5);
  }
  .curtain-pill {
    min-height: var(--control-height);
    min-width: var(--control-height);
    padding: var(--space-1) var(--space-3);
    border: 1px solid var(--line);
    border-radius: var(--radius-pill);
    background: var(--panel);
    color: var(--ink-2);
    font: inherit;
    font-size: var(--text-xs);
    font-weight: var(--weight-semibold);
    cursor: pointer;
    transition:
      background-color var(--duration-fast) var(--ease-standard),
      border-color var(--duration-fast) var(--ease-standard),
      color var(--duration-fast) var(--ease-standard);
  }
  .curtain-pill:hover:not(:disabled):not(.active) {
    border-color: var(--line-strong);
    background: var(--panel-raised);
    color: var(--ink);
  }
  .curtain-pill.active {
    border-color: var(--accent);
    background: var(--accent);
    color: var(--accent-ink);
  }
  .curtain-pill.dismiss {
    border-color: var(--danger-line);
    background: var(--danger-soft);
    color: var(--danger);
  }
  .curtain-pill.dismiss:hover:not(:disabled) {
    border-color: var(--danger);
  }
  .curtain-pill:disabled {
    opacity: 0.55;
    cursor: default;
  }
</style>
