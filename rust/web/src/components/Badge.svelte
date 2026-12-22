<script lang="ts">
  import type { Snippet } from 'svelte';

  let {
    tone = 'neutral',
    children,
  }: { tone?: 'neutral' | 'ok' | 'warn' | 'danger' | 'accent' | 'live'; children: Snippet } = $props();
</script>

<span class="badge {tone}">
  {#if tone === 'live'}<span class="dot" aria-hidden="true"></span>{/if}
  {@render children()}
</span>

<style>
  .badge {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1-5);
    padding: 2px var(--space-2);
    border-radius: var(--radius-xs);
    font-size: var(--text-xs);
    font-weight: var(--weight-semibold);
    line-height: var(--leading-snug);
    max-width: 100%;
    overflow-wrap: anywhere;
    background: var(--sunken);
    color: var(--ink-2);
    border: 1px solid var(--line);
  }
  .ok,
  .live {
    background: var(--ok-soft);
    color: var(--ok);
    border-color: var(--ok-line);
  }
  .warn {
    background: var(--warn-soft);
    color: var(--warn);
    border-color: var(--warn-line);
  }
  .danger {
    background: var(--danger-soft);
    color: var(--danger);
    border-color: var(--danger-line);
  }
  .accent {
    background: var(--accent-soft);
    color: var(--accent-text);
    border-color: var(--accent-line);
  }
  .dot {
    flex: none;
    width: 7px;
    height: 7px;
    border-radius: 50%;
    background: currentColor;
    animation: beat var(--pulse-duration) ease-in-out infinite;
  }
  @keyframes beat {
    50% {
      opacity: 0.35;
    }
  }
</style>
