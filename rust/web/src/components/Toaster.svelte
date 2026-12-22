<script lang="ts">
  import { dismiss, overflow, pauseToast, resumeToast, toasts } from '../lib/feedback.svelte';
  import Icon from './Icon.svelte';
</script>

<div class="toasts">
  {#each toasts as toast (toast.id)}
    <!-- Danger is assertive and never times out; the rest announce politely and pause while read. -->
    <div
      class="toast {toast.tone}"
      role={toast.tone === 'danger' ? 'alert' : 'status'}
      aria-live={toast.tone === 'danger' ? undefined : 'polite'}
      onpointerenter={() => pauseToast(toast.id)}
      onpointerleave={() => resumeToast(toast.id)}
      onfocusin={() => pauseToast(toast.id)}
      onfocusout={() => resumeToast(toast.id)}
    >
      <span>{toast.message}</span>
      {#if toast.count > 1}<span class="count" aria-label={`Repeated ${toast.count} times`}>×{toast.count}</span>{/if}
      <button aria-label="Dismiss" onclick={() => dismiss(toast.id)}><Icon name="x" size={14} /></button>
    </div>
  {/each}
  {#if overflow.count > 0}
    <div class="toast more" role="status"><span>+{overflow.count} more</span></div>
  {/if}
</div>

<style>
  .toasts {
    position: fixed;
    inset-inline-end: var(--space-4);
    inset-block-end: var(--space-4);
    display: grid;
    gap: var(--space-2);
    z-index: var(--z-toast);
    width: min(380px, calc(100vw - 32px));
  }
  .toast {
    display: flex;
    gap: var(--space-3);
    align-items: flex-start;
    justify-content: space-between;
    padding: calc(var(--space-3) - 1px) var(--space-3) calc(var(--space-3) - 1px) calc(var(--space-4) - 2px);
    border-radius: var(--radius);
    background: var(--panel-raised);
    border: 1px solid var(--line);
    border-inline-start: 3px solid var(--ink-2);
    box-shadow: var(--edge), var(--shadow-pop);
    font-size: var(--text-sm);
  }
  .ok {
    border-inline-start-color: var(--ok);
  }
  .warn {
    border-inline-start-color: var(--warn);
  }
  .danger {
    border-inline-start-color: var(--danger);
  }
  .toast > span {
    min-width: 0;
  }
  .count {
    flex: none;
    font-size: var(--text-xs);
    font-weight: var(--weight-semibold);
    color: var(--muted);
  }
  .more {
    color: var(--muted);
  }
  button {
    flex: none;
    border: 0;
    background: none;
    color: var(--muted);
    cursor: pointer;
    padding: 2px;
  }
</style>
