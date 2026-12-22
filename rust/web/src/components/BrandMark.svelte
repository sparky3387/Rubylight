<script lang="ts">
  // A faceted ruby. The product name next to it supplies the accessible name.
  let { size = 32 }: { size?: number } = $props();
</script>

<svg class="brand-mark" width={size} height={size} viewBox="0 0 32 32" aria-hidden="true" focusable="false">
  <path fill="var(--brand)" d="M16 0 32 16 16 32 0 16Z" />
  <path fill="var(--brand-ink)" opacity=".15" d="M0 16 16 0V16Z" />
  <path fill="var(--brand-ink)" opacity=".24" d="M16 0 12 16H5Z" />
  <path fill="var(--brand-ink)" opacity=".09" d="M16 0 32 16H20Z" />
  <path fill="var(--mask-solid)" opacity=".15" d="M0 16H16V32Z" />
  <path fill="var(--mask-solid)" opacity=".3" d="M16 16H32L16 32Z" />
  <path fill="var(--mask-solid)" opacity=".24" d="M16 32 20 16H26Z" />
  <path fill="var(--brand-ink)" opacity=".18" d="m16 0 1 16-1 16Z" />
</svg>

<style>
  .brand-mark { flex: none; display: block; }
</style>
