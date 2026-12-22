<script lang="ts">
  import Field from '../Field.svelte';
  import { COUCH_KEYBOARD_CHORDS, COUCH_OPEN_WITH_OPTIONS, COUCH_TEXT_SCALES, type Draft } from './device';

  let {
    uid,
    draft = $bindable(),
    openWithUnknown,
    chordUnknown,
    holdInvalid,
    cornerInvalid,
  }: {
    uid: string;
    draft: Draft;
    openWithUnknown: boolean;
    chordUnknown: boolean;
    holdInvalid: boolean;
    cornerInvalid: boolean;
  } = $props();
</script>

<div class="form-grid">
  <Field
    label="Couch menu"
    id="{uid}-couch"
    hint="On-screen overlay menu rendered by this PC over this device's stream. Choose Off if its games use the trigger buttons."
  >
    <select id="{uid}-couch" class="select" bind:value={draft.couch.couch_menu}>
      <option value="">Use the host setting</option>
      <option value="on">On</option>
      <option value="off">Off</option>
    </select>
  </Field>
  <Field
    label="Couch menu triggers"
    id="{uid}-couch-open"
    hint="Inputs that can open the couch menu on this device."
    error={openWithUnknown ? `“${draft.couch.couch_menu_open_with}” is not a choice, so the host ignores it. Choose one.` : undefined}
  >
    <select id="{uid}-couch-open" class="select" bind:value={draft.couch.couch_menu_open_with}>
      <option value="">Use the host setting</option>
      {#if openWithUnknown}
        <option value={draft.couch.couch_menu_open_with}>{draft.couch.couch_menu_open_with} (not a choice)</option>
      {/if}
      {#each COUCH_OPEN_WITH_OPTIONS as option (option.value)}
        <option value={option.value}>{option.label}</option>
      {/each}
    </select>
  </Field>
  <Field
    label="Controller shortcut"
    id="{uid}-couch-chord"
    hint="Buttons to hold together to open the couch menu, joined with + (for example, l3+r3 or select). Leave empty to use the host setting."
  >
    <input
      id="{uid}-couch-chord"
      class="input mono"
      type="text"
      placeholder="l3+r3"
      autocomplete="off"
      bind:value={draft.couch.couch_menu_controller_chord}
    />
  </Field>
  <Field
    label="Controller hold duration"
    id="{uid}-couch-hold"
    hint="How long to hold the controller shortcut before opening the couch menu (300 to 3000 ms). Leave empty to use the host setting."
    error={holdInvalid ? 'Enter a whole number from 300 to 3000, or leave it empty.' : undefined}
  >
    <input
      id="{uid}-couch-hold"
      class="input num"
      type="text"
      inputmode="numeric"
      placeholder="1000"
      aria-invalid={holdInvalid ? 'true' : undefined}
      bind:value={draft.couch.couch_menu_hold_ms}
    />
  </Field>
  <Field
    label="Corner hold duration"
    id="{uid}-couch-corner"
    hint="How long to hold the top-left corner with touch, pen, or mouse before opening the couch menu (500 to 3000 ms). Leave empty to use the host setting."
    error={cornerInvalid ? 'Enter a whole number from 500 to 3000, or leave it empty.' : undefined}
  >
    <input
      id="{uid}-couch-corner"
      class="input num"
      type="text"
      inputmode="numeric"
      placeholder="1500"
      aria-invalid={cornerInvalid ? 'true' : undefined}
      bind:value={draft.couch.couch_menu_corner_hold_ms}
    />
  </Field>
  <Field
    label="Keyboard shortcut"
    id="{uid}-couch-keys"
    hint="Keyboard combination that opens the couch menu from this device."
    error={chordUnknown ? `“${draft.couch.couch_menu_keyboard_chord}” is not a choice, so the host ignores it. Choose one.` : undefined}
  >
    <select id="{uid}-couch-keys" class="select" bind:value={draft.couch.couch_menu_keyboard_chord}>
      <option value="">Use the host setting</option>
      {#if chordUnknown}
        <option value={draft.couch.couch_menu_keyboard_chord}>{draft.couch.couch_menu_keyboard_chord} (not a choice)</option>
      {/if}
      {#each COUCH_KEYBOARD_CHORDS as option (option.value)}
        <option value={option.value}>{option.label}</option>
      {/each}
    </select>
  </Field>
  <Field
    label="Couch menu text size"
    id="{uid}-couch-scale"
    hint="Size of the couch menu text on this device's stream. Leave empty to use the host setting."
  >
    <select id="{uid}-couch-scale" class="select" bind:value={draft.couch.couch_menu_text_scale}>
      <option value="">Use the host setting</option>
      {#each COUCH_TEXT_SCALES as option (option.value)}
        <option value={option.value}>{option.label}</option>
      {/each}
    </select>
  </Field>
</div>
