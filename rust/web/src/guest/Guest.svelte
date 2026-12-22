<script lang="ts">
  // The guest page (docs/browser-guests.md): its own small build under /guest/, with nothing of
  // the console's. The invite token is in the link's fragment; the page joins the owner's stream
  // with it and a name, plays picture and sound, and sends what the invite allows. Rubylight 7.0:
  // the page is a stage, dark in both themes, with the join card alone on it until the picture
  // fills it; the stream's bar floats over the picture and hides itself.
  import { onDestroy, onMount, tick } from 'svelte';
  import Badge from '../components/Badge.svelte';
  import Button from '../components/Button.svelte';
  import GuestJoinCard, { PERMISSION_TEXT } from './GuestJoinCard.svelte';
  import PlayStatsCapsule from '../play/PlayStatsCapsule.svelte';
  import { clampVolume } from '../play/play-picture';
  import { copyText } from '../lib/clipboard';
  import { CursorController, overlayPosition } from '../lib/webrtc/cursor';
  import { countConnectedPads } from '../lib/webrtc/gamepad-loop';
  import { GuestStream, gamepads, inviteToken, keyboardMouse, type Ending, type Joined, type Permission } from '../lib/webrtc/guest';
  import { CachedRect, cropPadding, exitPointerLock, shownSize } from '../lib/webrtc/input';
  import { formatStreamDiagnostics, readStats, type Look, type StreamStats } from '../lib/webrtc/stats';
  import { createSurfaceInput } from '../lib/webrtc/surface-input';

  type Phase = 'name' | 'joining' | 'waiting' | 'streaming' | 'ended';

  const NAME_KEY = 'rubylight.guest.name';
  /** Whether the guest stats capsule shows: this browser's choice, never a host setting. */
  const STATS_KEY = 'rubylight.guest.stats';
  const STATS_MS = 1000;
  /** How often a waiting page asks again whether the owner streams. */
  const WAIT_MS = 5000;
  /** Rejoins after a lost connection before the page gives up and lets the guest tap Join. */
  const REJOIN_MAX = 12;
  /** The longest pause between rejoins. */
  const REJOIN_MAX_MS = 30_000;
  /** How long the stream's bar stays without the pointer or the focus on it. */
  const BAR_MS = 4000;
  /** The strip at the top of the picture where the pointer brings the bar back. */
  const WAKE_BAND_PX = 96;

  const token = inviteToken(location.hash);
  let phase = $state<Phase>('name');
  let name = $state<string | number | null>(savedName());
  let joined = $state.raw<Joined | null>(null);
  let ended = $state.raw<Ending | null>(null);
  let waiting = $state('');
  /** The browser did not start playback by itself: a click on Play does. */
  let paused = $state(false);
  let video = $state<HTMLVideoElement>();
  let surface = $state<HTMLDivElement>();
  let player = $state<HTMLElement>();
  /** What the invite allowed when the host last offered the stream, for the card's badge. */
  let permission = $state<Permission | null>(null);
  let muted = $state(false);
  let volume = $state(1);
  let lastNonZeroVolume = 1;
  let statsOn = $state(savedStats());
  let stats = $state.raw<StreamStats | null>(null);
  let diagCopied = $state(false);
  let diagTimer: ReturnType<typeof setTimeout> | undefined;
  let fullscreen = $state(false);
  let barShown = $state(true);
  let barHeight = $state(0);
  /** The pointer or the focus is on the bar: it stays. */
  let barHeld = false;
  let touchStartedInWakeBand = false;
  let barTimer: ReturnType<typeof setTimeout> | undefined;
  let stream: GuestStream | null = null;
  /** Consecutive automatic rejoins since the picture last connected. */
  let rejoins = 0;
  let retry: ReturnType<typeof setTimeout> | undefined;
  let frame = 0;
  let connectedPads = 0;
  let windowFocused = initialWindowFocused();
  let syncPadLoop: (() => void) | null = null;
  let gone = false;
  let cursorCss = $state('');
  let surfaceFocused = $state(false);
  let canPointerLock = $state(false);
  let pointerLocked = $state(false);
  let pointerLockPref = $state(false);
  let overlayCursor = $state.raw<{ url: string; width: number; height: number; x: number; y: number } | null>(null);
  const videoRect = new CachedRect();
  const surfaceRect = new CachedRect();
  const playerRect = new CachedRect();
  const surfaceInput = createSurfaceInput({
    isActive: () => phase === 'streaming' && typing,
    getSurface: () => surface,
    getVideo: () => video,
    getStream: () => stream,
    getVideoRect: () => videoRect,
    getTargetSize: () => joined,
    getPointerLockPref: () => pointerLockPref,
    setPointerLockPref: (v) => (pointerLockPref = v),
    getPointerLocked: () => pointerLocked,
    setPointerLocked: (v) => (pointerLocked = v),
    canLock: () => typing,
    onUnlocked: () => {
      if (phase === 'streaming') wake();
    },
    onBeforeRequestLock: () => {
      barShown = false;
      barHeld = false;
      clearTimeout(barTimer);
    },
    onEscape: () => wake(),
  });
  $effect(() => {
    videoRect.setElement(video);
    return () => videoRect.destroy();
  });
  $effect(() => {
    surfaceRect.setElement(surface);
    return () => surfaceRect.destroy();
  });
  $effect(() => {
    playerRect.setElement(player);
    return () => playerRect.destroy();
  });

  function syncCursor(event?: Event) {
    if (event) {
      videoRect.invalidate();
      surfaceRect.invalidate();
      playerRect.invalidate();
    }
    cursorCss = cursor.css;
    const ov = cursor.overlay;
    if (!ov || !video || !surface) {
      overlayCursor = null;
      return;
    }
    const vRect = videoRect.read();
    const sRect = surfaceRect.read();
    if (!vRect || !sRect) {
      overlayCursor = null;
      return;
    }
    const size = { width: video.videoWidth, height: video.videoHeight };
    const shown = joined ? shownSize(size, joined) : size;
    const pos = overlayPosition(
      ov.xNorm,
      ov.yNorm,
      { left: vRect.left - sRect.left, top: vRect.top - sRect.top, width: vRect.width, height: vRect.height },
      size,
      shown,
    );
    overlayCursor = pos
      ? { url: ov.url, width: ov.width, height: ov.height, x: pos.x - ov.hotspotX, y: pos.y - ov.hotspotY }
      : null;
  }
  const cursor = new CursorController(syncCursor);

  const typing = $derived(joined !== null && keyboardMouse(joined.permission));
  const playing = $derived(joined !== null && joined.permission !== 'view');
  const codecLabel = $derived(joined ? `${joined.codec} · ${joined.height}p${joined.fps}` : '');
  const shownVolume = $derived(muted ? 0 : volume);
  const volumePercent = $derived(Math.round(shownVolume * 100));

  // A browser that blocks site data throws on localStorage: the name then lasts for this visit.
  function savedName(): string {
    try {
      return localStorage.getItem(NAME_KEY) ?? '';
    } catch {
      return '';
    }
  }
  function savedStats(): boolean {
    try {
      return localStorage.getItem(STATS_KEY) === '1';
    } catch {
      return false;
    }
  }
  function rememberName() {
    try {
      localStorage.setItem(NAME_KEY, String(name ?? '').trim());
    } catch {
      // Not remembered; see savedName().
    }
  }

  function syncAudio() {
    if (!video) return;
    video.volume = volume;
    video.muted = muted || volume === 0;
  }

  function play(media: MediaStream) {
    paused = false;
    syncAudio();
    video?.play().catch(() => {
      if (!gone && video?.srcObject === media) paused = true;
    });
  }

  /** Joins the owner's stream. From the click, up to `play`, so Safari plays the sound. */
  function join() {
    if (!token || !video || phase === 'joining') return;
    clearTimeout(retry);
    const prior = stream;
    stream = null;
    prior?.leave();
    rememberName();
    ended = null;
    if (phase !== 'waiting') phase = 'joining';
    const media = new MediaStream();
    video.srcObject = media;
    play(media);
    const current = GuestStream.join(token, String(name ?? '').trim(), media, (live) => streaming(live));
    cursor.reset();
    current.onended = (why) => over(current, why);
    current.oncursor = (data) => cursor.apply(data);
    stream = current;
  }

  function streaming(live: GuestStream) {
    if (stream !== live || gone) return;
    rejoins = 0;
    joined = live.joined;
    permission = joined?.permission ?? permission;
    phase = 'streaming';
    stats = null;
    syncAudio();
    wake();
    surfaceInput.reset();
    exitPointerLock();
    pointerLocked = false;
    if (!joined || !keyboardMouse(joined.permission)) pointerLockPref = false;
    if (joined && gamepads(joined.permission)) {
      cancelAnimationFrame(frame);
      frame = 0;
      const poll = (now: number) => {
        frame = 0;
        if (gone || stream !== live || connectedPads <= 0) return;
        const paused = isGuestGamepadPaused(document.hidden, windowFocused);
        if (paused) return;
        frame = requestAnimationFrame(poll);
        try {
          live.pollPads(navigator.getGamepads?.() ?? [], now, paused);
        } catch (error) {
          console.error('Guest gamepad poll failed:', error);
        }
      };
      syncPadLoop = () => {
        if (
          gone ||
          stream !== live ||
          !joined ||
          !gamepads(joined.permission) ||
          !shouldResumeGuestGamepadLoop(connectedPads, document.hidden, windowFocused)
        ) {
          if (frame) {
            cancelAnimationFrame(frame);
            frame = 0;
          }
          return;
        }
        if (!frame) frame = requestAnimationFrame(poll);
      };
      connectedPads = countConnectedPads();
      syncPadLoop();
    } else {
      syncPadLoop = null;
    }
    void tick().then(() => {
      if (!gone && phase === 'streaming') surface?.focus();
    });
  }

  function stopped() {
    clearTimeout(retry);
    exitPointerLock();
    pointerLocked = false;
    cursor.reset();
    syncPadLoop = null;
    cancelAnimationFrame(frame);
    frame = 0;
    stream = null;
    joined = null;
    stats = null;
    paused = false;
    if (document.fullscreenElement) void document.exitFullscreen()?.catch(() => {});
    if (video) video.srcObject = null;
  }

  /**
   * The host ended the stream or refused it. A link that still works waits for the next
   * stream; a lost connection rejoins with backoff while the token works (a dead token
   * answers `invalid-link`, which is final), bounded so a page left open does not hammer
   * the host forever — after the bound, Join again is one tap away.
   */
  function over(from: GuestStream, why: Ending) {
    if (stream !== from || gone) return;
    stopped();
    if (why.wait) {
      rejoins++;
      if (rejoins > REJOIN_MAX) {
        rejoins = 0;
        ended = why;
        phase = 'ended';
        return;
      }
      waiting = why.message;
      phase = 'waiting';
      const delay = Math.min(WAIT_MS * 2 ** (rejoins - 1), REJOIN_MAX_MS);
      retry = setTimeout(join, delay);
      return;
    }
    ended = why;
    phase = 'ended';
  }

  function leave() {
    clearTimeout(retry);
    rejoins = 0;
    stream?.leave();
    stopped();
    ended = { code: 'left', message: 'You left the stream.', wait: false, final: false };
    phase = 'ended';
  }

  /** The bar goes with the picture into full screen, so the stage is what fills the screen. */
  function toggleFullscreen() {
    if (document.fullscreenElement) {
      void document.exitFullscreen()?.catch(() => {});
    } else {
      player
        ?.requestFullscreen?.()
        .then(() =>
          (navigator as Navigator & { keyboard?: { lock?: (keys: string[]) => Promise<void> } }).keyboard
            ?.lock?.(['Escape'])
            .catch(() => {}),
        )
        .catch(() => {});
    }
    surface?.focus();
  }

  function toggleMute() {
    if (!video) return;
    if (muted || volume === 0) {
      muted = false;
      if (volume === 0) volume = lastNonZeroVolume > 0 ? lastNonZeroVolume : 1;
    } else {
      muted = true;
    }
    syncAudio();
  }

  function setVolume(next: number) {
    const clamped = clampVolume(next);
    volume = clamped;
    if (clamped > 0) {
      lastNonZeroVolume = clamped;
      muted = false;
    } else {
      muted = true;
    }
    syncAudio();
  }

  function toggleStats() {
    statsOn = !statsOn;
    try {
      localStorage.setItem(STATS_KEY, statsOn ? '1' : '0');
    } catch {
      // Not remembered; the capsule is off again next time.
    }
  }

  async function copyDiagnostics(): Promise<boolean> {
    let currentStats = stats;
    if (!currentStats && stream) {
      const report = await stream.stats().catch(() => null);
      if (report) {
        currentStats = readStats(report, null, performance.now()).stats;
      }
    }
    const text = formatStreamDiagnostics({
      stats: currentStats,
      codec: joined?.codec,
      width: joined?.width,
      height: joined?.height,
      fps: joined?.fps,
      picture: codecLabel,
    });
    try {
      await copyText(text);
      diagCopied = true;
      clearTimeout(diagTimer);
      diagTimer = setTimeout(() => (diagCopied = false), 1800);
      return true;
    } catch {
      diagCopied = false;
      return false;
    }
  }

  $effect(() => {
    if (phase !== 'streaming' || !statsOn) return;
    let last: Look | null = null;
    let over = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const look = async () => {
      if (document.hidden) {
        last = null;
        timer = setTimeout(look, STATS_MS);
        return;
      }
      const report = await stream?.stats().catch(() => null);
      if (over) return;
      if (report) {
        const read = readStats(report, last, performance.now());
        last = read.look;
        stats = read.stats;
      }
      timer = setTimeout(look, STATS_MS);
    };
    void look();
    return () => ((over = true), clearTimeout(timer));
  });

  function onGamepadConnected() {
    connectedPads = Math.max(1, countConnectedPads());
    syncPadLoop?.();
  }

  function onGamepadDisconnected() {
    connectedPads = countConnectedPads();
    try {
      if (stream && joined && gamepads(joined.permission)) {
        stream.pollPads(navigator.getGamepads?.() ?? [], performance.now(), isGuestGamepadPaused(document.hidden, windowFocused));
      }
    } catch (error) {
      console.error('Guest gamepad disconnect release failed:', error);
    }
    syncPadLoop?.();
  }

  const syncPointerLock = () => surfaceInput.syncPointerLock();
  const onPointerLockError = () => surfaceInput.syncPointerLock();
  const togglePointerLock = (event?: MouseEvent) => surfaceInput.togglePointerLock(event);
  const key = (event: KeyboardEvent, down: boolean) => surfaceInput.key(event, down);
  const pointer = (event: PointerEvent) => surfaceInput.pointer(event);
  const pressed = (mask: number) => surfaceInput.pressed(mask);
  const wheel = (event: WheelEvent) => surfaceInput.wheel(event);

  /** Shows the bar, and hides it again after a while unless the pointer or the focus is on it. */
  function wake() {
    barShown = true;
    clearTimeout(barTimer);
    barTimer = setTimeout(() => (barShown = barHeld), BAR_MS);
  }

  function hold(held: boolean) {
    barHeld = held;
    wake();
  }

  const inWakeBand = (event: PointerEvent) =>
    event.clientY - (playerRect.read()?.top ?? 0) <= WAKE_BAND_PX;

  // A view-only guest gets the bar on any move, like a video player. While playing or typing,
  // mouse and touch only wake `.bar` when starting or hovering inside the top wake band.
  function stagePointerDown(event: PointerEvent) {
    if (pointerLocked && event.pointerType === 'mouse') return;
    touchStartedInWakeBand = inWakeBand(event);
    if (!playing || touchStartedInWakeBand) wake();
  }

  function stagePointerMove(event: PointerEvent) {
    if (pointerLocked) return;
    if (!playing) {
      wake();
      return;
    }
    if (event.pointerType === 'mouse' ? inWakeBand(event) : touchStartedInWakeBand && inWakeBand(event)) wake();
  }

  $effect(() => {
    if (video && joined) return cropPadding(video, { width: joined.width, height: joined.height });
  });

  function focused() {
    windowFocused = !document.hidden;
    syncPadLoop?.();
  }

  function surfaceBlurred() {
    surfaceFocused = false;
    surfaceInput.resetButtons();
    exitPointerLock();
    try {
      stream?.releaseAll();
    } catch (error) {
      console.error('Guest surface blur input release failed:', error);
    }
  }

  function blurred() {
    windowFocused = false;
    surfaceFocused = false;
    surfaceInput.resetButtons();
    syncPadLoop?.();
    exitPointerLock();
    try {
      stream?.releaseAll();
    } catch (error) {
      console.error('Guest blur input release failed:', error);
    }
    try {
      if (joined && gamepads(joined.permission)) {
        stream?.pollPads(navigator.getGamepads?.() ?? [], performance.now(), true);
      }
    } catch (error) {
      console.error('Guest blur gamepad release failed:', error);
    }
  }

  onMount(() => {
    // Edge on Xbox hands the pad to the page only when asked; it moves a pointer otherwise.
    const xbox = navigator as Navigator & { gamepadInputEmulation?: string };
    if ('gamepadInputEmulation' in xbox) xbox.gamepadInputEmulation = 'gamepad';
    canPointerLock = typeof document.documentElement.requestPointerLock === 'function';
    windowFocused = initialWindowFocused();
    connectedPads = countConnectedPads();
  });

  onDestroy(() => {
    gone = true;
    exitPointerLock();
    cursor.reset();
    clearTimeout(retry);
    clearTimeout(barTimer);
    clearTimeout(diagTimer);
    if (!stream) return;
    stream.leave();
    stopped();
  });
</script>

<script module lang="ts">
  export function initialWindowFocused(): boolean {
    return typeof document !== 'undefined' && typeof document.hasFocus === 'function'
      ? document.hasFocus()
      : true;
  }

  export function isGuestGamepadPaused(hidden: boolean, windowFocused: boolean): boolean {
    return hidden || !windowFocused;
  }

  export function shouldResumeGuestGamepadLoop(
    connectedPads: number,
    hidden: boolean,
    windowFocused: boolean,
  ): boolean {
    return connectedPads > 0 && !isGuestGamepadPaused(hidden, windowFocused);
  }
</script>

<!-- Leaving the page ends the stream and lets go of its tracks. -->
<svelte:window
  onblur={blurred}
  onfocus={focused}
  onresize={syncCursor}
  ongamepadconnected={onGamepadConnected}
  ongamepaddisconnected={onGamepadDisconnected}
  onpagehide={() => {
    stream?.leave();
    stopped();
  }}
/>
<svelte:document
  onfullscreenchange={() => {
    fullscreen = !!document.fullscreenElement;
    videoRect.invalidate();
    surfaceRect.invalidate();
    playerRect.invalidate();
    syncCursor();
  }}
  onpointerlockchange={syncPointerLock}
  onpointerlockerror={onPointerLockError}
  onvisibilitychange={() => {
    if (document.hidden) blurred();
    else {
      windowFocused = initialWindowFocused();
      syncPadLoop?.();
    }
  }}
/>

<main class="media-plane" class:live={phase === 'streaming'}>
  {#if phase !== 'streaming'}
    <GuestJoinCard phase={token ? phase : 'incomplete'} bind:name {waiting} {ended} {permission} onjoin={join} onleave={leave} />
  {/if}

  {#if token}
    <section
      class="player"
      bind:this={player}
      hidden={phase !== 'streaming'}
      aria-label="The host's stream"
      onpointermove={stagePointerMove}
      onpointerdown={stagePointerDown}
    >
      <!-- The picture takes every key and pointer event while it has the focus, when the invite allows them. -->
      <!-- svelte-ignore a11y_no_noninteractive_tabindex, a11y_no_noninteractive_element_interactions -->
      <div
        class="surface"
        bind:this={surface}
        tabindex="0"
        role="application"
        aria-label="Stream picture. Keys and the mouse go to the PC while it has the focus; Ctrl+Alt+Shift+Z gives the keyboard back."
        style:cursor={phase === 'streaming' && typing ? (pointerLocked ? 'none' : surfaceFocused && cursorCss ? cursorCss : null) : null}
        onfocus={() => (surfaceFocused = true)}
        onkeydown={(event) => key(event, true)}
        onkeyup={(event) => key(event, false)}
        onpointermove={pointer}
        onpointerdown={pointer}
        onpointerup={pointer}
        onpointercancel={() => pressed(0)}
        onwheel={wheel}
        oncontextmenu={(event) => event.preventDefault()}
        onblur={surfaceBlurred}
      >
        <video id="guest-video" bind:this={video} autoplay playsinline onresize={syncCursor}></video>
        {#if overlayCursor && phase === 'streaming' && !pointerLocked && (!typing || !surfaceFocused)}
          <img
            class="remote-cursor"
            src={overlayCursor.url}
            alt=""
            aria-hidden="true"
            style:width="{overlayCursor.width}px"
            style:height="{overlayCursor.height}px"
            style:transform="translate3d({overlayCursor.x}px, {overlayCursor.y}px, 0)"
          />
        {/if}
      </div>
      {#if surfaceFocused && phase === 'streaming'}<p class="escape-hint" role="status">Ctrl+Alt+Shift+Z gives the keyboard back to this page</p>{/if}
      {#if paused}
        <div class="paused">
          <Button variant="primary" icon="play" onclick={() => video?.srcObject instanceof MediaStream && play(video.srcObject)}>Play</Button>
        </div>
      {/if}
      {#if statsOn && phase === 'streaming'}
        <div class="stats-layer" class:below-bar={barShown || paused} style:--guest-bar-h="{barHeight}px">
          <PlayStatsCapsule {stats} codec={codecLabel} oncopy={copyDiagnostics} />
        </div>
      {/if}
      <!-- The stream's bar: solid, never a blur over the picture, and gone once nobody reaches for it. -->
      <div
        class="bar"
        class:shown={barShown || paused}
        role="toolbar"
        aria-label="Stream controls"
        tabindex="-1"
        bind:clientHeight={barHeight}
        onfocusin={() => hold(true)}
        onfocusout={() => hold(false)}
        onpointerenter={() => hold(true)}
        onpointerleave={() => hold(false)}
      >
        {#if joined}
          <span class="who">
            <span class="name">{joined.name}</span>
            <Badge tone={joined.permission === 'view' ? 'neutral' : 'accent'}>{PERMISSION_TEXT[joined.permission] ?? joined.permission}</Badge>
          </span>
          <span class="mode">{joined.codec} · {joined.width}×{joined.height} · {joined.fps} fps</span>
        {/if}
        <span class="spacer"></span>
        <div class="bar-actions">
          {#if typing && canPointerLock}
            <Button variant={pointerLockPref ? 'primary' : 'secondary'} icon="lock" pressed={pointerLockPref} onclick={togglePointerLock}>
              {pointerLocked ? 'Unlock mouse' : pointerLockPref ? 'Lock mouse: On' : 'Lock mouse'}
            </Button>
          {/if}
          {#if typeof player?.requestFullscreen === 'function'}
            <Button icon="fullscreen" onclick={toggleFullscreen}>{fullscreen ? 'Exit full screen' : 'Full screen'}</Button>
          {/if}
          <Button variant={statsOn ? 'primary' : 'secondary'} icon="stats" pressed={statsOn} onclick={toggleStats}>Stats</Button>
          <Button variant="secondary" icon={diagCopied ? 'check' : 'copy'} onclick={copyDiagnostics}>
            {diagCopied ? 'Copied' : 'Copy diagnostics'}
          </Button>
          <div class="volume-control" role="group" aria-label="Stream volume">
            <Button icon={muted ? 'mute' : 'sound'} onclick={toggleMute}>{muted ? 'Unmute' : 'Mute'}</Button>
            <input
              type="range"
              class="volume-slider"
              aria-label="Stream volume"
              aria-valuetext="{volumePercent}%"
              min="0"
              max="1"
              step="0.05"
              value={shownVolume}
              oninput={(event) => setVolume(Number(event.currentTarget.value))}
            />
            <span class="volume-pct" aria-hidden="true">{volumePercent}%</span>
          </div>
          <Button variant="danger" icon="signout" onclick={leave}>Leave</Button>
        </div>
      </div>
    </section>
  {/if}
</main>

<style>
  :global(body) {
    background: var(--media-bg);
  }
  main {
    display: grid;
    align-content: center;
    justify-items: center;
    min-height: 100vh;
    box-sizing: border-box;
    padding: var(--space-6) var(--space-4);
    background-repeat: no-repeat;
  }
  main.live {
    padding: 0;
  }
  .player {
    position: fixed;
    inset: 0;
    background: var(--media-black);
  }
  .player[hidden] {
    display: none;
  }
  .surface {
    position: absolute;
    inset: 0;
    overflow: hidden;
    outline: none;
    touch-action: none;
  }
  /* The picture swallows the keyboard, so its focus ring sits inside the picture where it is seen. */
  .surface:focus-visible {
    outline: none;
    box-shadow: var(--ring-media-focus);
  }
  .escape-hint {
    position: absolute;
    bottom: max(3vh, env(safe-area-inset-bottom));
    left: 50%;
    z-index: var(--z-raised);
    transform: translateX(-50%);
    max-width: 90vw;
    box-sizing: border-box;
    margin: 0;
    padding: 0.5em 1em;
    border: 1px solid var(--media-line);
    border-radius: var(--radius-pill);
    background: var(--media-panel);
    box-shadow: var(--media-shadow);
    color: var(--media-ink);
    font-size: 0.8em;
    text-align: center;
    pointer-events: none;
  }
  video {
    display: block;
    width: 100%;
    height: 100%;
    object-fit: contain;
    pointer-events: none;
  }
  .remote-cursor {
    position: absolute;
    left: 0;
    top: 0;
    pointer-events: none;
    user-select: none;
    will-change: transform;
  }
  .paused {
    position: absolute;
    inset: 0;
    z-index: var(--z-base);
    display: grid;
    place-items: center;
    background: var(--media-scrim-soft);
  }
  .bar {
    position: absolute;
    top: max(var(--space-3), env(safe-area-inset-top));
    inset-inline: max(var(--space-3), env(safe-area-inset-left)) max(var(--space-3), env(safe-area-inset-right));
    z-index: var(--z-raised);
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-2) var(--space-3);
    max-width: 86rem;
    margin: 0 auto;
    padding-block: var(--space-2);
    padding-inline: var(--space-4) var(--space-2);
    border: 1px solid var(--media-line-strong);
    border-radius: var(--radius-lg);
    background: var(--media-panel);
    box-shadow: var(--media-edge), var(--media-shadow);
    opacity: 0;
    transform: translateY(calc(-100% - var(--space-4)));
    pointer-events: none;
    transition:
      opacity var(--duration-base) var(--ease-standard),
      transform var(--duration-base) var(--ease-standard);
  }
  .bar-actions {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-2);
  }
  .stats-layer {
    position: absolute;
    inset: 0;
    z-index: var(--z-raised);
    font-size: var(--text-lg);
    pointer-events: none;
    transition: transform var(--duration-base) var(--ease-standard);
  }
  .stats-layer :global(.capsule) {
    top: max(var(--space-3), env(safe-area-inset-top));
  }
  .stats-layer.below-bar {
    transform: translateY(calc(var(--guest-bar-h, 0px) + var(--space-3)));
  }
  @media (prefers-reduced-motion: reduce) {
    .stats-layer {
      transition: none;
    }
  }
  .volume-control {
    display: inline-flex;
    align-items: center;
    gap: var(--space-2);
    padding-inline-end: var(--space-2);
    border: 1px solid var(--media-line);
    border-radius: var(--radius);
    background: var(--media-panel-raised);
  }
  .volume-control :global(.button) {
    border: 0;
    background: transparent;
  }
  .volume-slider {
    width: 5.5rem;
    min-height: var(--control-height);
    margin: 0;
    accent-color: var(--media-accent);
    cursor: pointer;
    background: transparent;
  }
  .volume-slider:focus-visible {
    outline: var(--focus-width) solid var(--media-focus);
    outline-offset: var(--focus-offset);
    border-radius: var(--radius-xs);
  }
  .volume-pct {
    min-width: 2.5rem;
    text-align: end;
    color: var(--media-ink-2);
    font-size: var(--text-xs);
    font-weight: var(--weight-semibold);
    font-variant-numeric: tabular-nums;
  }
  .bar.shown,
  .bar:focus-within {
    opacity: 1;
    transform: none;
    pointer-events: auto;
  }
  /* Reduced motion: the bar fades in place instead of sliding in. */
  @media (prefers-reduced-motion: reduce) {
    .bar {
      transform: none;
      transition: none;
    }
  }
  .who {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    min-width: 0;
  }
  .name {
    overflow: hidden;
    font-weight: var(--weight-semibold);
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .mode {
    padding: 2px var(--space-2);
    border: 1px solid var(--media-line);
    border-radius: var(--radius-pill);
    background: var(--media-panel-raised);
    color: var(--media-ink-2);
    font-size: var(--text-xs);
    font-variant-numeric: tabular-nums;
    white-space: nowrap;
  }
  .spacer {
    flex: 1;
  }
  /* A tablet drops the mode line; a phone puts the guest above a crisp two-column button deck. */
  @media (max-width: 1240px) {
    .mode {
      display: none;
    }
  }
  @media (max-width: 600px) {
    .bar {
      padding: var(--space-2);
    }
    .who {
      flex: 1 1 100%;
      padding: var(--space-1) var(--space-2) 0;
    }
    .spacer {
      display: none;
    }
    .bar-actions {
      display: grid;
      grid-template-columns: repeat(2, minmax(0, 1fr));
      width: 100%;
    }
    .volume-control {
      grid-column: 1 / -1;
      display: grid;
      grid-template-columns: auto minmax(0, 1fr) auto;
      width: 100%;
    }
    .volume-slider {
      width: 100%;
    }
    .bar-actions > :global(:nth-child(odd):has(+ .volume-control)),
    .bar-actions > :global(:last-child:nth-child(odd)) {
      grid-column: 1 / -1;
    }
    .bar :global(.button) {
      width: 100%;
      min-width: 0;
      padding-inline: var(--space-2);
      white-space: nowrap;
    }
  }
</style>
