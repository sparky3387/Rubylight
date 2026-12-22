<script lang="ts">
  import { onDestroy, onMount } from 'svelte';
  import Badge from '../components/Badge.svelte';
  import Button from '../components/Button.svelte';
  import EmptyState from '../components/EmptyState.svelte';
  import Field from '../components/Field.svelte';
  import PageHeader from '../components/PageHeader.svelte';
  import Panel from '../components/Panel.svelte';
  import Select from '../components/Select.svelte';
  import GuestPanel from '../components/stream/GuestPanel.svelte';
  import { errorMessage as message } from '../lib/errors';
  import { backAfterRestart, confirmRestart } from '../components/maintenance/host';
  import { confirmClose } from '../components/library/app';
  import { api, sessionCsrfToken } from '../lib/api';
  import { failed } from '../lib/feedback.svelte';
  import { link } from '../lib/router.svelte';
  import { on } from '../lib/schema/basics';
  import {
    CODECS,
    ConsoleStream,
    codecName,
    defaultChoice,
    fitChoice,
    hardwareCodecs,
    receivableCodecs,
    streamOptions,
    type AppEntry,
    type Choice,
    type Codec,
    type StreamOption,
  } from '../lib/webrtc/client';
  import { CursorController } from '../lib/webrtc/cursor';
  import { CachedRect, cropPadding, exitPointerLock } from '../lib/webrtc/input';
  import { createSurfaceInput } from '../lib/webrtc/surface-input';
  import { RefusedError } from '../lib/webrtc/signalling';

  // The socket opens on the click to connect, not with the page: one tab or browser holds it,
  // and a second one takes it over.
  type Phase = 'checking' | 'off' | 'idle' | 'connecting' | 'ready' | 'starting' | 'streaming' | 'failed';

  let phase = $state<Phase>('checking');
  /** Turning the WebRTC server on: saving it, then while Rubylight restarts to start it. */
  let turning = $state<'saving' | 'restarting' | null>(null);
  /** Rubylight did not answer within 90 seconds of the restart. */
  let late = $state(false);
  let error = $state('');
  let refused = $state(false);
  let signedOut = $state(false);
  let status = $state('');
  let quitting = $state(false);
  let muted = $state(false);
  /** The settings have been read, so a failure is the socket's. */
  let checked = $state(false);
  let anyNetwork = $state(false);
  let apps = $state.raw<AppEntry[]>([]);
  let title = $state('');
  let page = $state<HTMLDivElement>();
  let bar = $state<HTMLDivElement>();
  let video = $state<HTMLVideoElement>();
  let surface = $state<HTMLDivElement>();
  const videoRect = new CachedRect();
  $effect(() => {
    videoRect.setElement(video);
    return () => videoRect.destroy();
  });
  // `<video>` in `/stream` sits in normal document flow below conditional banners and `.bar`,
  // which can wrap or appear without changing `<video>`'s own size.
  $effect(() => {
    if (typeof ResizeObserver !== 'function') return;
    const ro = new ResizeObserver(() => videoRect.invalidate());
    if (page) ro.observe(page);
    if (page?.parentElement) ro.observe(page.parentElement);
    if (bar) ro.observe(bar);
    return () => ro.disconnect();
  });
  $effect(() => {
    void phase;
    void status;
    void error;
    void quitting;
    void muted;
    void anyNetwork;
    void pointerLocked;
    void pointerLockPref;
    videoRect.invalidate();
  });
  let stream: ConsoleStream | null = null;
  let gone = false;
  let cursorCss = $state('');
  let surfaceFocused = $state(false);
  let canPointerLock = $state(false);
  let pointerLocked = $state(false);
  let pointerLockPref = $state(false);
  const cursor = new CursorController(() => (cursorCss = cursor.css));
  /** What both this browser and the host can stream, and what the page asks for. */
  let options = $state.raw<StreamOption[]>([]);
  let choice = $state<Choice | null>(null);
  const surfaceInput = createSurfaceInput({
    isActive: () => phase === 'streaming',
    getSurface: () => surface,
    getVideo: () => video,
    getStream: () => stream,
    getVideoRect: () => videoRect,
    getTargetSize: () => choice,
    getPointerLockPref: () => pointerLockPref,
    setPointerLockPref: (v) => (pointerLockPref = v),
    getPointerLocked: () => pointerLocked,
    setPointerLocked: (v) => (pointerLocked = v),
    onKey: () => unmute(),
    onPointerDown: () => {
      videoRect.invalidate();
      unmute();
    },
  });

  const CHOICE_KEY = 'butterpollo.stream';
  // A browser that blocks site data throws on localStorage: the choice then lasts for this visit.
  function savedChoice(): Choice | null {
    try {
      const value = JSON.parse(localStorage.getItem(CHOICE_KEY) ?? 'null') as Choice | null;
      return value && typeof value.codec === 'string' && [value.width, value.height, value.fps].every(Number.isInteger) ? value : null;
    } catch {
      return null;
    }
  }
  function choose(next: Choice | null) {
    if (!next) return;
    choice = next;
    try {
      localStorage.setItem(CHOICE_KEY, JSON.stringify(next));
    } catch {
      // Not remembered; see savedChoice().
    }
  }

  const codecOptions = $derived(CODECS.filter((c) => options.some((o) => o.codec === c.id)).map((c) => ({ value: c.id, label: c.name })));
  const sizeOptions = $derived(
    options
      .filter((o) => o.codec === choice?.codec)
      .sort((a, b) => a.width * a.height - b.width * b.height)
      .map((o) => ({ value: `${o.width}x${o.height}`, label: `${o.width}×${o.height}` })),
  );
  const rateOptions = $derived(
    (options.find((o) => o.codec === choice?.codec && o.width === choice?.width && o.height === choice?.height)?.frameRates ?? []).map((f) => ({
      value: String(f),
      label: `${f} fps`,
    })),
  );
  const pickCodec = (codec: string) => choice && choose(fitChoice(options, { ...choice, codec: codec as Codec }));
  function pickSize(size: string) {
    const [width, height] = size.split('x').map(Number);
    if (choice) choose(fitChoice(options, { ...choice, width: width!, height: height! }));
  }
  const pickRate = (fps: string) => choice && choose({ ...choice, fps: Number(fps) });

  const live = $derived(phase === 'starting' || phase === 'streaming');


  let checkSeq = 0;

  async function check() {
    const seq = ++checkSeq;
    try {
      const config = await api.config.get();
      if (gone || seq !== checkSeq) return;
      anyNetwork = String(config.origin_web_ui_allowed ?? '').trim() === 'wan';
      phase = on(config, 'webrtc_server', false) ? 'idle' : 'off';
      checked = true;
    } catch (cause) {
      if (gone || seq !== checkSeq) return;
      error = message(cause);
      phase = 'failed';
    }
  }

  /** One step: the setting on, and the restart that starts it. A restart ends streams, so it asks only while one runs. */
  async function turnOn() {
    if (turning) return;
    turning = 'saving';
    late = false;
    try {
      const sessions = await api.sessions.status().catch(() => null);
      if (gone) return;
      if ((sessions?.activeSessions ?? 0) > 0 && !(await confirmRestart())) return;
      if (gone) return;
      const result = await api.config.patch({ webrtc_server: true });
      if (gone) return;
      if (result.restart_required !== false) {
        turning = 'restarting';
        await api.host.restart();
        if (!(await backAfterRestart(() => !gone))) {
          late = !gone;
          return;
        }
      }
      if (!gone) await check();
    } catch (cause) {
      if (!gone) failed('Streaming in this tab was not turned on', cause);
    } finally {
      turning = null;
    }
  }

  async function connect() {
    stream?.close();
    stream = null;
    phase = 'connecting';
    error = '';
    refused = false;
    signedOut = false;
    try {
      // Refresh a lapsed access cookie before fetching the socket's CSRF token.
      const auth = await api.auth.status();
      if (gone) return;
      if (!auth.authenticated) {
        signedOut = true;
        refused = true;
        error = 'This tab is no longer signed in.';
        phase = 'failed';
        return;
      }
      const opened = await ConsoleStream.connect(await sessionCsrfToken());
      if (gone) return opened.close();
      stream = opened;
      opened.onended = (reason, closed) => ended(opened, reason, closed);
      opened.oncursor = (data) => cursor.apply(data);
      opened.onmuted = () => (muted = true);
      const receivable = receivableCodecs(RTCRtpReceiver.getCapabilities?.('video'));
      const offered = streamOptions(opened.capabilities, receivable);
      if (!offered.length) {
        const names = receivable.map(codecName).join(', ') || 'none';
        throw new Error(`This PC offers no format this browser receives over WebRTC (this browser: ${names}).`);
      }
      const preferred = await hardwareCodecs(receivable);
      apps = await opened.apps();
      if (stream !== opened) return;
      options = offered;
      choice = defaultChoice(offered, preferred, savedChoice());
      phase = 'ready';
    } catch (cause) {
      stream?.close();
      stream = null;
      if (gone) return;
      refused = cause instanceof RefusedError;
      error = message(cause);
      phase = 'failed';
      // A lapsed sign-in gets an anonymous token, which the host refuses.
      if (refused) signedOut = !(await api.auth.status().catch(() => ({ authenticated: true }))).authenticated;
    }
  }

  /** The stream ended on its own; `closed` when the socket went with it. */
  function ended(from: ConsoleStream, reason: string, closed: boolean) {
    if (stream !== from || gone) return;
    exitPointerLock();
    pointerLocked = false;
    cursor.reset();
    muted = false;
    error = reason;
    status = '';
    if (document.fullscreenElement) void document.exitFullscreen()?.catch(() => {});
    if (closed) {
      stream = null;
      phase = 'idle';
      return;
    }
    if (live) phase = 'ready';
    void refreshApps();
  }

  async function refreshApps() {
    const current = stream;
    if (!current) return;
    try {
      apps = await current.apps();
    } catch (cause) {
      // A closed socket has gone through `ended`, which says why.
      if (stream === current && !current.closed) error = message(cause);
    }
  }

  async function start(app: AppEntry) {
    const current = stream;
    if (!current || !video || !choice || phase !== 'ready') return;
    error = '';
    title = app.title;
    phase = 'starting';
    muted = false;
    video.muted = false;
    surfaceInput.reset();
    exitPointerLock();
    pointerLocked = false;
    cursor.reset();
    if (typeof window !== 'undefined' && typeof window.matchMedia === 'function' && window.matchMedia('(pointer: fine)').matches) {
      current.requestCursorShapes(true, true);
    } else {
      current.requestCursorShapes(false, false);
    }
    // Called before the first await: `video.play()` needs the click's user gesture in Safari.
    const started = current.start(app.id, choice, video, (text) => (status = text));
    try {
      await started;
      if (stream !== current || phase !== 'starting') return;
      phase = 'streaming';
      surface?.focus();
    } catch (cause) {
      // Stopped by the page, or ended by the host: the page or `ended` has said so already.
      if (stream !== current || phase !== 'starting') return;
      error = message(cause);
      status = '';
      phase = 'ready';
      void refreshApps();
    }
  }

  function leave() {
    exitPointerLock();
    pointerLocked = false;
    cursor.reset();
    stream?.requestCursorShapes(false, false);
    muted = false;
    status = '';
    if (document.fullscreenElement) void document.exitFullscreen()?.catch(() => {});
    phase = 'ready';
  }

  function disconnect() {
    stream?.disconnect();
    leave();
    void refreshApps();
  }

  async function quit() {
    const current = stream;
    if (quitting || !current || current.closed) return;
    if (!(await confirmClose(title || 'the running game'))) return;
    if (gone || stream !== current || current.closed) return;
    leave();
    quitting = true;
    try {
      await current.quit();
    } catch (cause) {
      if (!gone && stream === current) error = message(cause);
    } finally {
      quitting = false;
    }
    if (!gone && stream === current) void refreshApps();
  }

  function fullscreen() {
    surface
      ?.requestFullscreen()
      .then(() =>
        (navigator as Navigator & { keyboard?: { lock?: (keys: string[]) => Promise<void> } }).keyboard
          ?.lock?.(['Escape'])
          .catch(() => {}),
      )
      .catch((cause: unknown) => (error = `Full screen did not open: ${message(cause)}`));
    surface?.focus();
  }

  function unmute() {
    if (!muted || !video) return;
    video.muted = muted = false;
  }

  const syncPointerLock = () => surfaceInput.syncPointerLock();
  const onPointerLockError = () => surfaceInput.syncPointerLock();
  const togglePointerLock = (event?: MouseEvent) => surfaceInput.togglePointerLock(event);
  const key = (event: KeyboardEvent, down: boolean) => surfaceInput.key(event, down);
  const pointer = (event: PointerEvent) => surfaceInput.pointer(event);
  const pressed = (mask: number) => surfaceInput.pressed(mask);
  const wheel = (event: WheelEvent) => surfaceInput.wheel(event);

  $effect(() => {
    if (video && choice) return cropPadding(video, { width: choice.width, height: choice.height });
  });

  function blurred() {
    surfaceFocused = false;
    exitPointerLock();
    stream?.releaseAll();
    surfaceInput.resetButtons();
  }

  onMount(() => {
    canPointerLock = typeof document.documentElement.requestPointerLock === 'function';
    void check();
  });
  onDestroy(() => {
    gone = true;
    exitPointerLock();
    cursor.reset();
    stream?.close();
    stream = null;
  });
</script>

<svelte:window onblur={blurred} />
<svelte:document
  onpointerlockchange={syncPointerLock}
  onpointerlockerror={onPointerLockError}
  onvisibilitychange={() => {
    if (document.hidden) blurred();
  }}
/>

<div class="page" bind:this={page}>
  <PageHeader title="Stream" subtitle="Play a game from this PC in this browser tab, with stereo sound, keyboard and mouse.">
  </PageHeader>

  {#if anyNetwork}
    <p class="notice warn">Console access is set to any network, but streaming works on the local network and Tailscale only.</p>
  {/if}

  {#if phase === 'checking'}
    <p class="muted" role="status">Checking this PC…</p>
  {:else if phase === 'connecting'}
    <p class="muted" role="status">Connecting to this PC…</p>
  {:else if phase === 'off'}
    <Panel>
      <EmptyState icon="play" title="Streaming in this tab is off">
        <p role="status">
          {#if turning === 'restarting'}
            Rubylight is restarting to start it.
          {:else if late}
            Rubylight has not come back after 90 seconds. Reload this page when the PC answers.
          {:else}
            Turning it on starts the WebRTC server and restarts Rubylight.
          {/if}
        </p>
        <Button variant="primary" icon="play" busy={turning !== null} onclick={turnOn}>Turn on</Button>
      </EmptyState>
    </Panel>
  {:else if phase === 'failed'}
    <div class="notice danger failure" role="alert">
      <div class="stack">
        {#if signedOut}
          <strong>This tab is no longer signed in.</strong>
          <span><a href="/login?next=%2Fstream">Sign in again</a> to stream.</span>
        {:else if refused}
          <strong>This PC refused the stream connection.</strong>
          <span>The browser does not say why. One of these is the cause:</span>
          <ul>
            <li>This tab is not signed in, or it opened the console from an address this PC does not list as its own (see <code>csrf_allowed_origins</code>).</li>
            <li>This device is not on the local network or Tailscale.</li>
            <li>The WebRTC server is off, or was turned on without restarting Rubylight.</li>
            <li>Your console device, “Console ({'<'}your user{'>'})”, is disabled on <a href="/devices" use:link>Devices</a>.</li>
          </ul>
        {:else if checked}
          <span>The stream connection failed: {error}</span>
        {:else}
          <span>This PC's settings did not load: {error}</span>
        {/if}
      </div>
      <Button size="sm" icon="refresh" onclick={checked ? connect : check}>Try again</Button>
    </div>
  {:else}
    {#if error}
      <p class="notice danger" role="alert">{error}</p>
    {/if}
    {#if quitting}
      <p class="muted" role="status">Quitting the app…</p>
    {/if}
    {#if phase === 'idle'}
      <Panel title="Games" description="Connect to list them. One tab or browser streams at a time: connecting here takes over from another.">
        <div><Button icon="play" onclick={connect}>Connect</Button></div>
      </Panel>
    {:else if phase === 'ready'}
      {#if choice}
        <Panel title="Picture">
          <div class="picture">
            <Field label="Codec" id="stream-codec">
              <Select id="stream-codec" value={choice.codec} options={codecOptions} onchange={pickCodec} />
            </Field>
            <Field label="Resolution" id="stream-size">
              <Select id="stream-size" value="{choice.width}x{choice.height}" options={sizeOptions} onchange={pickSize} />
            </Field>
            <Field label="Frame rate" id="stream-fps">
              <Select id="stream-fps" value={String(choice.fps)} options={rateOptions} onchange={pickRate} />
            </Field>
          </div>
        </Panel>
      {/if}
      <Panel title="Games" description="Pick one to start it on this PC and stream it here." flush>
        {#if apps.length}
          <ul class="apps">
            {#each apps as app (app.id)}
              <li>
                <span class="name">{app.title}</span>
                {#if app.running}<Badge tone="live">Running</Badge>{/if}
                <Button size="sm" icon="play" disabled={quitting} onclick={() => start(app)}>Stream<span class="visually-hidden"> {app.title}</span></Button>
              </li>
            {/each}
          </ul>
        {:else}
          <EmptyState icon="library" title="No games or apps">
            <p>Add one in <a href="/library" use:link>Games</a>.</p>
          </EmptyState>
        {/if}
      </Panel>
    {/if}
  {/if}

  <section class="player" hidden={!live} aria-label="Stream of {title}">
    <div class="bar" bind:this={bar}>
      <span class="name">{title}</span>
      {#if status}<span class="muted" role="status">{status}</span>{/if}
      <span class="spacer"></span>
      {#if muted && phase === 'streaming'}
        <Button size="sm" variant="primary" icon="sound" onclick={unmute}>Unmute</Button>
      {/if}
      {#if canPointerLock}
        <Button size="sm" variant={pointerLockPref ? 'primary' : 'secondary'} icon="lock" pressed={pointerLockPref} disabled={phase !== 'streaming'} onclick={togglePointerLock}>
          {pointerLocked ? 'Unlock mouse' : pointerLockPref ? 'Lock mouse: On' : 'Lock mouse'}
        </Button>
      {/if}
      <Button size="sm" icon="monitor" disabled={phase !== 'streaming'} onclick={fullscreen}>Full screen</Button>
      <Button size="sm" variant="secondary" onclick={disconnect}>Disconnect</Button>
      <Button size="sm" variant="danger" icon="stop" busy={quitting} disabled={quitting} onclick={quit}>Quit app</Button>
    </div>
    <!-- The picture takes every key and pointer event while it has the focus, as a game does. -->
    <!-- svelte-ignore a11y_no_noninteractive_tabindex, a11y_no_noninteractive_element_interactions -->
    <div
      class="surface"
      bind:this={surface}
      tabindex="0"
      role="application"
      aria-label="Stream picture. Keys and the mouse go to the PC while it has the focus; Ctrl+Alt+Shift+Z gives the keyboard back."
      style:cursor={phase === 'streaming' ? (pointerLocked ? 'none' : surfaceFocused && cursorCss ? cursorCss : null) : null}
      onfocus={() => (surfaceFocused = true)}
      onkeydown={(event) => key(event, true)}
      onkeyup={(event) => key(event, false)}
      onpointermove={pointer}
      onpointerdown={pointer}
      onpointerup={pointer}
      onpointercancel={() => pressed(0)}
      onwheel={wheel}
      oncontextmenu={(event) => event.preventDefault()}
      onblur={blurred}
    >
      <video id="stream-video" bind:this={video} autoplay playsinline></video>
    </div>
    <p class="muted hint">
      {#if pointerLocked}
        Mouse is locked for relative motion. Press Esc or Ctrl+Alt+Shift+Z to release it.
      {:else if pointerLockPref}
        Mouse lock is on. Click the picture to lock the mouse, or turn off Lock mouse for the normal cursor.
      {:else}
        Click the picture to play. Keys and the mouse go to the PC while it has the focus; click outside it or press Ctrl+Alt+Shift+Z to get them back.
      {/if}
    </p>
  </section>

  {#if live && choice && choice.codec !== 'h264'}
    <p class="muted" role="status">
      Guests watch this stream in their browser, which may not play {codecName(choice.codec)}. H.264 plays in every
      browser — if a guest cannot join, switch the codec above to H.264.
    </p>
  {/if}

  {#if phase !== 'checking' && phase !== 'off' && phase !== 'failed'}
    <GuestPanel localStreaming={live} />
  {/if}
</div>

<style>
  .page {
    display: grid;
    gap: var(--space-5);
    min-width: 0;
  }
  .failure {
    align-items: flex-start;
    justify-content: space-between;
    flex-wrap: wrap;
  }
  .failure ul {
    margin: 0;
    padding-left: 1.2em;
  }
  .picture {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(10rem, 1fr));
    gap: var(--space-4);
  }
  .apps {
    list-style: none;
    margin: 0;
    padding: 0;
  }
  .apps li {
    display: flex;
    align-items: center;
    gap: var(--space-3);
    padding: var(--space-3) var(--space-4);
    border-top: 1px solid var(--line);
  }
  .apps li:first-child {
    border-top: 0;
  }
  .name {
    font-weight: var(--weight-semibold);
    min-width: 0;
    overflow-wrap: anywhere;
  }
  .apps .name {
    flex: 1;
  }
  .player {
    display: grid;
    gap: var(--space-3);
    min-width: 0;
  }
  .player[hidden] {
    display: none;
  }
  .bar {
    display: flex;
    align-items: center;
    gap: var(--space-3);
    flex-wrap: wrap;
  }
  .spacer {
    flex: 1;
  }
  .surface {
    position: relative;
    aspect-ratio: 16 / 9;
    background: var(--media-black);
    border-radius: var(--radius);
    overflow: hidden;
    /* Touch drags are the host's pointer, not the page's scroll or zoom. */
    touch-action: none;
  }
  .surface:focus-visible {
    outline: var(--focus-width) solid var(--focus);
    outline-offset: 2px;
  }
  .surface:fullscreen {
    border-radius: 0;
  }
  video {
    display: block;
    width: 100%;
    height: 100%;
    object-fit: contain;
    pointer-events: none;
  }
  .hint {
    font-size: var(--text-sm);
  }
</style>
