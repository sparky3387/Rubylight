<script lang="ts">
  import { onMount, tick, untrack } from 'svelte';
  import Button from '../Button.svelte';
  import Field from '../Field.svelte';
  import Icon from '../Icon.svelte';
  import PageHeader from '../PageHeader.svelte';
  import Panel from '../Panel.svelte';
  import PathPicker from '../PathPicker.svelte';
  import BackgroundGameHint from '../BackgroundGameHint.svelte';
  import Toggle from '../Toggle.svelte';
  import CoverPicker from './CoverPicker.svelte';
  import GameStudioHeader from './GameStudioHeader.svelte';
  import { studioFacts } from './game-studio';
  import DetachedList from './DetachedList.svelte';
  import DisplaySettings from './DisplaySettings.svelte';
  import NumberField from './NumberField.svelte';
  import PrepCommands from './PrepCommands.svelte';
  import MenuCommands from './MenuCommands.svelte';
  import VideoSettings from './VideoSettings.svelte';
  import CouchSettings from './CouchSettings.svelte';
  import LosslessSettings from './LosslessSettings.svelte';
  import RadeonSettings from './RadeonSettings.svelte';
  import RtxSettings from './RtxSettings.svelte';
  import GameFiles from './GameFiles.svelte';
  import GameSettingsFiles from './GameSettingsFiles.svelte';
  import GameOverrides from './GameOverrides.svelte';
  import { gameOverrides } from './game-overrides';
  import DeviceOverrides from './DeviceOverrides.svelte';
  import PlayTogether from './PlayTogether.svelte';
  import DisclosureMeta from '../settings/DisclosureMeta.svelte';
  import { api, type App, type SessionStatus } from '../../lib/api';
  import { confirm, failed, notify } from '../../lib/feedback.svelte';
  import { session } from '../../lib/session.svelte';
  import { guardNavigation, link, query } from '../../lib/router.svelte';
  import { commandFor, coverKey } from '../../lib/paths';
  import { closeApp, confirmClose, coverPath, coverStyle, isRunningApp, launchApp, runningName } from './app';
  import { AppDraft, FLAGS, type FlagKey, type NumberKey } from './draft.svelte';
  import { LAUNCHER_NAMES, deleteMessage, launcherOf } from './selection.svelte';

  let {
    app,
    position,
    status,
    reordering = false,
    onsaved,
    onmove,
    ondeleted,
    onstatus,
  }: {
    /** Missing for a new app. */
    app?: App;
    /** Where the app sits in the library; null when it cannot move. */
    position: { index: number; count: number } | null;
    status: SessionStatus | null;
    /** An order change from the grid is still being saved. */
    reordering?: boolean;
    onsaved: (uuid: string, created: boolean) => Promise<void>;
    onmove: (uuid: string, delta: -1 | 1) => Promise<void>;
    ondeleted: (uuid: string) => void;
    onstatus: () => void;
  } = $props();

  const uid = $props.id();
  /** Where every app's behavior defaults are: All settings › Games, App behavior. */
  const APP_BEHAVIOR = '/settings/games#app-behavior';
  const draft = new AppDraft(untrack(() => app));

  let saving = $state(false);
  let attemptedSave = $state(false);
  /** 'launch', 'close', 'delete' or 'move' while a request is out. */
  let busy = $state('');

  const isNew = $derived(!draft.saved.uuid);
  const savedName = $derived(draft.saved.name.trim());
  const running = $derived(runningName(status));
  const isRunning = $derived(!isNew && isRunningApp(status, draft.saved));
  /** The launcher that starts this game, by the marks its sync or import left; null for the user's own programs. */
  const launcher = $derived(app ? launcherOf(app) : null);
  const launcherName = $derived(launcher ? LAUNCHER_NAMES[launcher] : '');
  /** The launcher that starts the game through its own command; a game folder's program starts itself. */
  const startedBy = $derived(launcher && launcher !== 'local' && launcher !== 'rom' ? launcherName : '');
  /** The sync that added this app and still owns it, by its launcher's name: saving makes the app the user's. */
  const syncName = $derived.by(() => {
    const sync = String(app?.['synced-by'] ?? '');
    if (sync === 'steam') return 'Steam';
    if (sync === 'playnite') return 'Playnite';
    if (sync === 'launcher') return launcher === 'local' ? 'game folder' : launcherName || 'launcher';
    return '';
  });
  const customized = $derived.by(() => {
    const radeonProfile = draft.text('radeon-profile').trim();
    return {
      prep: draft.prep.filter((row) => row.do.trim() || row.undo.trim()).length + (draft.flag('exclude-global-prep-cmd') ? 1 : 0),
      menu: draft.menu.filter((row) => row.name.trim() || row.cmd.trim() || row.undo.trim()).length + (draft.flag('exclude-global-menu-cmd') ? 1 : 0),
      behavior:
        (['elevated', 'auto-detach', 'wait-all', 'allow-client-commands', 'exclude-global-state-cmd', 'background-stream'] as FlagKey[])
          .filter((key) => draft.flag(key) !== FLAGS[key]).length +
        (draft.tristate('terminate-on-pause') !== '' ? 1 : 0) +
        (draft.number('exit-timeout') !== undefined ? 1 : 0),
      display:
        (['virtual-display-primary', 'use-app-identity', 'per-client-app-identity'] as FlagKey[])
          .filter((key) => draft.flag(key) !== FLAGS[key]).length +
        (draft.virtualDisplay() !== '' ? 1 : 0) +
        (['virtual-display-layout', 'display-output', 'dd-configuration-option', 'capture-window', 'capture-window-exe', 'capture-window-title', 'capture-window-closed', 'capture-window-frame'] as const)
          .filter((key) => draft.text(key).trim() !== '').length +
        (draft.number('scale-factor') !== undefined ? 1 : 0),
      video:
        (['prefer-10bit-sdr', 'native-pen-touch'] as const).filter((key) => draft.tristate(key) !== '').length +
        (['frame-generation-mode', 'gamepad'] as const).filter((key) => draft.text(key).trim() !== '').length +
        (draft.flag('gen1-framegen-fix') ? 1 : 0),
      couch:
        (['play-audio-on-pc', 'audio-night-mode', 'audio-headphone-surround', 'couch-menu'] as const).filter((key) => draft.tristate(key) !== '').length +
        (['couch-menu-open-with', 'couch-menu-controller-chord', 'couch-menu-keyboard-chord'] as const)
          .filter((key) => draft.text(key).trim() !== '').length +
        (['couch-menu-hold-ms', 'couch-menu-corner-hold-ms'] as const).filter((key) => draft.number(key) !== undefined).length,
      radeon: radeonProfile ? (radeonProfile.toLowerCase() === 'custom' ? Math.max(1, draft.radeon.filter((row) => row.id.trim() !== '').length) : 1) : 0,
      files: draft.files.filter((row) => row.path.trim() !== '').length,
      settingsFiles: draft.settingsFiles.filter((row) => row.value.trim() !== '').length,
      devices: draft.devices().length,
      lossless:
        (draft.flag('lossless-scaling-enabled') ? 1 : 0) +
        (draft.text('lossless-scaling-profile').trim() !== '' ? 1 : 0) +
        (draft.tristate('lossless-scaling-legacy-auto-detect') !== '' ? 1 : 0) +
        (['lossless-scaling-target-fps', 'lossless-scaling-rtss-limit', 'lossless-scaling-launch-delay'] as const)
          .filter((key) => draft.number(key) !== undefined).length,
      rtx:
        (draft.tristate('rtx-hdr') !== '' ? 1 : 0) +
        (draft.tristate('rtx-video') !== '' ? 1 : 0) +
        (['rtx-hdr-sdr-brightness', 'rtx-hdr-contrast', 'rtx-hdr-saturation', 'rtx-hdr-middle-gray', 'rtx-video-intensity', 'rtx-video-scale'] as const)
          .filter((key) => draft.number(key) !== undefined).length,
    };
  });

  // Follow a reload of the library while this form has no edits of its own.
  $effect(() => {
    const latest = app;
    untrack(() => {
      if (latest && !saving && !draft.changed && !draft.matches(latest)) draft.reset(latest);
    });
  });

  // Keep drafts until the user agrees to leave, including browser history and programmatic navigation.
  $effect(() => {
    if (!draft.changed) return;
    const beforeUnload = (event: BeforeUnloadEvent) => event.preventDefault();
    const unguard = guardNavigation(() => confirm({
      title: 'Discard changes?',
      message: `The changes you made to ${savedName || 'this app'} are not saved.`,
      confirm: 'Discard',
    }));
    window.addEventListener('beforeunload', beforeUnload);
    return () => {
      window.removeEventListener('beforeunload', beforeUnload);
      unguard();
    };
  });

  async function save(event: SubmitEvent) {
    event.preventDefault();
    attemptedSave = true;
    if (!draft.changed || draft.invalid || saving) return;
    saving = true;
    const record = draft.record();
    const created = !record.uuid;
    // A new cover for a Playnite game goes to Playnite too, or its sync
    // would bring back the old one.
    const playniteId = record['playnite-id'];
    const key = coverPath(record) !== coverPath(draft.saved) ? coverKey(coverPath(record)) : '';
    // Saving hands a synced game over to the user: its sync no longer renames or removes it.
    const handedOver = syncName;
    try {
      const result = await api.apps.save(record);
      const id = record.uuid ?? result.uuid;
      draft.markSaved({ ...record, uuid: id });
      attemptedSave = false;
      if (handedOver) notify(`Saved ${record.name.trim()}. The ${handedOver} sync keeps it as you saved it.`, 'info');
      if (typeof playniteId === 'string' && playniteId && key) {
        try {
          await api.playnite.setCover(playniteId, key);
        } catch (error) {
          failed('Setting the cover in Playnite failed', error);
        }
      }
      await onsaved(id, created);
    } catch (error) {
      failed('Saving the app failed', error, 'danger');
    } finally {
      saving = false;
    }
  }

  async function discard() {
    const name = savedName || draft.app.name.trim() || 'this app';
    const ok = await confirm({
      title: `Discard changes to ${name}?`,
      message: `Your unsaved edits to ${name} are lost. Rubylight keeps ${name} as it is saved now.`,
      confirm: 'Discard',
      danger: true,
    });
    if (!ok) return;
    attemptedSave = false;
    draft.reset(draft.saved);
  }

  // Panels holding a problem open themselves, so a collapsed panel never hides why Save is off.
  let behaviorOpen = $state(false);
  let couchOpen = $state(false);
  let displayOpen = $state(false);
  let losslessOpen = $state(false);
  let rtxOpen = $state(false);
  let menuOpen = $state(false);
  let radeonOpen = $state(false);
  let filesOpen = $state(false);
  let settingsFilesOpen = $state(false);
  let devicesOpen = $state(false);
  let overridesOpen = $state(query('edit') === 'overrides');
  let overridesVisited = $state(false);
  const overrides = $derived(gameOverrides(draft.app));
  // Read once for both the game and its per-device previews.
  let host = $state<Record<string, unknown> | null>(null);
  let hostError = $state('');
  async function loadHost() {
    hostError = '';
    try {
      host = await api.config.get();
    } catch (error) {
      hostError = error instanceof Error ? error.message : String(error);
    }
  }
  onMount(() => {
    void loadHost();
    if (overridesOpen) void tick().then(() => {
      const summary = formEl?.querySelector<HTMLElement>('#game-overrides > summary');
      summary?.focus({ preventScroll: true });
      summary?.scrollIntoView({ block: 'nearest' });
    });
  });
  // Once visited, retain invalid input text when the panel folds.
  $effect(() => { if (overridesOpen) overridesVisited = true; });
  let formEl = $state<HTMLFormElement>();
  const numberProblems = (...keys: NumberKey[]) => keys.filter((key) => draft.numberError(key) !== '').length;
  const behaviorProblems = $derived(numberProblems('exit-timeout'));
  const couchProblems = $derived(numberProblems('couch-menu-hold-ms', 'couch-menu-corner-hold-ms'));
  const displayProblems = $derived(numberProblems('scale-factor'));
  const losslessProblems = $derived(numberProblems('lossless-scaling-target-fps', 'lossless-scaling-rtss-limit', 'lossless-scaling-launch-delay'));
  const rtxProblems = $derived(numberProblems('rtx-hdr-sdr-brightness', 'rtx-hdr-contrast', 'rtx-hdr-saturation', 'rtx-hdr-middle-gray', 'rtx-video-intensity', 'rtx-video-scale'));
  const settingsFilesProblems = $derived((draft.settingsFilesError ? 1 : 0) + (draft.settingsRegistryError ? 1 : 0));
  const devicesProblems = $derived((draft.devicesError ? 1 : 0) + (Object.values(draft.cascadeInvalid).some(Boolean) ? 1 : 0));
  $effect(() => { if (behaviorProblems) behaviorOpen = true; });
  $effect(() => { if (couchProblems) couchOpen = true; });
  $effect(() => { if (displayProblems) displayOpen = true; });
  $effect(() => { if (losslessProblems) losslessOpen = true; });
  $effect(() => { if (rtxProblems) rtxOpen = true; });
  $effect(() => { if (draft.menuError) menuOpen = true; });
  $effect(() => { if (draft.radeonError) radeonOpen = true; });
  $effect(() => { if (draft.filesError) filesOpen = true; });
  $effect(() => { if (settingsFilesProblems) settingsFilesOpen = true; });
  $effect(() => { if (devicesProblems) devicesOpen = true; });

  /** Open every panel with a problem and bring the first one into view. */
  async function reviewProblems() {
    if (draft.gameOverrideInvalid) overridesOpen = true;
    if (draft.menuError) menuOpen = true;
    if (draft.radeonError) radeonOpen = true;
    if (draft.filesError) filesOpen = true;
    if (settingsFilesProblems) settingsFilesOpen = true;
    if (devicesProblems) devicesOpen = true;
    if (behaviorProblems) behaviorOpen = true;
    if (couchProblems) couchOpen = true;
    if (displayProblems) displayOpen = true;
    if (losslessProblems) losslessOpen = true;
    if (rtxProblems) rtxOpen = true;
    await tick();
    const target = formEl?.querySelector<HTMLElement>('.error, [aria-invalid="true"]');
    // A field may be inside a second, collapsed group of stream settings.
    for (let fold = target?.closest('details'); fold; fold = fold.parentElement?.closest('details')) {
      fold.open = true;
    }
    target?.scrollIntoView({ block: 'center' });
    formEl?.querySelector<HTMLElement>('input[aria-invalid="true"], select[aria-invalid="true"], textarea[aria-invalid="true"]')?.focus({ preventScroll: true });
  }

  /** Brings the Cover panel into view and puts the keyboard on its first control. */
  function editCover() {
    const panel = document.getElementById('cover');
    panel?.scrollIntoView({ block: 'center' });
    panel?.querySelector<HTMLElement>('button, input, [href]')?.focus({ preventScroll: true });
  }

  async function launch() {
    busy = 'launch';
    await launchApp(draft.saved);
    busy = '';
    onstatus();
  }

  async function close() {
    if (!(await confirmClose(running))) return;
    busy = 'close';
    await closeApp(running);
    busy = '';
    onstatus();
  }

  async function remove() {
    const id = draft.saved.uuid;
    if (!id) return;
    const name = savedName || 'this app';
    const ok = await confirm({
      title: `Delete ${name}?`,
      message: deleteMessage(draft.saved),
      confirm: 'Delete',
      danger: true,
    });
    if (!ok) return;
    busy = 'delete';
    try {
      await api.apps.remove(id);
      draft.reset(draft.saved);
      ondeleted(id);
    } catch (error) {
      failed('Deleting the app failed', error, 'danger');
    } finally {
      busy = '';
    }
  }

  async function move(delta: -1 | 1) {
    const id = draft.saved.uuid;
    if (!id || reordering || busy === 'move') return;
    busy = 'move';
    await onmove(id, delta);
    busy = '';
  }
</script>

{#snippet flag(key: FlagKey, label: string, hint?: string)}
  <Toggle {label} {hint} bind:checked={() => draft.flag(key), (value) => draft.setFlag(key, value)} />
{/snippet}

{#snippet foldMeta(count: number, invalid = 0)}
  {#if count > 0 || invalid > 0}<DisclosureMeta customized={count} invalid={invalid} />{/if}
{/snippet}

<div class="editor">
  <a class="back" href="/library" use:link>
    <span class="back-icon"><Icon name="chevron" size={16} /></span>
    Games
  </a>

  {#if isNew}
    <PageHeader title="New app" subtitle="Give it a name and the command to run, then save." />
  {:else}
    <GameStudioHeader
      name={savedName || 'Unnamed app'}
      uuid={draft.saved.uuid}
      cover={coverPath(draft.saved)}
      coverStyle={coverStyle(draft.saved)}
      launcher={launcherName}
      status={isRunning ? (status?.paused ? 'paused' : 'running') : null}
      facts={studioFacts(draft.saved)}
    >
      {#snippet actions()}
        {#if isRunning}
          <Button variant="danger" icon="power" busy={busy === 'close'} disabled={busy !== '' && busy !== 'close'} onclick={close}>
            Quit game
          </Button>
        {:else}
          <Button
            variant="primary"
            icon="play"
            busy={busy === 'launch'}
            disabled={running !== '' || busy !== ''}
            title={running ? `Quit ${running} first` : draft.changed ? 'Starts on this PC with the saved settings' : 'Starts on this PC (does not start a stream)'}
            onclick={launch}
          >
            Start on PC
          </Button>
        {/if}
        <Button icon="image" onclick={editCover}>Edit cover</Button>
      {/snippet}
      {#snippet aside()}
        {#if position}
          <span class="position num" role="status">{reordering ? 'Saving the library order…' : `${position.index + 1} of ${position.count}`}</span>
          <Button size="sm" disabled={position.index === 0 || busy === 'move' || reordering} onclick={() => move(-1)}>
            Move earlier
          </Button>
          <Button
            size="sm"
            disabled={position.index >= position.count - 1 || busy === 'move' || reordering}
            onclick={() => move(1)}
          >
            Move later
          </Button>
        {/if}
      {/snippet}
    </GameStudioHeader>
  {/if}


  <form class="sections" bind:this={formEl} onsubmit={save} aria-label={isNew ? 'New app' : `Edit ${savedName}`}>
    <Panel collapsible id="game-overrides" title="Stream overrides" description={overrides.label} bind:open={overridesOpen}>
      {#if overridesOpen || overridesVisited}
        <GameOverrides {draft} {overrides} {host} {hostError} {loadHost} />
      {/if}
    </Panel>
    <div class="top">
      <Panel title="General">
        <div class="fields">
          <Field
            label="Name"
            id="{uid}-name"
            error={draft.nameMissing && (draft.changed || attemptedSave) ? 'Enter a name.' : undefined}
          >
            <input id="{uid}-name" class="input" autocomplete="off" required bind:value={draft.app.name} />
          </Field>
          <Field
            label="Program or command"
            id="{uid}-cmd"
            hint={startedBy
              ? `Started by ${startedBy}. A command of your own replaces that.`
              : 'Browse for a program, or leave this empty to stream the Desktop.'}
          >
            <PathPicker kind="executable" value={draft.app.cmd} onpick={(path) => (draft.app.cmd = commandFor(path))}>
              <input
                id="{uid}-cmd"
                class="input mono"
                autocomplete="off"
                spellcheck="false"
                bind:value={draft.app.cmd}
              />
            </PathPicker>
          </Field>
          <details class="launch-options"><summary>More launch options</summary>
          <Field label="Working directory" id="{uid}-dir" hint="Empty uses the program’s folder.">
            <PathPicker
              kind="directory"
              value={draft.app['working-dir']}
              onpick={(path) => (draft.app['working-dir'] = path)}
            >
              <input
                id="{uid}-dir"
                class="input mono"
                autocomplete="off"
                spellcheck="false"
                bind:value={draft.app['working-dir']}
              />
            </PathPicker>
          </Field>
          <DetachedList id="{uid}-detached" bind:rows={draft.detached} />
          </details>
        </div>
      </Panel>

      <Panel id="cover" title="Cover">
        <CoverPicker {draft} />
      </Panel>
    </div>

    {#if draft.saved.uuid}
      <PlayTogether uuid={draft.saved.uuid} {draft} />
    {/if}

    <div class="more">
    <section class="more-group" aria-labelledby="{uid}-stream-group">
      <h2 class="group-heading" id="{uid}-stream-group">Stream &amp; display</h2>
      <div class="group-list">
        <Panel collapsible bind:open={displayOpen} title="Display" description="Virtual display, monitor choice and window capture for this app.">
          {#snippet facts()}{@render foldMeta(customized.display, displayProblems)}{/snippet}
          <DisplaySettings {draft} />
        </Panel>

        <Panel collapsible title="Video and input" description="Color depth, frame pacing and input handling.">
          {#snippet facts()}{@render foldMeta(customized.video)}{/snippet}
          <VideoSettings {draft} />
        </Panel>

        <Panel collapsible bind:open={couchOpen} title="Sound and couch menu" description="Night mode, headphone surround and the couch menu for this app, in place of the host's.">
          {#snippet facts()}{@render foldMeta(customized.couch, couchProblems)}{/snippet}
          <CouchSettings {draft} />
        </Panel>

        <Panel collapsible bind:open={devicesOpen} title="Per device" description="This game’s settings on one device: stream preset, frame limit, what to stream, driver preset and game files.">
          {#snippet facts()}{@render foldMeta(customized.devices, devicesProblems)}{/snippet}
          <DeviceOverrides {draft} {host} {hostError} {loadHost} />
        </Panel>
      </div>
    </section>

    <section class="more-group" aria-labelledby="{uid}-advanced-group">
      <h2 class="group-heading" id="{uid}-advanced-group">Commands &amp; advanced</h2>
      <div class="group-list">
        <Panel collapsible bind:open={behaviorOpen} title="Behavior" description="How the PC manages this app’s lifecycle and commands.">
          {#snippet facts()}{@render foldMeta(customized.behavior, behaviorProblems)}{/snippet}
          <div class="toggles">
            {@render flag('elevated', 'Run as administrator', 'Grants administrator rights to this app and its detached commands.')}
            {@render flag(
              'auto-detach',
              'Keep streaming after launcher exits',
              'Keeps the stream open when a game launcher exits within 5 seconds after starting the game.',
            )}
            {@render flag(
              'wait-all',
              'Wait for all app processes',
              'Treats the app as running until every process it launched exits.',
            )}
            {@render flag(
              'allow-client-commands',
              'Run device connect and disconnect commands',
              'Runs each device’s connect and disconnect commands. Turning this off also hides PC commands from the stream menu while this app runs.',
            )}
            {@render flag(
              'exclude-global-state-cmd',
              'Skip global pause and resume commands',
              'Skips the host-wide pause and resume commands configured in Settings.',
            )}
            <div class="background-game">
              {@render flag('background-stream', 'Stream in the background', 'Play this game while someone uses the PC.')}
              <p class="note"><BackgroundGameHint /></p>
            </div>
          </div>
          <div class="form-grid behaviour-numbers">
            <Field label="Close app on disconnect" id="{uid}-terminate">
              <select
                id="{uid}-terminate"
                class="select"
                aria-describedby="{uid}-terminate-hint"
                bind:value={() => draft.tristate('terminate-on-pause'), (value) => draft.setTristate('terminate-on-pause', value)}
              >
                <option value="">Use global default</option>
                <option value="on">On</option>
                <option value="off">Off</option>
              </select>
              <p class="hint" id="{uid}-terminate-hint">
                On closes this game when the last device disconnects (unsaved progress may be lost). Off keeps it running to
                resume later. Global default:
                <a href={APP_BEHAVIOR} use:link>All settings › Games</a>.
              </p>
            </Field>
            <NumberField
              {draft}
              key="exit-timeout"
              label="App shutdown timeout"
              hint="Seconds the app gets to exit cleanly before Rubylight forces it closed (0 to 300; 0 closes immediately). Empty uses the global default under All settings › Games › App behavior."
              placeholder="Default"
              unit="s"
            />
          </div>
        </Panel>

        <Panel collapsible title="Preparation commands" description="Run before the app starts. Cleanup commands run after it closes.">
          {#snippet facts()}{@render foldMeta(customized.prep)}{/snippet}
          <div class="prep">
            <PrepCommands id="{uid}-prep" bind:rows={draft.prep} />
            <p class="note">
              Commands can use <code>$(SUNSHINE_APP_NAME)</code>, <code>$(SUNSHINE_CLIENT_WIDTH)</code>,
              <code>$(SUNSHINE_CLIENT_HEIGHT)</code>, <code>$(SUNSHINE_CLIENT_FPS)</code> and
              <code>$(SUNSHINE_CLIENT_HDR)</code>.
            </p>
            <Toggle
              label="Skip the global preparation commands"
              hint="The ones set in Settings."
              bind:checked={() => draft.flag('exclude-global-prep-cmd'),
              (value) => draft.setFlag('exclude-global-prep-cmd', value)}
            />
          </div>
        </Panel>

        <Panel
          collapsible
          bind:open={menuOpen}
          title="Stream menu commands"
          description="Commands devices can run on this PC from their stream menu and the host menu while this app runs. Each undo runs when the app closes, if its command ran."
        >
          {#snippet facts()}{@render foldMeta(customized.menu, draft.menuError ? 1 : 0)}{/snippet}
          <div class="prep">
            <MenuCommands id="{uid}-menu" bind:rows={draft.menu} error={draft.menuError} />
            <p class="note">
              Only devices with the PC commands permission see them, after the PC commands set in Settings.
              Commands can use the same <code>$(SUNSHINE_…)</code> variables as preparation commands.
            </p>
            <Toggle
              label="Hide the PC commands from Settings"
              hint="While this app runs, devices see only its own commands."
              bind:checked={() => draft.flag('exclude-global-menu-cmd'),
              (value) => draft.setFlag('exclude-global-menu-cmd', value)}
            />
          </div>
        </Panel>

        <Panel collapsible bind:open={radeonOpen} title="Graphics driver" description="Driver settings for this game, applied when it starts and put back when the session ends.">
          {#snippet facts()}{@render foldMeta(customized.radeon, draft.radeonError ? 1 : 0)}{/snippet}
          <RadeonSettings {draft} />
        </Panel>

        <Panel collapsible bind:open={filesOpen} title="Managed game files" description="Keys in the game’s own settings files, set for a stream and put back when the session ends.">
          {#snippet facts()}{@render foldMeta(customized.files, draft.filesError ? 1 : 0)}{/snippet}
          <GameFiles id="{uid}-files" bind:rows={draft.files} />
        </Panel>

        <Panel collapsible bind:open={settingsFilesOpen} title="Game settings per device" description="The game’s own settings files, kept for each device: a TV and a handheld each keep their resolution and quality.">
          {#snippet facts()}{@render foldMeta(customized.settingsFiles, settingsFilesProblems)}{/snippet}
          <GameSettingsFiles {draft} id="{uid}-settings-files" />
        </Panel>

        <Panel collapsible bind:open={losslessOpen} title="Lossless Scaling" description="Upscaling and frame generation by Lossless Scaling while the app runs.">
          {#snippet facts()}{@render foldMeta(customized.lossless, losslessProblems)}{/snippet}
          <LosslessSettings {draft} />
        </Panel>

        {#if session.metadata?.nvidia_enhancements?.component.nvidia_gpu || session.metadata?.nvidia_enhancements?.component.installed}
          <Panel collapsible bind:open={rtxOpen} title="NVIDIA image enhancement" description="RTX HDR and RTX Video enhancement for this app’s streams.">
            {#snippet facts()}{@render foldMeta(customized.rtx, rtxProblems)}{/snippet}
            <RtxSettings {draft} offered={session.metadata.nvidia_enhancements} />
          </Panel>
        {/if}
      </div>
    </section>
    </div>

    {#if !isNew}
      <!-- What happens to the game itself sits in the page; the bar below is only for unsaved changes. -->
      <div class="game-actions">
        {#if isRunning}
          <Button variant="danger" icon="power" busy={busy === 'close'} onclick={close}>Quit game</Button>
        {:else}
          <Button
            icon="play"
            busy={busy === 'launch'}
            disabled={running !== '' || busy !== ''}
            title={running
              ? `Quit ${running} first`
              : draft.changed
                ? 'Starts it with the saved settings'
                : undefined}
            onclick={launch}
          >
            Launch on PC
          </Button>
        {/if}
        <Button variant="danger" icon="trash" busy={busy === 'delete'} disabled={saving} onclick={remove}>
          Delete
        </Button>
      </div>
    {/if}

    <p class="visually-hidden" role="status">{draft.changed ? 'This page has unsaved changes.' : ''}</p>
    <!-- Nothing to save, no bar: it floats over the page only while a change waits. A new app keeps it in place. -->
    {#if draft.changed || isNew}
      <footer class="bar" class:dirty={draft.changed}>
        <Button type="submit" variant="primary" busy={saving} disabled={!draft.changed || draft.invalid}>Save</Button>
        <Button disabled={!draft.changed || saving} onclick={discard}>Discard</Button>
        {#if draft.invalid && (draft.changed || !isNew || attemptedSave)}
          <span class="status problem" role="alert">{draft.problems.length} {draft.problems.length === 1 ? 'problem' : 'problems'} — <button type="button" class="review" onclick={reviewProblems}>Review</button></span>
        {:else if draft.changed}<span class="status muted">Unsaved changes</span>
        {:else if isNew}<span class="status muted">Enter a name to save.</span>{/if}
      </footer>
    {/if}
  </form>
</div>

<style>
  .launch-options > :global(.field), .launch-options > :global(.detached) { margin-top: var(--space-4); }
  .editor {
    display: grid;
    gap: var(--space-4);
    min-width: 0;
  }
  .back {
    justify-self: start;
    min-height: var(--control-height);
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
    font-size: var(--text-sm);
    color: var(--ink-2);
    text-decoration: none;
  }
  .back:hover {
    color: var(--ink);
    text-decoration: underline;
  }
  .back-icon {
    display: inline-flex;
    transform: rotate(180deg);
  }
  .position {
    color: var(--muted);
    font-size: var(--text-xs);
    margin-inline-end: 2px;
  }
  .sections :global(#game-overrides > summary) { scroll-margin-block-start: calc(var(--bar-height) + var(--space-3)); }
  .sections {
    display: grid;
    gap: var(--space-4);
    min-width: 0;
  }
  .top {
    display: grid;
    grid-template-columns: minmax(0, 1fr) minmax(280px, 340px);
    gap: var(--space-4);
    align-items: start;
  }
  /* The folded sections sit calmly on the neutral surface with subtle hairline dividers. */
  .more {
    display: grid;
    gap: var(--space-5);
    min-width: 0;
    margin-top: var(--space-2);
  }
  .more-group {
    display: grid;
    gap: var(--space-2);
    min-width: 0;
  }
  .group-heading {
    font-size: var(--text-xs);
    font-weight: var(--weight-semibold);
    letter-spacing: var(--tracking-label);
    text-transform: uppercase;
    color: var(--muted);
    padding-bottom: var(--space-1);
  }
  .group-list {
    display: grid;
    border-top: 1px solid var(--line);
    min-width: 0;
  }
  .group-list :global(.disclosure.card) {
    background: transparent;
    border: 0;
    border-bottom: 1px solid var(--line);
    border-radius: 0;
  }
  .group-list :global(.disclosure.card > summary) {
    padding-inline: var(--space-2);
    margin-inline: calc(-1 * var(--space-2));
    border-radius: var(--radius);
  }
  .group-list :global(.disclosure.card[open] > summary) {
    border-bottom-color: transparent;
    border-radius: var(--radius);
  }
  .group-list :global(.disclosure.card > .padded) {
    padding: var(--space-2) 0 var(--space-5);
  }
  .fields {
    display: grid;
    gap: var(--space-4);
  }
  .toggles {
    display: grid;
    align-items: start;
    grid-template-columns: repeat(auto-fit, minmax(min(100%, 280px), 1fr));
    gap: var(--space-4) var(--space-5);
  }
  .background-game .note {
    /* Align the link with the switch hint while keeping it outside the label. */
    margin-inline-start: calc(var(--space-6) + var(--space-2) + var(--space-3));
    margin-block-start: var(--space-1);
  }
  .behaviour-numbers {
    margin-top: var(--space-5);
  }
  .prep {
    display: grid;
    gap: var(--space-4);
  }
  .hint {
    font-size: var(--text-xs);
    color: var(--muted);
    line-height: 1.45;
  }
  .note {
    font-size: var(--text-xs);
    color: var(--muted);
    line-height: 1.45;
  }
  .note code {
    color: var(--ink-2);
  }
  .game-actions {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    flex-wrap: wrap;
    padding-block: var(--space-2);
  }
  .bar {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    flex-wrap: wrap;
    padding: var(--space-3) var(--space-4);
    border: 1px solid var(--line);
    border-radius: var(--radius-lg);
    background: var(--panel);
  }
  .bar.dirty {
    position: sticky;
    bottom: var(--space-3);
    z-index: var(--z-bar);
    border-color: var(--line-strong);
    background: var(--panel-raised);
    box-shadow: var(--shadow-pop);
  }
  .status {
    font-size: var(--text-xs);
    margin-inline-start: var(--space-1);
  }
  .problem {
    color: var(--danger);
    font-weight: var(--weight-medium);
  }
  .review {
    border: 0;
    background: none;
    padding: 0;
    color: inherit;
    font: inherit;
    font-weight: var(--weight-semibold);
    text-decoration: underline;
    cursor: pointer;
  }
  @media (max-width: 900px) {
    .top {
      grid-template-columns: minmax(0, 1fr);
    }
  }
  @media (max-width: 520px) {
    .bar,
    .game-actions {
      padding: var(--space-3);
    }
    .bar.dirty {
      bottom: var(--space-2);
    }
  }
</style>
