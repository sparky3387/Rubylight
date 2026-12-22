<script lang="ts">
  // A local illustration accompanies sign-in and setup. Connection failures keep
  // the message and retry action together in one column.
  import type { Snippet } from 'svelte';
  import BrandMark from './BrandMark.svelte';

  let { children, illustration, footer }: { children: Snippet; illustration?: Snippet; footer?: Snippet } = $props();
</script>

<main class="auth">
  <div class="layout" class:illustrated={illustration !== undefined}>
    <div class="brand"><BrandMark /><span>Rubylight</span></div>
    {#if illustration}<div class="art">{@render illustration()}</div>{/if}
    <div class="column">
      {@render children()}
      {#if footer}<div class="footer">{@render footer()}</div>{/if}
    </div>
  </div>
</main>

<style>
  .auth {
    min-height: 100vh;
    min-height: 100dvh;
    display: grid;
    place-items: center;
    padding: var(--space-7) clamp(var(--space-4), 6vw, var(--space-8));
    background: var(--bg);
    color: var(--ink);
  }
  .layout {
    width: min(420px, 100%);
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    gap: var(--space-5);
  }
  .brand {
    display: flex;
    align-items: center;
    gap: var(--space-3);
    font-family: var(--font-display);
    font-weight: var(--weight-bold);
    font-size: var(--text-lg);
    letter-spacing: var(--tracking-display);
  }
  .art {
    overflow: hidden;
    width: min(60%, 210px);
    justify-self: center;
  }
  .column {
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    gap: var(--space-5);
  }
  .column > :global(form) { display: grid; gap: var(--space-4); }
  .column :global(.remember) {
    display: flex;
    min-height: var(--control-height);
    gap: var(--space-3);
    align-items: center;
    font-size: var(--text-sm);
    cursor: pointer;
  }
  .column :global(.remember input) {
    flex: none;
    width: 18px;
    height: 18px;
    margin: 0;
  }
  .column :global(h1) {
    font-size: clamp(var(--text-xl), 8vw, var(--text-2xl));
    letter-spacing: var(--tracking-display);
  }
  .column :global(h1 + p) {
    color: var(--ink-2);
    font-size: var(--text);
    line-height: var(--leading-snug);
  }
  .footer { font-size: var(--text-xs); color: var(--muted); }
  @media (min-width: 860px) {
    .illustrated {
      width: min(1040px, 100%);
      grid-template-columns: minmax(0, 1.15fr) minmax(0, 1fr);
      column-gap: clamp(var(--space-7), 7vw, calc(var(--space-7) + var(--space-8)));
      row-gap: var(--space-6);
    }
    .illustrated .brand, .illustrated .column { grid-column: 2; }
    .art {
      grid-column: 1;
      grid-row: 1 / span 2;
      align-self: center;
      width: 100%;
    }
  }
  @media (max-width: 859px) {
    .auth { padding-block: var(--space-5); }
    .layout { gap: var(--space-4); }
    .art { width: min(52%, 180px); }
    .column { gap: var(--space-4); }
    .column > :global(form) { gap: var(--space-3); }
  }
  @media (max-width: 859px) and (max-height: 759px) {
    .layout:has(:global(ol)) .art { display: none; }
  }
  @media (max-width: 859px) and (max-height: 649px) {
    .art { display: none; }
  }
</style>
