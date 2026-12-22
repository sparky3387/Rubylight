<script lang="ts">
  let {
    checked = $bindable(false),
    label,
    hint,
    disabled = false,
    onchange,
  }: {
    checked?: boolean;
    label: string;
    hint?: string;
    disabled?: boolean;
    onchange?: (checked: boolean) => void;
  } = $props();
</script>

<label class="toggle" class:disabled>
  <input
    type="checkbox"
    role="switch"
    bind:checked
    {disabled}
    onchange={() => onchange?.(checked)}
  />
  <span class="track" aria-hidden="true"><span class="thumb"></span></span>
  <span class="text">
    <span class="label">{label}</span>
    {#if hint}<span class="hint">{hint}</span>{/if}
  </span>
</label>

<style>
  .toggle {
    display: flex;
    gap: var(--space-3);
    align-items: center;
    min-height: var(--control-height);
    cursor: pointer;
  }
  .disabled {
    cursor: default;
  }
  .disabled .track {
    opacity: 0.55;
  }
  input {
    position: absolute;
    opacity: 0;
    width: 1px;
    height: 1px;
  }
  .track {
    flex: none;
    /* Matches the Settings page's switch: an outlined track when off. */
    width: 40px;
    height: 22px;
    border-radius: var(--radius-pill);
    border: 1px solid var(--muted);
    background: var(--panel);
    position: relative;
    transition:
      background var(--duration-fast),
      border-color var(--duration-fast);
  }
  .thumb {
    position: absolute;
    top: 4px;
    inset-inline-start: 4px;
    width: 12px;
    height: 12px;
    border-radius: 50%;
    background: var(--ink-2);
    transition: transform var(--duration-base) var(--ease-spring);
  }
  .toggle:not(.disabled):hover .track {
    border-color: var(--ink-2);
  }
  input:checked + .track {
    background: var(--accent);
    border-color: var(--accent);
  }
  input:checked + .track .thumb {
    background: var(--accent-ink);
    transform: translateX(18px);
  }
  /* RTL: the thumb starts at the right (inset-inline-start), so it must travel left. */
  .toggle:dir(rtl) input:checked + .track .thumb {
    transform: translateX(-18px);
  }
  input:focus-visible + .track {
    outline: var(--focus-width) solid var(--focus);
    outline-offset: 2px;
  }
  .text {
    min-width: 0;
    display: grid;
    gap: 2px;
  }
  .label {
    font-weight: var(--weight-medium);
    font-size: var(--text-sm);
  }
  .hint {
    font-size: var(--text-xs);
    color: var(--muted);
    line-height: 1.45;
  }
</style>
