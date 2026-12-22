<script lang="ts">
  import type { Snippet } from 'svelte';
  let { title, meta, attention = false, children }: {
    title: string;
    meta: string;
    attention?: boolean;
    children: Snippet;
  } = $props();
</script>

<details>
  <summary>
    <h2>{title}</h2>
    <span class:attention>{meta}</span>
  </summary>
  <div class="content">{@render children()}</div>
</details>

<style>
  details { border-top: 1px solid var(--line); }
  summary {
    display: grid;
    grid-template-columns: minmax(0, 1fr) minmax(0, auto) auto;
    align-items: center;
    gap: var(--space-1) var(--space-3);
    min-height: var(--bar-height);
    padding-block: var(--space-4);
  }
  summary::after { margin-inline-end: var(--space-2); }
  summary:hover h2 { color: var(--accent-text); }
  h2 { font-size: var(--text); transition: color var(--duration-fast); }
  span { color: var(--muted); font-variant-numeric: tabular-nums; }
  .attention { color: var(--warn); }
  .content { padding-bottom: var(--space-4); }
  @container (max-width: 560px) {
    summary { grid-template-columns: minmax(0, 1fr) auto; }
    span { grid-column: 1; }
    summary::after { grid-column: 2; grid-row: 1 / span 2; }
  }
</style>
