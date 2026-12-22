<script lang="ts">
  import Field from '../Field.svelte';
  import Toggle from '../Toggle.svelte';
  import DisplayLayoutPreview from '../settings/DisplayLayoutPreview.svelte';
  import ChoiceField, { type Choice } from './ChoiceField.svelte';
  import NumberField from './NumberField.svelte';
  import { ALWAYS, type AppDraft, type FlagKey } from './draft.svelte';

  let { draft }: { draft: AppDraft } = $props();

  const uid = $props.id();

  const MODES: Choice[] = [
    { value: 'disabled', label: 'Off, stream a monitor' },
    { value: 'per_client', label: 'One for each device' },
    { value: 'shared', label: 'One shared by all devices' },
    {
      value: ALWAYS,
      label: 'Always, even where a monitor is set',
      hint: 'A virtual display sized for the device, even on a device or a host set to stream a monitor. Whether devices share one follows their setting, then the host’s.',
    },
  ];
  const MODE_HINT =
    'Whether this app streams a virtual display sized for each device, one shared by all devices, or a monitor. A device’s own setting wins over this, except Always.';
  /** An app saved with Always and a mode of its own beside it, which still decides which display is used. */
  const ALWAYS_WITH: Record<string, Choice> = {
    [`${ALWAYS}:per_client`]: { value: `${ALWAYS}:per_client`, label: 'Always, one for each device' },
    [`${ALWAYS}:shared`]: { value: `${ALWAYS}:shared`, label: 'Always, one shared by all devices' },
    [`${ALWAYS}:disabled`]: { value: `${ALWAYS}:disabled`, label: 'Always, one for each device (saved with Off)' },
  };
  const modeChoice = $derived(draft.virtualDisplay());
  const modeOptions = $derived(ALWAYS_WITH[modeChoice] ? [...MODES, ALWAYS_WITH[modeChoice]] : MODES);
  const modeHint = $derived(MODES.find((option) => option.value === modeChoice)?.hint ?? MODE_HINT);
  /** display_session.rs inherited_layout: the app's own layout comes before its primary switch. */
  const layoutSet = $derived(!['', 'global'].includes(draft.text('virtual-display-layout').trim()));

  const LAYOUTS: Choice[] = [
    {
      value: 'exclusive',
      label: 'Exclusive',
      hint: 'Turns off physical monitors while streaming this app so it opens on the virtual display, then restores them afterward.',
    },
    {
      value: 'extended',
      label: 'Extend — keep PC display primary',
      hint: 'Adds the virtual display beside your monitors while keeping your PC monitor as the main screen where games open.',
    },
    {
      value: 'extended_primary',
      label: 'Extend — make virtual display primary',
      hint: 'Keeps physical monitors on while making the virtual display the main screen so games open on the stream.',
    },
    {
      value: 'extended_isolated',
      label: 'Isolate — keep PC display primary',
      hint: 'Keeps your PC monitor as the main screen and places the virtual display out of cursor reach.',
    },
    {
      value: 'extended_primary_isolated',
      label: 'Isolate — make virtual display primary',
      hint: 'Makes the virtual display the main screen so games open on the stream, placed out of cursor reach from your monitors.',
    },
  ];

  const CAPTURE: Choice[] = [
    { value: 'display', label: 'The display' },
    {
      value: 'window',
      label: 'The app’s window',
      hint: 'Captures only this app’s window. Falls back to the display while minimized, starting, or closed.',
    },
    {
      value: 'window_focus',
      label: 'The app’s window, or display when in background',
      hint: 'Captures this app’s window while focused, and shows the full display when you switch away.',
    },
  ];

  const CLOSED: Choice[] = [
    { value: 'display', label: 'Show the display' },
    { value: 'end', label: 'End the stream' },
  ];

  const FRAME: Choice[] = [
    { value: 'full', label: 'Full window' },
    {
      value: 'client',
      label: 'Game content only',
      hint: 'Crops the Windows title bar and borders. Custom in-game title bars remain visible.',
    },
  ];

  /** app_window.rs wants_window. */
  const streamsWindow = $derived(
    ['window', 'app', 'true', 'on', 'yes', '1', 'enabled', 'window_focus', 'focus'].includes(
      draft.text('capture-window').trim().toLowerCase(),
    ),
  );

  const ACTIVATION: Choice[] = [
    { value: 'verify_only', label: 'Only check that it’s on' },
    { value: 'ensure_active', label: 'Turn it on' },
    { value: 'ensure_primary', label: 'Turn it on and make it primary' },
    { value: 'ensure_only_display', label: 'Turn it on and the others off' },
    { value: 'disabled', label: 'Leave the monitors alone' },
  ];
</script>

{#snippet flag(key: FlagKey, label: string, hint?: string, disabled = false)}
  <Toggle {label} {hint} {disabled} bind:checked={() => draft.flag(key), (value) => draft.setFlag(key, value)} />
{/snippet}

<div class="display">
  <div class="toggles">
    {@render flag(
      'virtual-display-primary',
      'Make the virtual display primary',
      layoutSet
        ? 'Not used: Virtual display layout below is set, and its choice decides which screen is primary.'
        : 'The virtual display becomes the main screen beside your monitors, so this app opens on the stream. A device’s or client’s display choice comes first.',
      layoutSet,
    )}
    {@render flag(
      'use-app-identity',
      'Keep one display identity for this app',
      'Windows remembers the virtual display’s resolution and layout for this app.',
    )}
    {@render flag(
      'per-client-app-identity',
      'Keep a separate identity for each device',
      draft.flag('use-app-identity')
        ? 'Windows then remembers them for each device on its own.'
        : 'Not used: turn on Keep one display identity for this app first.',
      !draft.flag('use-app-identity'),
    )}
  </div>

  <div class="form-grid">
    <!-- One choice for virtual-display-mode and the virtual-display switch (display_session.rs). -->
    <Field label="Virtual display" id="{uid}-mode" hint={modeHint}>
      <select
        id="{uid}-mode"
        class="select"
        bind:value={() => modeChoice, (value) => draft.setVirtualDisplay(value)}
      >
        <option value="">Use the host setting</option>
        {#if modeChoice && !modeOptions.some((option) => option.value === modeChoice)}
          <option value={modeChoice}>Saved custom choice</option>
        {/if}
        {#each modeOptions as option (option.value)}
          <option value={option.value}>{option.label}</option>
        {/each}
      </select>
    </Field>
    <ChoiceField
      {draft}
      key="virtual-display-layout"
      label="Monitor layout while streaming"
      hint="How physical monitors behave while this app streams on a virtual display."
      options={LAYOUTS}
    />
    {#if layoutSet}
      <div class="layout-preview">
        <DisplayLayoutPreview
          value={draft.text('virtual-display-layout').trim()}
          onchange={(next) => draft.setText('virtual-display-layout', next)}
        />
      </div>
    {/if}
    <Field
      label="Display"
      id="{uid}-output"
      hint="Device ID or name of the physical monitor to stream. Leave empty to use the device or host setting."
    >
      <input
        id="{uid}-output"
        class="input mono"
        autocomplete="off"
        spellcheck="false"
        placeholder="Use the host setting"
        bind:value={() => draft.text('display-output'), (value) => draft.setText('display-output', value)}
      />
    </Field>
    <ChoiceField
      {draft}
      key="dd-configuration-option"
      label="Physical monitor action"
      hint="How Rubylight adjusts the physical monitor when not using a virtual display."
      options={ACTIVATION}
    />
    <ChoiceField
      {draft}
      key="capture-window"
      label="What to stream"
      hint="Capture the full display or only this app’s window. Per-device overrides take priority."
      options={CAPTURE}
    />
    {#if streamsWindow}
      <Field
        label="Window program"
        id="{uid}-window-exe"
        hint="Match windows from this executable name (useful when started by a launcher). Leave empty for any process started by the app."
      >
        <input
          id="{uid}-window-exe"
          class="input mono"
          autocomplete="off"
          spellcheck="false"
          placeholder="game.exe"
          bind:value={() => draft.text('capture-window-exe'), (value) => draft.setText('capture-window-exe', value)}
        />
      </Field>
      <Field label="Window title contains" id="{uid}-window-title" hint="Match windows whose title contains this text (case-insensitive). Leave empty for any title.">
        <input
          id="{uid}-window-title"
          class="input"
          autocomplete="off"
          placeholder="Any title"
          bind:value={() => draft.text('capture-window-title'), (value) => draft.setText('capture-window-title', value)}
        />
      </Field>
      <ChoiceField
        {draft}
        key="capture-window-closed"
        label="When the window closes"
        hint="Action to take if no matching window reopens within 5 seconds."
        options={CLOSED}
      />
      <ChoiceField
        {draft}
        key="capture-window-frame"
        label="Window frame"
        hint="Capture the full window including title bar and borders, or only the game content area."
        options={FRAME}
      />
    {/if}
    <NumberField
      {draft}
      key="scale-factor"
      label="Render scale"
      hint="Sets the streamed display resolution to this percentage of the stream resolution. 100 follows the device; other values override the device’s scale."
      placeholder="100"
      unit="%"
    />
  </div>
</div>

<style>
  .display {
    display: grid;
    gap: var(--space-5);
  }
  .toggles {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(min(100%, 280px), 1fr));
    gap: var(--space-4) var(--space-5);
  }
  .layout-preview {
    grid-column: 1 / -1;
    max-width: 520px;
  }
</style>
