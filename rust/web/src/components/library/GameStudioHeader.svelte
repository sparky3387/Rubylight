<script lang="ts">
  // One thumbnail for the router's cover transition. The name, launch actions
  // and profile stay on the console surface in either theme.
  import type { Snippet } from 'svelte';
  import AppCover from './AppCover.svelte';
  import Badge from '../Badge.svelte';
  import type { CoverStyle } from './cover-generator';
  import type { StudioFact } from './game-studio';

  let {
    name,
    uuid,
    cover = '',
    coverStyle = '',
    launcher = '',
    status = null,
    facts = [],
    actions,
    aside,
  }: {
    name: string;
    uuid?: string;
    /** The saved app's 'image-path'. */
    cover?: string;
    /** Optional auto-generated cover template override. */
    coverStyle?: CoverStyle | '';
    /** The launcher that starts it, by name; empty for the user's own programs. */
    launcher?: string;
    status?: 'running' | 'paused' | null;
    facts?: readonly StudioFact[];
    /** Launch, Edit cover. */
    actions?: Snippet;
    /** The game's place in the library and the buttons that move it. */
    aside?: Snippet;
  } = $props();
</script>

<header class="studio">
  <div class="art"><AppCover {name} {uuid} path={cover} style={coverStyle} /></div>
  <div class="what">
    <p class="eyebrow">
      <span>{launcher || 'Your own app'}</span>
      {#if status === 'paused'}<Badge tone="warn">Paused</Badge>{:else if status === 'running'}<Badge tone="live">Running</Badge>{/if}
    </p>
    <h1>{name}</h1>
    {#if facts.length}
      <ul class="facts" aria-label="Stream profile">
        {#each facts as fact (fact.text)}
          <li><Badge tone={fact.tone}>{fact.text}</Badge></li>
        {/each}
      </ul>
    {/if}
    {#if actions}<div class="actions">{@render actions()}</div>{/if}
  </div>
  {#if aside}<div class="aside">{@render aside()}</div>{/if}
</header>

<style>
  .studio {
    display: grid;
    grid-template-columns: 92px minmax(0, 1fr) auto;
    align-items: center;
    gap: var(--space-5);
    min-width: 0;
    padding: var(--space-5);
    border: 1px solid var(--line);
    border-radius: var(--radius-xl);
    background: var(--panel);
    background-image: var(--wash-accent);
    box-shadow: var(--edge), var(--shadow);
  }
  .art {
    --radius: var(--radius);
    border-radius: var(--radius);
    box-shadow: var(--shadow-raised);
  }
  .what {
    display: grid;
    gap: var(--space-2);
    min-width: 0;
  }
  .eyebrow {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-2);
    color: var(--muted);
    font-size: var(--text-xs);
    font-weight: var(--weight-semibold);
    letter-spacing: var(--tracking-label);
    text-transform: uppercase;
  }
  h1 {
    margin: 0;
    overflow-wrap: anywhere;
    color: var(--ink);
    font-size: var(--text-2xl);
    line-height: var(--leading-tight);
    letter-spacing: var(--tracking-display);
  }
  .facts {
    display: flex;
    flex-wrap: wrap;
    gap: var(--space-2);
    margin: 0;
    padding: 0;
    list-style: none;
  }
  .actions {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-2);
    margin-top: var(--space-1);
  }
  .aside {
    align-self: start;
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: flex-end;
    gap: var(--space-2);
    max-width: 340px;
  }
  @media (max-width: 1060px) {
    .studio {
      grid-template-columns: 76px minmax(0, 1fr);
    }
    .aside {
      grid-column: 1 / -1;
      justify-content: flex-start;
      max-width: none;
      padding-top: var(--space-3);
      border-top: 1px solid var(--line);
    }
  }
  /* On a phone a small cover sits beside the launcher, and the name takes the full width below it:
     a long title keeps whole words. The actions follow under the name. */
  @media (max-width: 600px) {
    .studio {
      grid-template-columns: 56px minmax(0, 1fr);
      align-items: center;
      gap: var(--space-3) var(--space-4);
      padding: var(--space-4);
      border-radius: var(--radius-lg);
    }
    .what {
      display: contents;
    }
    .art {
      grid-row: 1;
    }
    .eyebrow {
      grid-row: 1;
      grid-column: 2;
    }
    h1,
    .facts,
    .actions {
      grid-column: 1 / -1;
    }
    h1 {
      font-size: var(--text-xl);
    }
  }
</style>
