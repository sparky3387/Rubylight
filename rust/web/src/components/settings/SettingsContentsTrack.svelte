<script lang="ts">
  import Icon from '../Icon.svelte';
  import { groupAnchor } from '../../lib/settings-schema';
  import { prefersReducedMotion, scrollSectionIntoTrack } from './settings-page';

  let {
    sections,
    current,
    onjump,
  }: {
    sections: string[];
    current: string;
    onjump: (name: string, event?: MouseEvent) => void;
  } = $props();

  let track = $state<HTMLElement>();
  let more = $state({ start: false, end: false });

  function measure() {
    if (!track) return;
    const hidden = Math.max(0, track.scrollWidth - track.clientWidth);
    const at = Math.abs(track.scrollLeft);
    more = { start: at > 1, end: at < hidden - 1 };
  }

  function scrollByPage(direction: number) {
    if (!track) return;
    // Both arrows take the same step, even when the first move reveals
    // the back arrow and changes the width of the scrollable track.
    const width = track.parentElement?.clientWidth ?? track.clientWidth;
    track.scrollBy({
      left: direction * Math.max(120, Math.round(width * 0.65)),
      behavior: prefersReducedMotion() ? 'auto' : 'smooth',
    });
  }

  $effect(() => {
    void sections;
    if (!track || typeof ResizeObserver === 'undefined') {
      measure();
      return;
    }
    const observer = new ResizeObserver(measure);
    observer.observe(track);
    measure();
    return () => observer.disconnect();
  });

  // Keep the current section's link in view in a contents bar that scrolls sideways.
  $effect(() => {
    void sections;
    scrollSectionIntoTrack(track, current);
    measure();
  });
</script>

<label class="jump">
  <span>Jump to</span>
  <select class="select" aria-label="Jump to section" onchange={(event) => onjump(event.currentTarget.value)}>
    {#each sections as name (name)}
      <option value={name} selected={current === name}>{name}</option>
    {/each}
  </select>
</label>

<div class="track-wrap">
  {#if more.start}
    <button type="button" class="scroll-cue back" aria-label="Scroll sections left" onclick={() => scrollByPage(-1)}>
      <Icon name="chevron" size={16} />
    </button>
  {/if}
  <div
    class="track"
    class:more-start={more.start}
    class:more-end={more.end}
    bind:this={track}
    onscroll={measure}
  >
    {#each sections as name (name)}
      <a
        href="#{groupAnchor(name)}"
        data-section={name}
        aria-current={current === name ? 'location' : undefined}
        onclick={(event) => onjump(name, event)}
      >{name}</a>
    {/each}
  </div>
  {#if more.end}
    <button
      type="button"
      class="scroll-cue"
      aria-label="Scroll sections right"
      onclick={() => scrollByPage(1)}
    >
      <Icon name="chevron" size={16} />
    </button>
  {/if}
</div>

<style>
  .jump { display: none; }
  .track-wrap {
    display: flex;
    align-items: center;
    gap: var(--space-1);
    min-width: 0;
  }
  @container (max-width: 620px) {
    .jump {
      display: grid;
      grid-template-columns: auto minmax(0, 1fr);
      gap: var(--space-3);
      align-items: center;
      color: var(--ink-2);
      font-weight: var(--weight-medium);
    }
    .track-wrap { display: none; }
  }
  .track {
    display: flex;
    flex: 1 1 auto;
    overflow-x: auto;
    scrollbar-width: none;
    scroll-padding-inline: var(--space-6);
    gap: 2px var(--space-1);
    min-width: 0;
  }
  .track::-webkit-scrollbar {
    display: none;
  }
  .track a {
    display: inline-flex;
    align-items: center;
    flex: none;
    min-height: var(--control-height);
    padding: 0 var(--space-3);
    border-radius: var(--radius-sm);
    color: var(--ink-2);
    font-size: var(--text-sm);
    font-weight: var(--weight-medium);
    text-decoration: none;
    white-space: nowrap;
    transition: background var(--duration-fast), color var(--duration-fast);
  }
  .track a:hover {
    background: var(--panel);
    color: var(--ink);
  }
  .track a[aria-current='location'] {
    background: var(--accent-soft);
    color: var(--accent-text);
    font-weight: var(--weight-semibold);
  }
  .track a:focus-visible { outline-offset: -2px; }
  .back :global(svg) { transform: rotate(180deg); }
  .scroll-cue {
    flex: none;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: var(--control-height);
    height: var(--control-height);
    padding: 0;
    border: 0;
    border-radius: var(--radius-pill);
    background: transparent;
    color: var(--ink-2);
    cursor: pointer;
    transition: background var(--duration-fast), color var(--duration-fast);
  }
  .scroll-cue:hover {
    background: var(--panel);
    color: var(--ink);
  }
  .scroll-cue:focus-visible {
    outline: var(--focus-width) solid var(--focus);
    outline-offset: calc(var(--focus-width) * -1);
  }
  @media (forced-colors: none) {
    /* Fade only the edge where additional sections can be reached. */
    .track.more-end {
      mask-image: linear-gradient(to left, transparent, var(--mask-solid) var(--space-7));
    }
    .track.more-start {
      mask-image: linear-gradient(to right, transparent, var(--mask-solid) var(--space-7));
    }
    .track.more-start.more-end {
      mask-image: linear-gradient(
        to right,
        transparent,
        var(--mask-solid) var(--space-7),
        var(--mask-solid) calc(100% - var(--space-7)),
        transparent
      );
    }
  }
</style>
