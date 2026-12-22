<script lang="ts">
  // A pair of separate desktop surfaces, never a preview of the PC.
  const id = $props.id();
</script>

<svg viewBox="0 0 196 130" aria-hidden="true" focusable="false">
  <defs>
    <linearGradient id="{id}-back" x2="0.8" y2="1">
      <stop stop-color="var(--media-line-strong)" />
      <stop offset="1" stop-color="var(--media-bg)" />
    </linearGradient>
    <linearGradient id="{id}-fold" x2=".6" y2="1">
      <stop stop-color="var(--media-rose)" />
      <stop offset=".6" stop-color="var(--media-accent)" />
      <stop offset="1" stop-color="var(--media-accent-strong)" />
    </linearGradient>
    <radialGradient id="{id}-base">
      <stop stop-color="var(--mask-solid)" stop-opacity=".25" />
      <stop offset="1" stop-color="var(--mask-solid)" stop-opacity="0" />
    </radialGradient>
  </defs>
  <ellipse cx="106" cy="119" rx="88" ry="9" fill="url(#{id}-base)" />
  <rect x="10" y="10" width="135" height="84" rx="9" fill="url(#{id}-back)" stroke="var(--media-line-strong)" />
  <path d="M22 20h15M22 31h58M22 40h29" stroke="var(--media-idle)" stroke-width="3" stroke-linecap="round" />
  <rect x="44" y="30" width="101" height="64" rx="10" fill="var(--media-black)" opacity=".32" />
  <rect x="51" y="36" width="135" height="81" rx="9" fill="var(--media-panel)" stroke="var(--media-line-strong)" />
  <rect x="55" y="40" width="127" height="73" rx="6" fill="url(#{id}-fold)" />
  <path d="M55 100l80-60h41q6 0 6 6v61q0 6-6 6H61q-6 0-6-6Z" fill="var(--media-wine)" />
  <path d="M55 100l80-60-33 73H61q-6 0-6-6Z" fill="var(--media-accent-strong)" />
  <path d="M102 113l80-61v55q0 6-6 6Z" fill="var(--media-plum)" />
  <g stroke="var(--brand-ink)" fill="none" stroke-width="3" stroke-linecap="round">
    <rect x="106" y="73" width="25" height="19" rx="4" />
    <path d="M111 73v-5a7.5 7.5 0 0 1 15 0v5M118.5 81v3" />
  </g>
</svg>

<style>
  svg { display: block; width: 100%; }
</style>
