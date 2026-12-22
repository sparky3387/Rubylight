<script lang="ts">
  // Both screens use the same local game cover. This is a device illustration,
  // never a stream preview, and never an image of the user's Windows desktop.
  import type { App } from '../../lib/api';
  import IdleLandscape from './IdleLandscape.svelte';
  import BrandMark from '../BrandMark.svelte';
  import AppCover from '../library/AppCover.svelte';
  import { coverPath, coverStyle } from '../library/app';

  let { game = null, idle = false }: { game?: { name: string; app?: App | null } | null; idle?: boolean } = $props();
  const id = $props.id();
</script>

{#snippet picture()}
  {#if idle}
    <IdleLandscape />
  {:else if game}
    <AppCover name={game.name} uuid={game.app?.uuid} path={game.app ? coverPath(game.app) : ''}
      style={game.app ? coverStyle(game.app) : ''} orientation="landscape" />
  {:else}
    <BrandMark />
  {/if}
{/snippet}

<div class="devices" class:idle aria-hidden="true">
  <svg class="hardware" viewBox="0 0 580 356">
    <defs>
      <linearGradient id="{id}-frame" x2="0.85" y2="1">
        <stop stop-color="var(--media-line)" />
        <stop offset=".35" stop-color="var(--media-bg)" />
        <stop offset=".7" stop-color="var(--media-line)" />
        <stop offset="1" stop-color="var(--media-bg)" />
      </linearGradient>
      <linearGradient id="{id}-aluminium" x2="0" y2="1">
        <stop stop-color="var(--media-bg)" />
        <stop offset=".52" stop-color="var(--media-line)" />
        <stop offset=".8" stop-color="var(--media-panel)" />
        <stop offset="1" stop-color="var(--media-line-strong)" />
      </linearGradient>
      <radialGradient id="{id}-shadow">
        <stop stop-color="var(--mask-solid)" stop-opacity=".38" />
        <stop offset="1" stop-color="var(--mask-solid)" stop-opacity="0" />
      </radialGradient>
      <linearGradient id="{id}-silk" x2="0" y2="1">
        <stop stop-color="var(--media-accent-text)" />
        <stop offset=".08" stop-color="var(--media-accent)" />
        <stop offset=".62" stop-color="var(--media-accent-strong)" />
        <stop offset="1" stop-color="var(--media-accent)" />
      </linearGradient>
    </defs>
    <ellipse cx="273" cy="333" rx="270" ry="15" fill="url(#{id}-shadow)" />
    <ellipse cx="272" cy="342" rx="100" ry="9" fill="url(#{id}-shadow)" />
    {#if !idle}<ellipse cx="451" cy="345" rx="125" ry="10" fill="url(#{id}-shadow)" />{/if}
    <path d="M200 336h144v4q0 3-10 3H210q-10 0-10-3Z" fill="var(--media-bg)" />
    <path d="M228 285c0 31-4 36-28 51q0 3 10 3h124q10 0 10-3c-24-15-28-20-28-51Z"
      fill="url(#{id}-aluminium)" stroke="var(--media-line-strong)" />
    <rect x="7" y="12" width="530" height="282" rx="12" fill="url(#{id}-frame)" stroke="var(--media-line-strong)" />
    <circle cx="272" cy="20" r="2.2" fill="var(--media-line-strong)" />
    <rect x="20" y="27" width="504" height="239" fill="var(--media-bg)" stroke="var(--media-line-strong)" />
  </svg>
  <div class="screen desktop">{@render picture()}</div>
  {#if !idle}
    <svg class="hardware" viewBox="0 0 580 356">
      <path d="M445 12h56v74l-28-12-28 12Z" fill="var(--mask-solid)" opacity=".26" />
      <path d="M442 12q0-5 4-5h48q4 0 4 5v69l-28-13-28 13Z" fill="url(#{id}-silk)" />
      <path d="M445 10h50" stroke="var(--brand-ink)" opacity=".45" />
      <path d="M444 14v64M496 14v64" stroke="var(--brand-ink)" opacity=".18" />
      <g fill="none" stroke="var(--brand-ink)" stroke-width="1.8" stroke-linejoin="round" stroke-linecap="round">
        <path d="M461 41h-5V28h19v3" />
        <rect x="465" y="34" width="19" height="14" rx="2" />
      </g>
      <rect x="338" y="222" width="238" height="123" rx="22" fill="url(#{id}-frame)" stroke="var(--media-idle)" stroke-width="2" />
      <rect x="342" y="226" width="230" height="115" rx="18" fill="var(--media-bg)" />
    </svg>
    <div class="screen handheld">{@render picture()}</div>
  {/if}
</div>

<style>
  .devices {
    position: relative;
    aspect-ratio: 580 / 356;
    width: 100%;
    container-type: inline-size;
    isolation: isolate;
  }
  .idle { transform: translateX(3%); }
  .hardware {
    position: absolute;
    inset: 0;
    width: 100%;
    height: 100%;
    pointer-events: none;
  }
  .screen {
    position: absolute;
    overflow: hidden;
    display: grid;
    place-items: center;
    background: var(--media-panel);
  }
  .desktop { inset: 7.59% 9.66% 25.28% 3.45%; }
  .handheld {
    --radius-device: 2.8cqw;
    inset: 64.33% 1.90% 3.93% 59.48%;
    border-radius: var(--radius-device);
  }
  .screen :global(.cover) {
    position: absolute;
    inset: 0;
    aspect-ratio: auto;
    border-radius: 0;
    border: 0;
    box-shadow: none;
  }
  .screen :global(.cover img) {
    position: absolute;
    inset: 0;
    object-fit: cover;
  }
  .screen :global(.brand-mark) { width: 15%; height: auto; }
</style>
