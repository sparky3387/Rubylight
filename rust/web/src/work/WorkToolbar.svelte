<script lang="ts">
  import { onMount } from 'svelte';
  import Badge from '../components/Badge.svelte';
  import Icon from '../components/Icon.svelte';
  import {
    INPUT_RELEASE_SHORTCUT_LABEL,
    formatRemainingGrant,
    type EffectiveWorkCapabilities,
    type WorkDisplayTarget,
    type WorkIndicators,
    type WorkPresentationTarget,
    type WorkRole,
    type WorkTheme,
  } from '../lib/webrtc/work';

  let {
    visible = true,
    pinned = false,
    hostName,
    role,
    generation,
    remainingGrantSec,
    capabilities,
    indicators,
    displays = [],
    activeDisplayId = null,
    presentations = [],
    activePresentationId = null,
    switchingPresentation = false,
    muted = false,
    audioBlocked = false,
    volume = 1,
    fullscreen = false,
    canFullscreen = false,
    theme = 'system',
    clipboardOpen = false,
    clipboardUnread = false,
    filesOpen = false,
    activeTransferCount = 0,
    displayOpen = false,
    audienceOpen = false,
    diagnosticsOpen = false,
    height = $bindable(0),
    onhold,
    onreleaseinput,
    onswitchdisplay,
    ontoggledisplay,
    onswitchpresentation,
    ontogglemute,
    onresumeaudio,
    onvolumechange,
    ontogglemic,
    ontoggleclipboard,
    onclipboardpaste,
    onclipboardcopy,
    ontogglefiles,
    onfiletransfer,
    onhandoff,
    ontoggleaudience,
    ontogglediagnostics,
    ontogglefullscreen,
    ontogglepin,
    onthemechange,
    ondisconnect,
    onrestart,
    onend,
  }: {
    visible?: boolean;
    pinned?: boolean;
    hostName: string;
    role: WorkRole;
    generation: number;
    remainingGrantSec: number;
    capabilities: EffectiveWorkCapabilities;
    indicators: WorkIndicators;
    displays?: WorkDisplayTarget[];
    activeDisplayId?: string | null;
    presentations?: WorkPresentationTarget[];
    activePresentationId?: string | null;
    switchingPresentation?: boolean;
    muted?: boolean;
    audioBlocked?: boolean;
    volume?: number;
    fullscreen?: boolean;
    canFullscreen?: boolean;
    theme?: WorkTheme;
    clipboardOpen?: boolean;
    clipboardUnread?: boolean;
    filesOpen?: boolean;
    activeTransferCount?: number;
    displayOpen?: boolean;
    audienceOpen?: boolean;
    diagnosticsOpen?: boolean;
    height?: number;
    onhold?: (held: boolean) => void;
    onreleaseinput: () => void;
    onswitchdisplay: (displayId: string) => void;
    ontoggledisplay?: () => void;
    onswitchpresentation: (presentationId: string) => void;
    ontogglemute: () => void;
    onresumeaudio?: () => void;
    onvolumechange?: (nextVolume: number) => void;
    ontogglemic: () => void;
    ontoggleclipboard?: () => void;
    onclipboardpaste?: () => void;
    onclipboardcopy?: () => void;
    ontogglefiles?: () => void;
    onfiletransfer?: () => void;
    onhandoff: () => void;
    ontoggleaudience: () => void;
    ontogglediagnostics: () => void;
    ontogglefullscreen: () => void;
    ontogglepin: () => void;
    onthemechange: (next: WorkTheme) => void;
    ondisconnect: () => void;
    onrestart: () => void;
    onend: () => void;
  } = $props();

  const idPrefix = $props.id();
  const displaySelectId = `${idPrefix}-display`;
  const presSelectId = `${idPrefix}-pres`;
  const volumeSliderId = `${idPrefix}-volume`;
  const overflowMenuId = `${idPrefix}-overflow`;

  let compactViewport = $state(false);
  let narrowViewport = $state(false);
  let overflowOpen = $state(false);
  let toolbarEl = $state<HTMLDivElement>();

  const nearExpiry = $derived(remainingGrantSec > 0 && remainingGrantSec <= 180);
  const canClipboard = $derived(capabilities.clipboardRead || capabilities.clipboardWrite);
  const canFiles = $derived(capabilities.filesRead || capabilities.filesWrite);
  const showHandoff = $derived(capabilities.handoff);
  const handoffLabel = $derived(role === 'controller' ? 'Hand off control' : 'Continue here');
  const effectiveVolumePct = $derived(muted ? 0 : Math.round(Math.max(0, Math.min(1, volume)) * 100));
  const currentDisplay = $derived(displays.find((d) => d.id === activeDisplayId) ?? displays[0] ?? null);
  const overflowHasActiveDrawer = $derived(displayOpen || audienceOpen || diagnosticsOpen);

  function setOverflowOpen(next: boolean) {
    overflowOpen = next;
    onhold?.(next);
  }

  function closeOverflow() {
    if (overflowOpen) {
      setOverflowOpen(false);
    }
  }

  function runOverflowAction(action: () => void) {
    closeOverflow();
    action();
  }

  function cycleTheme() {
    const next: WorkTheme = theme === 'system' ? 'light' : theme === 'light' ? 'dark' : 'system';
    onthemechange(next);
  }

  function handlePresentationChange(event: Event & { currentTarget: HTMLSelectElement }) {
    const nextId = event.currentTarget.value;
    closeOverflow();
    onswitchpresentation(nextId);
    // Keep DOM select synchronized with controlled prop until authoritative host confirmation.
    event.currentTarget.value = activePresentationId ?? presentations[0]?.id ?? '';
  }

  function handleDisplayChange(event: Event & { currentTarget: HTMLSelectElement }) {
    const nextId = event.currentTarget.value;
    onswitchdisplay(nextId);
    event.currentTarget.value = activeDisplayId ?? displays[0]?.id ?? '';
  }

  function handleClipboardClick() {
    closeOverflow();
    if (ontoggleclipboard) ontoggleclipboard();
    else if (capabilities.clipboardWrite && onclipboardpaste) onclipboardpaste();
    else if (capabilities.clipboardRead && onclipboardcopy) onclipboardcopy();
  }

  function handleFilesClick() {
    closeOverflow();
    if (ontogglefiles) ontogglefiles();
    else onfiletransfer?.();
  }

  function handleAudioClick() {
    if (audioBlocked && onresumeaudio) {
      onresumeaudio();
      return;
    }
    ontogglemute();
  }

  $effect(() => {
    if (!compactViewport && overflowOpen) {
      overflowOpen = false;
    }
  });

  $effect(() => {
    if (!visible && !pinned && overflowOpen) {
      overflowOpen = false;
    }
  });

  onMount(() => {
    if (typeof window === 'undefined' || typeof window.matchMedia !== 'function') return;
    const compactMq = window.matchMedia('(max-width: 1024px)');
    const narrowMq = window.matchMedia('(max-width: 599px)');
    const syncViewport = () => {
      compactViewport = compactMq.matches;
      narrowViewport = narrowMq.matches;
    };
    syncViewport();
    compactMq.addEventListener('change', syncViewport);
    narrowMq.addEventListener('change', syncViewport);

    const onWindowPointerDown = (event: PointerEvent) => {
      if (!overflowOpen) return;
      const target = event.target as Node | null;
      if (target && toolbarEl?.contains(target)) return;
      closeOverflow();
    };
    const onWindowKeyDown = (event: KeyboardEvent) => {
      if (overflowOpen && event.key === 'Escape') {
        event.preventDefault();
        closeOverflow();
      }
    };
    window.addEventListener('pointerdown', onWindowPointerDown, true);
    window.addEventListener('keydown', onWindowKeyDown, true);

    return () => {
      compactMq.removeEventListener('change', syncViewport);
      narrowMq.removeEventListener('change', syncViewport);
      window.removeEventListener('pointerdown', onWindowPointerDown, true);
      window.removeEventListener('keydown', onWindowKeyDown, true);
    };
  });
</script>

<div
  class="toolbar-shell"
  class:hidden={!visible && !pinned}
  class:compact={compactViewport}
  class:narrow={narrowViewport}
  role="toolbar"
  tabindex="-1"
  aria-label="Workstation controls"
  bind:this={toolbarEl}
  bind:clientHeight={height}
  onpointerenter={() => onhold?.(true)}
  onpointerleave={() => {
    if (!overflowOpen) onhold?.(false);
  }}
  onfocusin={() => onhold?.(true)}
  onfocusout={() => {
    if (!overflowOpen) onhold?.(false);
  }}
>
  <div class="bar-row meta-row">
    <div class="group identity">
      <span class="host-name"><bdi>{hostName}</bdi></span>
      <Badge tone={role === 'controller' ? 'accent' : 'neutral'}>
        {role === 'controller' ? 'Controller' : 'View only'}
      </Badge>
      <Badge tone="neutral">Gen {generation}</Badge>
      {#if role === 'controller'}
        <span class="capture-slot">
          <Badge tone={indicators.inputCaptured ? 'accent' : 'neutral'}>
            {indicators.inputCaptured ? 'Input captured' : 'Local input'}
          </Badge>
        </span>
      {/if}
      {#if indicators.recordingActive}
        <Badge tone="danger">Recording</Badge>
      {/if}
      {#if indicators.microphoneActive}
        <Badge tone="warn">Mic live</Badge>
      {/if}
      {#if indicators.sharingDesktop}
        <Badge tone="warn">Sharing desktop</Badge>
      {/if}
      {#if indicators.viewerCount > 0}
        <Badge tone="accent">
          {indicators.viewerCount} {indicators.viewerCount === 1 ? 'viewer' : 'viewers'}
        </Badge>
      {/if}
      {#if nearExpiry}
        <Badge tone="warn">{formatRemainingGrant(remainingGrantSec)}</Badge>
      {/if}
    </div>

    {#if !compactViewport}
      <div class="group session">
        <button
          type="button"
          class="tool-btn"
          class:active={diagnosticsOpen}
          aria-pressed={diagnosticsOpen}
          onclick={ontogglediagnostics}
        >
          <Icon name="stats" size={16} />
          <span>Diagnostics</span>
        </button>

        {#if canFullscreen}
          <button type="button" class="tool-btn" aria-pressed={fullscreen} onclick={ontogglefullscreen}>
            <Icon name="fullscreen" size={16} />
            <span>{fullscreen ? 'Exit full screen' : 'Full screen'}</span>
          </button>
        {/if}

        <button type="button" class="tool-btn" aria-pressed={pinned} onclick={ontogglepin} title="Keep toolbar visible">
          <span>{pinned ? 'Pinned' : 'Auto-hide'}</span>
        </button>

        <button type="button" class="tool-btn icon-only" onclick={cycleTheme} title="Switch light or dark theme">
          <Icon name={theme === 'light' ? 'sun' : 'moon'} size={16} />
          <span class="visually-hidden">Theme: {theme}</span>
        </button>

        <span class="bar-divider" aria-hidden="true"></span>

        {#if showHandoff}
          <button type="button" class="tool-btn primary" onclick={onhandoff}>
            <Icon name="monitor" size={16} />
            <span>{handoffLabel}</span>
          </button>
        {/if}

        <button type="button" class="tool-btn" onclick={ondisconnect} title="Disconnect and leave work running">
          <Icon name="signout" size={16} />
          <span>Disconnect</span>
        </button>

        {#if capabilities.restartWorkstation}
          <button type="button" class="tool-btn" onclick={onrestart} title="Restart workstation only (never reboots PC)">
            <Icon name="refresh" size={16} />
            <span>Restart workstation</span>
          </button>
        {/if}

        {#if capabilities.endWorkstation}
          <button type="button" class="tool-btn danger" onclick={onend} title="Sign out and close all workstation apps">
            <Icon name="power" size={16} />
            <span>End workstation</span>
          </button>
        {/if}
      </div>
    {:else if !narrowViewport}
      <div class="group session">
        <button type="button" class="tool-btn" onclick={ondisconnect} title="Disconnect and leave work running">
          <Icon name="signout" size={16} />
          <span>Disconnect</span>
        </button>

        <button
          type="button"
          class="tool-btn"
          class:active={overflowOpen || overflowHasActiveDrawer}
          aria-expanded={overflowOpen}
          aria-haspopup="true"
          aria-controls={overflowMenuId}
          aria-label="More controls"
          onclick={() => setOverflowOpen(!overflowOpen)}
        >
          <Icon name="menu" size={16} />
          <span>More</span>
        </button>
      </div>
    {/if}
  </div>

  <div class="bar-row controls-row">
    <div class="group controls">
      <button
        type="button"
        class="tool-btn accent-outline"
        class:active={indicators.inputCaptured}
        aria-label={`Release input (${INPUT_RELEASE_SHORTCUT_LABEL})`}
        title={`Release local keyboard and pointer (${INPUT_RELEASE_SHORTCUT_LABEL})`}
        onclick={() => {
          closeOverflow();
          onreleaseinput();
        }}
      >
        <Icon name="lock" size={16} />
        <span>Release input</span>
        {#if !narrowViewport}
          <kbd>{INPUT_RELEASE_SHORTCUT_LABEL}</kbd>
        {/if}
      </button>

      {#if narrowViewport}
        <button
          type="button"
          class="tool-btn"
          onclick={() => {
            closeOverflow();
            ondisconnect();
          }}
          title="Disconnect and leave work running"
        >
          <Icon name="signout" size={16} />
          <span>Disconnect</span>
        </button>
      {/if}

      {#if !compactViewport && displays.length > 1 && role === 'controller'}
        <label class="visually-hidden" for={displaySelectId}>Workstation display</label>
        <select
          id={displaySelectId}
          class="tool-select"
          aria-label="Workstation display"
          value={activeDisplayId ?? displays[0]?.id ?? ''}
          onchange={handleDisplayChange}
        >
          {#each displays as d (d.id)}
            <option value={d.id}>{d.label} ({d.width}×{d.height})</option>
          {/each}
        </select>
      {/if}

      {#if !compactViewport && displays.length > 0 && role === 'controller' && ontoggledisplay}
        <button
          type="button"
          class="tool-btn"
          class:active={displayOpen}
          aria-pressed={displayOpen}
          title="Configure workstation display resolution, DPI scale and orientation"
          onclick={ontoggledisplay}
        >
          <Icon name="monitor" size={16} />
          <span>
            {currentDisplay
              ? `${currentDisplay.width}×${currentDisplay.height}${currentDisplay.scalePercent ? ` · ${currentDisplay.scalePercent}%` : ''}`
              : 'Display'}
          </span>
        </button>
      {/if}

      {#if !compactViewport && presentations.length > 0 && role === 'controller'}
        <label class="visually-hidden" for={presSelectId}>Presentation mode</label>
        <select
          id={presSelectId}
          class="tool-select"
          aria-label="Presentation mode"
          disabled={switchingPresentation}
          value={activePresentationId ?? presentations[0]?.id ?? ''}
          onchange={handlePresentationChange}
        >
          {#each presentations as p (p.id)}
            <option value={p.id}>{p.label}</option>
          {/each}
        </select>
      {/if}

      {#if capabilities.playback && (!narrowViewport || audioBlocked)}
        {#if !compactViewport}
          <div class="audio-group">
            <button
              type="button"
              class="tool-btn"
              class:warn-outline={audioBlocked}
              aria-pressed={muted}
              title={audioBlocked
                ? 'Click to enable workstation audio playback'
                : muted
                  ? 'Unmute workstation audio'
                  : 'Mute workstation audio'}
              onclick={handleAudioClick}
            >
              <Icon name={muted ? 'mute' : 'sound'} size={16} />
              <span>{audioBlocked ? 'Enable audio' : muted ? 'Muted' : 'Audio'}</span>
            </button>
            <label class="visually-hidden" for={volumeSliderId}>Workstation audio volume</label>
            <input
              id={volumeSliderId}
              class="vol-slider"
              type="range"
              min="0"
              max="100"
              step="5"
              aria-label="Workstation audio volume"
              value={effectiveVolumePct}
              oninput={(e) => onvolumechange?.(Number(e.currentTarget.value) / 100)}
            />
            <span class="vol-readout num">{effectiveVolumePct}%</span>
          </div>
        {:else}
          <button
            type="button"
            class="tool-btn"
            class:warn-outline={audioBlocked}
            aria-pressed={muted}
            title={audioBlocked
              ? 'Click to enable workstation audio playback'
              : muted
                ? 'Unmute workstation audio'
                : 'Mute workstation audio'}
            onclick={handleAudioClick}
          >
            <Icon name={muted ? 'mute' : 'sound'} size={16} />
            <span>{audioBlocked ? 'Enable audio' : muted ? 'Muted' : 'Audio'}</span>
          </button>
        {/if}
      {/if}

      {#if !compactViewport && capabilities.microphone}
        <button
          type="button"
          class="tool-btn"
          class:active={indicators.microphoneActive}
          aria-pressed={indicators.microphoneActive}
          onclick={ontogglemic}
        >
          <Icon name="record" size={16} />
          <span>{indicators.microphoneActive ? 'Stop mic' : 'Microphone'}</span>
        </button>
      {/if}

      {#if canClipboard}
        <button
          type="button"
          class="tool-btn"
          class:active={clipboardOpen}
          aria-pressed={clipboardOpen}
          title="Open workstation clipboard drawer (explicit gesture only)"
          onclick={handleClipboardClick}
        >
          <Icon name="copy" size={16} />
          <span>Clipboard</span>
          {#if clipboardUnread}
            <Badge tone="accent">New</Badge>
          {/if}
        </button>
      {/if}

      {#if canFiles}
        <button
          type="button"
          class="tool-btn"
          class:active={filesOpen}
          aria-pressed={filesOpen}
          title="Open shared folders and file transfers"
          onclick={handleFilesClick}
        >
          <Icon name="folder" size={16} />
          <span>Files</span>
          {#if activeTransferCount > 0}
            <Badge tone="accent">{activeTransferCount}</Badge>
          {/if}
        </button>
      {/if}

      {#if !compactViewport}
        <button
          type="button"
          class="tool-btn"
          class:active={audienceOpen}
          aria-pressed={audienceOpen}
          onclick={ontoggleaudience}
        >
          <Icon name="devices" size={16} />
          <span>Audience</span>
        </button>
      {/if}

      {#if narrowViewport}
        <button
          type="button"
          class="tool-btn"
          class:active={overflowOpen || overflowHasActiveDrawer}
          aria-expanded={overflowOpen}
          aria-haspopup="true"
          aria-controls={overflowMenuId}
          aria-label="More controls"
          onclick={() => setOverflowOpen(!overflowOpen)}
        >
          <Icon name="menu" size={16} />
          <span>More</span>
        </button>
      {/if}
    </div>
  </div>

  {#if compactViewport && overflowOpen}
    <div
      id={overflowMenuId}
      class="overflow-menu"
      role="region"
      aria-label="More workstation controls"
      style:--work-toolbar-h={`${height}px`}
    >
      {#if role === 'controller' && (displays.length > 0 || presentations.length > 0)}
        <div class="overflow-section">
          <div class="overflow-label">Display &amp; presentation</div>
          {#if displays.length > 1}
            <label class="visually-hidden" for={`${displaySelectId}-menu`}>Workstation display</label>
            <select
              id={`${displaySelectId}-menu`}
              class="tool-select overflow-select"
              aria-label="Workstation display"
              value={activeDisplayId ?? displays[0]?.id ?? ''}
              onchange={handleDisplayChange}
            >
              {#each displays as d (d.id)}
                <option value={d.id}>{d.label} ({d.width}×{d.height})</option>
              {/each}
            </select>
          {/if}

          {#if displays.length > 0 && ontoggledisplay}
            <button
              type="button"
              class="tool-btn overflow-btn"
              class:active={displayOpen}
              onclick={() => runOverflowAction(() => ontoggledisplay?.())}
            >
              <Icon name="monitor" size={16} />
              <span>
                Display: {currentDisplay
                  ? `${currentDisplay.width}×${currentDisplay.height}${currentDisplay.scalePercent ? ` · ${currentDisplay.scalePercent}%` : ''}`
                  : 'Configure'}
              </span>
            </button>
          {/if}

          {#if presentations.length > 0}
            <label class="visually-hidden" for={`${presSelectId}-menu`}>Presentation mode</label>
            <select
              id={`${presSelectId}-menu`}
              class="tool-select overflow-select"
              aria-label="Presentation mode"
              disabled={switchingPresentation}
              value={activePresentationId ?? presentations[0]?.id ?? ''}
              onchange={handlePresentationChange}
            >
              {#each presentations as p (p.id)}
                <option value={p.id}>{p.label}</option>
              {/each}
            </select>
          {/if}
        </div>
      {/if}

      {#if capabilities.playback || capabilities.microphone}
        <div class="overflow-section">
          <div class="overflow-label">Audio</div>
          {#if capabilities.playback}
            <div class="overflow-audio">
              <button
                type="button"
                class="tool-btn"
                class:warn-outline={audioBlocked}
                aria-pressed={muted}
                onclick={handleAudioClick}
              >
                <Icon name={muted ? 'mute' : 'sound'} size={16} />
                <span>{audioBlocked ? 'Enable audio' : muted ? 'Muted' : 'Audio'}</span>
              </button>
              <label class="visually-hidden" for={`${volumeSliderId}-menu`}>Workstation audio volume</label>
              <input
                id={`${volumeSliderId}-menu`}
                class="vol-slider overflow-slider"
                type="range"
                min="0"
                max="100"
                step="5"
                aria-label="Workstation audio volume"
                value={effectiveVolumePct}
                oninput={(e) => onvolumechange?.(Number(e.currentTarget.value) / 100)}
              />
              <span class="vol-readout num">{effectiveVolumePct}%</span>
            </div>
          {/if}
          {#if capabilities.microphone}
            <button
              type="button"
              class="tool-btn overflow-btn"
              class:active={indicators.microphoneActive}
              aria-pressed={indicators.microphoneActive}
              onclick={() => runOverflowAction(ontogglemic)}
            >
              <Icon name="record" size={16} />
              <span>{indicators.microphoneActive ? 'Stop mic' : 'Microphone'}</span>
            </button>
          {/if}
        </div>
      {/if}

      <div class="overflow-section">
        <div class="overflow-label">Panels &amp; view</div>
        <button
          type="button"
          class="tool-btn overflow-btn"
          class:active={audienceOpen}
          onclick={() => runOverflowAction(ontoggleaudience)}
        >
          <Icon name="devices" size={16} />
          <span>Audience</span>
        </button>

        <button
          type="button"
          class="tool-btn overflow-btn"
          class:active={diagnosticsOpen}
          onclick={() => runOverflowAction(ontogglediagnostics)}
        >
          <Icon name="stats" size={16} />
          <span>Diagnostics</span>
        </button>

        {#if canFullscreen}
          <button
            type="button"
            class="tool-btn overflow-btn"
            aria-pressed={fullscreen}
            onclick={() => runOverflowAction(ontogglefullscreen)}
          >
            <Icon name="fullscreen" size={16} />
            <span>{fullscreen ? 'Exit full screen' : 'Full screen'}</span>
          </button>
        {/if}

        <button
          type="button"
          class="tool-btn overflow-btn"
          aria-pressed={pinned}
          onclick={() => runOverflowAction(ontogglepin)}
        >
          <span>{pinned ? 'Pinned toolbar' : 'Auto-hide toolbar'}</span>
        </button>

        <button type="button" class="tool-btn overflow-btn" onclick={cycleTheme}>
          <Icon name={theme === 'light' ? 'sun' : 'moon'} size={16} />
          <span>Theme: {theme}</span>
        </button>
      </div>

      {#if showHandoff || capabilities.restartWorkstation || capabilities.endWorkstation}
        <div class="overflow-section">
          <div class="overflow-label">Session lifecycle</div>
          {#if showHandoff}
            <button
              type="button"
              class="tool-btn primary overflow-btn"
              onclick={() => runOverflowAction(onhandoff)}
            >
              <Icon name="monitor" size={16} />
              <span>{handoffLabel}</span>
            </button>
          {/if}
          {#if capabilities.restartWorkstation}
            <button
              type="button"
              class="tool-btn overflow-btn"
              onclick={() => runOverflowAction(onrestart)}
            >
              <Icon name="refresh" size={16} />
              <span>Restart workstation</span>
            </button>
          {/if}
          {#if capabilities.endWorkstation}
            <button
              type="button"
              class="tool-btn danger overflow-btn"
              onclick={() => runOverflowAction(onend)}
            >
              <Icon name="power" size={16} />
              <span>End workstation</span>
            </button>
          {/if}
        </div>
      {/if}
    </div>
  {/if}
</div>

<style>
  /* Opaque neutral surface with fine divider; strictly no backdrop-filter blur. */
  .toolbar-shell {
    position: fixed;
    top: 0;
    inset-inline: 0;
    z-index: var(--z-dock);
    display: grid;
    background: var(--panel);
    color: var(--ink);
    border-bottom: 1px solid var(--line);
    box-shadow: var(--edge), var(--shadow-raised);
    transition: transform var(--duration-fast) var(--ease-standard);
  }
  .toolbar-shell.hidden {
    transform: translateY(-100%);
    pointer-events: none;
  }
  .bar-row {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-1-5) var(--space-2);
    padding: var(--space-1-5) var(--space-3);
    min-width: 0;
  }
  .narrow .bar-row {
    padding: var(--space-1-5) var(--space-2);
  }
  .controls-row {
    border-top: 1px solid var(--line);
    background: var(--sunken);
  }
  .group {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-1-5);
    min-width: 0;
  }
  .group.identity {
    flex: 1 1 auto;
  }
  .group.session {
    flex: 0 1 auto;
    justify-content: flex-end;
  }
  .capture-slot {
    display: inline-flex;
    align-items: center;
    min-width: 7.75rem;
  }
  .group.controls {
    flex: 1 1 auto;
  }
  .narrow .group.controls {
    display: grid;
    grid-template-columns: repeat(2, minmax(0, 1fr));
    width: 100%;
  }
  .narrow .group.controls > :last-child:nth-child(odd) {
    grid-column: 1 / -1;
  }
  .narrow .group.controls .tool-btn {
    justify-content: center;
    width: 100%;
  }
  .bar-divider {
    width: 1px;
    height: var(--space-5);
    background: var(--line-strong);
    margin-inline: 2px;
    flex: none;
  }
  .host-name {
    font-family: var(--font-display);
    font-size: var(--text-sm);
    font-weight: var(--weight-bold);
    padding-inline-end: var(--space-1);
    max-width: 100%;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .audio-group {
    display: inline-flex;
    align-items: center;
    gap: var(--space-2);
    padding-inline-end: var(--space-2);
    border: 1px solid var(--line-strong);
    border-radius: var(--radius-sm);
    background: var(--panel-raised);
    flex: none;
  }
  .audio-group .tool-btn {
    border: 0;
    border-inline-end: 1px solid var(--line);
    border-radius: var(--radius-sm) 0 0 var(--radius-sm);
  }
  .vol-slider {
    width: 5.25rem;
    min-height: var(--control-height);
    accent-color: var(--accent);
    cursor: pointer;
  }
  .vol-readout {
    font-size: var(--text-xs);
    color: var(--ink-2);
    min-width: 2.5rem;
    text-align: end;
  }
  .tool-btn,
  .tool-select {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1-5);
    min-height: var(--control-height);
    padding: var(--space-1-5) var(--space-2);
    border: 1px solid var(--line-strong);
    border-radius: var(--radius-sm);
    background: var(--panel-raised);
    color: var(--ink);
    font-size: var(--text-xs);
    font-weight: var(--weight-medium);
    white-space: nowrap;
    flex: none;
    cursor: pointer;
    transition:
      background var(--duration-fast) var(--ease-standard),
      border-color var(--duration-fast) var(--ease-standard);
  }
  .narrow .tool-btn {
    padding: var(--space-1-5) var(--space-2);
  }
  .tool-btn.icon-only {
    padding-inline: var(--space-2);
  }
  .tool-select {
    max-width: 14rem;
  }
  .tool-btn:hover {
    background: var(--sunken);
  }
  .tool-btn.active {
    border-color: var(--accent);
    background: var(--accent-soft);
    color: var(--accent-text);
  }
  .tool-btn.accent-outline {
    border-color: var(--accent-line);
  }
  .tool-btn.warn-outline {
    border-color: var(--warn-line);
    background: var(--warn-soft);
    color: var(--warn);
  }
  .tool-btn.primary {
    background: var(--accent);
    border-color: var(--accent);
    color: var(--accent-ink);
  }
  .tool-btn.primary:hover {
    background: var(--accent-strong);
    border-color: var(--accent-strong);
  }
  .tool-btn.danger {
    border-color: var(--danger-line);
    color: var(--danger);
  }
  .tool-btn.danger:hover {
    background: var(--danger-soft);
    border-color: var(--danger);
  }
  .overflow-menu {
    position: fixed;
    top: calc(var(--work-toolbar-h, var(--bar-height)) + var(--space-1));
    inset-inline-end: var(--space-3);
    z-index: var(--z-overlay);
    width: min(21rem, calc(100vw - var(--space-4)));
    max-height: calc(100dvh - var(--work-toolbar-h, var(--bar-height)) - var(--space-5));
    overflow-y: auto;
    display: grid;
    gap: var(--space-3);
    padding: var(--space-3);
    border: 1px solid var(--line-strong);
    border-radius: var(--radius);
    background: var(--panel);
    color: var(--ink);
    box-shadow: var(--shadow-raised);
  }
  .overflow-section {
    display: grid;
    gap: var(--space-1-5);
  }
  .overflow-section + .overflow-section {
    padding-top: var(--space-2);
    border-top: 1px solid var(--line);
  }
  .overflow-label {
    font-size: var(--text-xs);
    font-weight: var(--weight-semibold);
    color: var(--muted);
    letter-spacing: var(--tracking-label);
    text-transform: uppercase;
  }
  .overflow-btn,
  .overflow-select {
    width: 100%;
    max-width: none;
    justify-content: flex-start;
  }
  .overflow-audio {
    display: flex;
    align-items: center;
    gap: var(--space-2);
  }
  .overflow-slider {
    flex: 1 1 auto;
    width: auto;
    min-width: 0;
  }
  kbd {
    padding: 1px var(--space-1-5);
    border: 1px solid var(--line);
    border-radius: var(--radius-xs);
    background: var(--sunken);
    font-size: var(--text-xs);
    color: var(--ink-2);
  }
  @media (forced-colors: active) {
    .toolbar-shell {
      border-bottom: 2px solid CanvasText;
    }
    .tool-btn.active {
      outline: 2px solid Highlight;
    }
  }
</style>
