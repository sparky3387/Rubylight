<script lang="ts">
  import { copyText } from '../lib/clipboard';
  import { failed } from '../lib/feedback.svelte';
  import Icon from './Icon.svelte';

  let {
    value,
    label,
    what,
    showLabel = false,
  }: {
    value: string;
    /** Read out and shown as the tooltip, such as "Copy address". */
    label: string;
    /** Name the item in the confirmation without announcing its contents. */
    what?: string;
    showLabel?: boolean;
  } = $props();

  let copied = $state(false);
  let timer: ReturnType<typeof setTimeout> | undefined;

  async function copy() {
    try {
      await copyText(value);
      copied = true;
      clearTimeout(timer);
      timer = setTimeout(() => (copied = false), 1500);
    } catch (error) {
      failed('Copying failed', error);
    }
  }

  $effect(() => () => clearTimeout(timer));
</script>

<button type="button" class="copy" class:labelled={showLabel} aria-label={label} title={label} onclick={copy}>
  <Icon name={copied ? 'check' : 'copy'} size={14} />
  {#if showLabel}<span>{label}</span>{/if}
</button>
<span class="visually-hidden" role="status">{copied ? (what ? `Copied ${what}.` : 'Copied.') : ''}</span>

<style>
  .copy {
    flex: none;
    display: inline-grid;
    place-items: center;
    width: 44px;
    height: var(--control-height);
    padding: 0;
    border: 1px solid transparent;
    border-radius: var(--radius);
    background: none;
    color: var(--muted);
    cursor: pointer;
    vertical-align: middle;
  }
  .copy:hover {
    color: var(--ink);
    background: var(--sunken);
    border-color: var(--line);
  }
  .copy.labelled { display: inline-flex; gap: var(--space-2); width: auto; padding: calc(var(--space-3) - 2px); }
</style>
