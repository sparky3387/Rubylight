<script lang="ts">
  import Field from '../Field.svelte';

  let {
    id, name, label, value = $bindable(''), error, hint, busy, creating = false, oneTime = false,
  }: {
    id: string;
    name: string;
    label: string;
    value?: string;
    error?: string;
    hint?: string;
    busy: boolean;
    creating?: boolean;
    oneTime?: boolean;
  } = $props();
  let visible = $state(false);
  $effect(() => { if (busy) visible = false; });
</script>

<Field {label} {id} {hint} {error}>
  <div class="password">
    <input
      {id}
      {name}
      class="input"
      type={visible ? 'text' : 'password'}
      autocomplete={oneTime ? 'off' : creating ? 'new-password' : 'current-password'}
      minlength={oneTime ? 4 : creating ? 8 : undefined}
      autocapitalize="none"
      spellcheck="false"
      aria-invalid={error ? true : undefined}
      aria-describedby={error ? `${id}-error` : hint ? `${id}-hint` : undefined}
      required
      readonly={busy}
      bind:value
    />
    <button
      type="button"
      aria-label="{visible ? 'Hide' : 'Show'} {oneTime ? 'passphrase' : name === 'confirmation' ? 'password confirmation' : 'password'}"
      aria-controls={id}
      disabled={busy}
      onclick={() => (visible = !visible)}
    >{visible ? 'Hide' : 'Show'}</button>
  </div>
</Field>

<style>
  .password { position: relative; }
  .input { padding-inline-end: var(--space-8); }
  .input[aria-invalid='true'] { border-color: var(--danger); }
  button {
    position: absolute;
    inset-inline-end: 0;
    inset-block: 0;
    padding-inline: var(--space-3);
    border: 0;
    border-radius: var(--radius);
    color: var(--accent-text);
    background: none;
    font-weight: var(--weight-semibold);
    cursor: pointer;
  }
  button:focus-visible { outline-offset: -3px; }
  button:hover { text-decoration: underline; }
  button:disabled { color: var(--muted); cursor: default; }
</style>
