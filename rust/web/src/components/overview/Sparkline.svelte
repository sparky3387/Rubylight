<script lang="ts">
  import { onDestroy } from 'svelte';

  let {
    values,
    label,
    slots = 120,
    fit = false,
    area = false,
    oninspect,
  }: {
    values: number[];
    /** Read out instead of the drawing. */
    label: string;
    /** Maximum points across the full width; brief histories start from the right, mature histories fill the chart. */
    slots?: number;
    /**
     * Draw the values' own range instead of zero to the top, so a steady figure still shows its
     * shape. The range is never narrower than a fifth of the highest value: noise stays small.
     */
    fit?: boolean;
    /** Shade the space under the line. */
    area?: boolean;
    /** Optional hover scrub callback reporting the visible index under the pointer, or null when cleared. */
    oninspect?: (index: number | null) => void;
  } = $props();

  const gradId = $props.id();
  const width = 240;
  const height = 44;

  const geometry = $derived.by(() => {
    const start = Math.max(0, values.length - slots);
    const len = values.length - start;
    const recent = new Float64Array(len);
    let high = 0;
    let low = Infinity;
    for (let i = 0; i < len; i++) {
      const raw = values[start + i]!;
      const value = Number.isFinite(raw) && raw > 0 ? raw : 0;
      recent[i] = value;
      if (value > high) high = value;
      if (value < low) low = value;
    }
    const spanSlots = len >= 24 ? len : Math.max(len, Math.min(slots, 24));
    let rLow: number;
    let rHigh: number;
    if (!fit || len === 0) {
      rLow = 0;
      rHigh = Math.max(1, high) * 1.15;
    } else {
      const span = Math.max(high - low, high * 0.2, 0.001);
      const middle = (high + low) / 2;
      rLow = Math.max(0, middle - span * 0.6);
      rHigh = rLow + span * 1.2;
    }
    const xs = new Float64Array(len);
    const ys = new Float64Array(len);
    const denom = Math.max(1, spanSlots - 1);
    const invSpan = (height - 8) / (rHigh - rLow);
    const offset = spanSlots - len;
    const xScale = width / denom;
    let points = '';
    for (let i = 0; i < len; i++) {
      const x = (offset + i) * xScale;
      const rawY = height - 4 - (recent[i]! - rLow) * invSpan;
      const y = rawY < 3 ? 3 : rawY > height - 3 ? height - 3 : rawY;
      xs[i] = x;
      ys[i] = y;
      points += i === 0 ? `${x.toFixed(1)},${y.toFixed(1)}` : ` ${x.toFixed(1)},${y.toFixed(1)}`;
    }
    const shade =
      len > 1
        ? `${xs[0]!.toFixed(1)},${height - 1} ${points} ${xs[len - 1]!.toFixed(1)},${height - 1}`
        : '';
    return { recent, xs, ys, len, offset, denom, points, shade };
  });

  const points = $derived(geometry.points);
  const shade = $derived(geometry.shade);
  const lastPoint = $derived(
    geometry.len > 0 ? ([geometry.xs[geometry.len - 1]!, geometry.ys[geometry.len - 1]!] as const) : null,
  );

  let hovered = $state<number | null>(null);
  let cachedRect: { left: number; width: number } | null = null;
  const hoveredPoint = $derived(
    hovered !== null && hovered < geometry.len ? ([geometry.xs[hovered]!, geometry.ys[hovered]!] as const) : null,
  );

  function enterScrub(event: PointerEvent) {
    if (!oninspect) return;
    const rect = (event.currentTarget as SVGSVGElement).getBoundingClientRect();
    cachedRect = rect.width > 0 ? { left: rect.left, width: rect.width } : null;
  }

  function scrub(event: PointerEvent) {
    const { len, offset, denom } = geometry;
    if (!oninspect || len < 2) return;
    let rect = cachedRect;
    if (!rect) {
      const measured = (event.currentTarget as SVGSVGElement).getBoundingClientRect();
      if (measured.width <= 0) return;
      rect = { left: measured.left, width: measured.width };
      cachedRect = rect;
    }
    const slotPos = ((event.clientX - rect.left) / rect.width) * denom;
    const rawIndex = Math.round(slotPos - offset);
    const bestIndex = rawIndex < 0 ? 0 : rawIndex >= len ? len - 1 : rawIndex;
    if (bestIndex === hovered) return;
    hovered = bestIndex;
    oninspect(bestIndex);
  }

  function clearScrub() {
    cachedRect = null;
    if (hovered === null) return;
    hovered = null;
    oninspect?.(null);
  }
  onDestroy(clearScrub);
</script>

<svg
  viewBox="0 0 {width} {height}"
  preserveAspectRatio="none"
  role="img"
  aria-label={label}
  class:interactive={Boolean(oninspect)}
  onpointerenter={enterScrub}
  onpointermove={scrub}
  onpointerleave={clearScrub}
>
  <defs>
    <linearGradient id={gradId} x1="0" y1="0" x2="0" y2="1">
      <stop offset="0%" class="grad-top" />
      <stop offset="100%" class="grad-bottom" />
    </linearGradient>
  </defs>
  <line class="mid" x1="0" y1={height / 2} x2={width} y2={height / 2} vector-effect="non-scaling-stroke" />
  {#if area && shade}<polygon points={shade} fill="url(#{gradId})" />{/if}
  <line class="base" x1="0" y1={height - 0.5} x2={width} y2={height - 0.5} vector-effect="non-scaling-stroke" />
  <polyline {points} vector-effect="non-scaling-stroke" />
  {#if hoveredPoint}
    <line
      class="cursor-line"
      x1={hoveredPoint[0]}
      y1="1"
      x2={hoveredPoint[0]}
      y2={height - 1}
      vector-effect="non-scaling-stroke"
    />
    <circle class="tip" cx={hoveredPoint[0]} cy={hoveredPoint[1]} r="2.8" vector-effect="non-scaling-stroke" />
  {:else if lastPoint}
    <circle class="tip" cx={lastPoint[0]} cy={lastPoint[1]} r="2.4" vector-effect="non-scaling-stroke" />
  {/if}
</svg>

<style>
  svg {
    display: block;
    width: 100%;
    height: 44px;
    overflow: visible;
  }
  svg.interactive {
    cursor: crosshair;
  }
  .grad-top {
    stop-color: var(--ink-2);
    stop-opacity: 0.24;
  }
  .grad-bottom {
    stop-color: var(--ink-2);
    stop-opacity: 0.02;
  }
  line.base {
    stroke: var(--line);
    stroke-width: 1;
  }
  line.mid {
    stroke: var(--line);
    stroke-width: 1;
    stroke-dasharray: 2 3;
    opacity: 0.55;
  }
  line.cursor-line {
    stroke: var(--ink-2);
    stroke-width: 1;
    opacity: 0.5;
  }
  polyline {
    fill: none;
    stroke: var(--ink-2);
    stroke-width: 1.75;
    stroke-linejoin: round;
    stroke-linecap: round;
  }
  circle.tip {
    fill: var(--panel);
    stroke: var(--ink-2);
    stroke-width: 2;
  }
</style>
