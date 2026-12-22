<script lang="ts">
  // Standalone Browser Workstation (/work/): isolated from the admin console, /play/ and /guest/.
  // Uses explicit expiring authorization via /work/auth and signalling via /work/signal.
  import { onDestroy, onMount, tick, untrack } from 'svelte';
  import Dialog from '../components/Dialog.svelte';
  import AgentActiveOverlay, { type WorkAgentState } from './AgentActiveOverlay.svelte';
  import WorkAudiencePanel from './WorkAudiencePanel.svelte';
  import WorkAuthCard from './WorkAuthCard.svelte';
  import WorkClipboardPanel from './WorkClipboardPanel.svelte';
  import WorkDiagnosticsCard from './WorkDiagnosticsCard.svelte';
  import WorkDisplayPanel from './WorkDisplayPanel.svelte';
  import WorkFilesPanel, { type WorkTransferRecord } from './WorkFilesPanel.svelte';
  import WorkToolbar from './WorkToolbar.svelte';
  import { neutral } from '../lib/neutral';
  import { CursorController, overlayPosition } from '../lib/webrtc/cursor';
  import { CachedRect, exitPointerLock } from '../lib/webrtc/input';
  import { readStats, type Look, type StreamStats } from '../lib/webrtc/stats';
  import { createSurfaceInput } from '../lib/webrtc/surface-input';
  import { SignallingError } from '../lib/webrtc/signalling';
  import {
    INPUT_RELEASE_SHORTCUT_LABEL,
    authorizeWorkSession,
    buildWorkDiagnostics,
    checkWorkGrantExpiry,
    describeWorkEnding,
    detectBrowserCapabilities,
    effectiveWorkCapabilities,
    isAgentPanicShortcut,
    isInputReleaseShortcut,
    remainingApprovalSeconds,
    remainingGrantSeconds,
    resolveWorkUploadDestination,
    workSignalUrl,
    WorkStream,
    type WorkAudienceMember,
    type WorkAuthGrant,
    type WorkAuthRequest,
    type WorkBrowserCapabilities,
    type WorkClipboardImage,
    type WorkDisplayConfig,
    type WorkEnding,
    type WorkFileDownloaded,
    type WorkFileOffer,
    type WorkFileTransferUpdate,
    type WorkFolderEntry,
    type WorkFolderListing,
    type WorkIndicators,
    type WorkPhase,
    type WorkRole,
    type WorkSharedFolder,
    type WorkTheme,
  } from '../lib/webrtc/work';

  const BAR_HIDE_MS = 4000;
  const WAKE_BAND_PX = 64;
  const STATS_INTERVAL_MS = 1000;
  const MAX_TRANSFER_HISTORY = 24;
  const MAX_FOLDER_ENTRIES = 5000;
  const THEME_KEY = 'rubylight.work.theme';

  type WorkDrawer = 'display' | 'clipboard' | 'files' | 'audience' | 'diagnostics' | null;

  let phase = $state<WorkPhase>('auth');
  let code = $state('');
  let deviceName = $state(defaultBrowserDeviceName());
  let requestedRole = $state<WorkRole>('controller');
  let authError = $state('');
  let authBusy = $state(false);
  let theme = $state<WorkTheme>(loadTheme());

  let grant = $state.raw<WorkAuthGrant | null>(null);
  let ending = $state.raw<WorkEnding | null>(null);
  let connectionState = $state('disconnected');
  let now = $state(Date.now());
  let notice = $state('');
  let noticeHeight = $state(0);

  // Per-attachment immutable generation token + AbortController (B2, H6).
  let activeAttachmentId = $state(0);
  let attachmentController: AbortController | null = null;
  let activeAttachmentSignal = $state.raw<AbortSignal | null>(null);

  // Retained WebRTC streams bound reactively once <video>/<audio> mount (B1).
  let activeVideoStream = $state.raw<MediaStream | null>(null);
  let activeAudioStream = $state.raw<MediaStream | null>(null);
  let hasDedicatedAudioTrack = $state(false);
  let audioBlocked = $state(false);
  let controlReady = $state(false);
  let transportSuspended = $state(false);

  let muted = $state(false);
  let volume = $state(1);
  let fullscreen = $state(false);
  let barVisible = $state(true);
  let barPinned = $state(false);
  let toolbarHeight = $state(0);
  let barHeld = false;
  let barTimer: ReturnType<typeof setTimeout> | undefined;
  let activeDrawer = $state<WorkDrawer>(null);
  let paused = $state(false);

  // Display / presentation confirmation state (H7, H8).
  let applyingDisplay = $state(false);
  let displayError = $state('');
  let switchingPresentation = $state(false);

  // Clipboard drawer state (explicit gesture only; cleared on disconnect/revocation/expiry).
  let receivedClipboardText = $state('');
  let receivedClipboardImage = $state.raw<WorkClipboardImage | null>(null);
  let clipboardStatus = $state('');
  let clipboardUnread = $state(false);

  // Files drawer state (cleared + Blob URLs revoked on disconnect/revocation/expiry).
  let sharedFolders = $state<WorkSharedFolder[]>([]);
  let activeShareId = $state<number | null>(null);
  let folderListing = $state.raw<WorkFolderListing | null>(null);
  let loadingFolder = $state(false);
  let loadingMoreFolder = $state(false);
  let folderError = $state('');
  let activePolicyRevision: number | undefined = undefined;
  let folderRequestSeq = 0;
  let fileOffers = $state<WorkFileOffer[]>([]);
  let transfers = $state<WorkTransferRecord[]>([]);
  const uploadControllers = new Map<string, AbortController>();
  const requestedDownloadIds = new Set<string>();
  const objectUrls = new Set<string>();
  let localTransferSeq = 0;

  let confirmDialog = $state<'restart' | 'end' | 'share-desktop' | null>(null);
  let confirmAttachmentId = 0;
  let pendingPresentationId = $state<string | null>(null);

  let indicators = $state<WorkIndicators>({
    microphoneActive: false,
    recordingActive: false,
    sharingDesktop: false,
    viewerCount: 0,
    inputCaptured: false,
  });

  let browserCaps = $state<WorkBrowserCapabilities>(detectBrowserCapabilities());
  let stats = $state.raw<StreamStats | null>(null);
  let agentState = $state<WorkAgentState | null>(null);
  let agentBusy = $state(false);
  let agentTakeoverBusy = $state(false);
  let agentActionSeq = 0;
  let activeTakeoverSeq = 0;
  let activeTakeoverController: AbortController | null = null;
  let activeNonTakeoverController: AbortController | null = null;
  let agentPollTimer: ReturnType<typeof setTimeout> | undefined;
  let agentCsrfToken = '';
  let statsLook: Look | null = null;
  let statsTimer: ReturnType<typeof setTimeout> | undefined;
  let clockTimer: ReturnType<typeof setInterval> | undefined;
  let expiryTimer: ReturnType<typeof setTimeout> | undefined;

  let video = $state<HTMLVideoElement>();
  let audioEl = $state<HTMLAudioElement>();
  let surface = $state<HTMLDivElement>();
  let stage = $state<HTMLElement>();
  let fileInput = $state<HTMLInputElement>();

  let stream: WorkStream | null = null;
  let connectController: AbortController | null = null;
  let surfaceFocused = $state(false);
  let pointerLocked = $state(false);
  let pointerLockPref = $state(false);
  let cursorCss = $state('');
  let overlayCursor = $state.raw<{ url: string; width: number; height: number; x: number; y: number } | null>(null);

  const videoRect = new CachedRect();
  const surfaceRect = new CachedRect();
  const stageRect = new CachedRect();

  const effectiveCaps = $derived(
    grant ? effectiveWorkCapabilities(grant.role, grant.permissions, browserCaps) : null,
  );
  const canControl = $derived(Boolean(effectiveCaps?.control));
  const remainingGrantSec = $derived(grant ? remainingGrantSeconds(grant, now) : 0);
  const approvalRemainingSec = $derived(grant ? remainingApprovalSeconds(grant, now) : null);
  const activeDisplay = $derived(
    grant?.displays.find((d) => d.id === grant?.activeDisplayId) ?? grant?.displays[0] ?? null,
  );
  const activeDisplayTarget = $derived(
    activeDisplay ? { width: activeDisplay.width, height: activeDisplay.height } : null,
  );
  const viewerMembers = $derived(grant ? grant.audience.filter((m) => m.role === 'viewer') : []);
  const viewerCount = $derived(viewerMembers.length);
  const activePresentationIsDesktop = $derived.by(() => {
    if (!grant?.activePresentationId) return false;
    if (grant.activePresentationId === 'desktop') return true;
    const match = grant.presentations.find((p) => p.id === grant?.activePresentationId);
    return match?.kind === 'desktop';
  });
  const activeTransferCount = $derived(
    transfers.filter(
      (item) =>
        item.state === 'offered' ||
        item.state === 'accepted' ||
        item.state === 'in_progress' ||
        item.state === 'verifying',
    ).length,
  );
  const inputCaptured = $derived(
    phase === 'streaming' &&
      !transportSuspended &&
      canControl &&
      confirmDialog === null &&
      activeDrawer === null &&
      (surfaceFocused || pointerLocked),
  );
  const effectiveIndicators = $derived<WorkIndicators>({
    ...indicators,
    sharingDesktop: indicators.sharingDesktop || activePresentationIsDesktop,
    viewerCount,
    inputCaptured,
  });
  const diagnosticItems = $derived(
    activeDrawer === 'diagnostics'
      ? buildWorkDiagnostics(grant, browserCaps, effectiveCaps, connectionState, now)
      : [],
  );

  const surfaceInput = createSurfaceInput({
    isActive: () => inputCaptured,
    getSurface: () => surface,
    getVideo: () => video,
    getStream: () => stream,
    getVideoRect: () => videoRect,
    getTargetSize: () => activeDisplayTarget,
    getPointerLockPref: () => pointerLockPref,
    setPointerLockPref: (v) => (pointerLockPref = v),
    getPointerLocked: () => pointerLocked,
    setPointerLocked: (v) => {
      pointerLocked = v;
    },
    canLock: () => canControl && browserCaps.pointerLock,
    onUnlocked: () => wakeToolbar(),
    onEscape: () => releaseLocalInput(),
  });

  function beginAttachment(): { id: number; signal: AbortSignal } {
    invalidateAttachment('superseded');
    activeAttachmentId += 1;
    const ctrl = new AbortController();
    attachmentController = ctrl;
    activeAttachmentSignal = ctrl.signal;
    return { id: activeAttachmentId, signal: ctrl.signal };
  }

  function invalidateAttachment(reason = 'attachment-closed') {
    activeAttachmentId += 1;
    const prev = attachmentController;
    attachmentController = null;
    activeAttachmentSignal = null;
    if (prev && !prev.signal.aborted) {
      prev.abort(reason);
    }
  }

  function isAttachmentCurrent(id: number, signal?: AbortSignal | null): boolean {
    return (
      id > 0 &&
      id === activeAttachmentId &&
      !signal?.aborted &&
      grant !== null &&
      Date.now() < grant.expiresAtMs
    );
  }

  $effect(() => {
    videoRect.setElement(video);
    return () => videoRect.destroy();
  });
  $effect(() => {
    surfaceRect.setElement(surface);
    return () => surfaceRect.destroy();
  });
  $effect(() => {
    stageRect.setElement(stage);
    return () => stageRect.destroy();
  });

  // B1: Bind retained video stream reactively as soon as <video> mounts (even when ontrack fired pre-mount).
  $effect(() => {
    const el = video;
    const media = activeVideoStream;
    if (!el) return;
    if (el.srcObject !== media) {
      el.srcObject = media;
    }
    if (media && phase === 'streaming') {
      untrack(() => syncAudioElements());
      const attempt = el.play();
      if (attempt && typeof attempt.then === 'function') {
        void attempt.then(
          () => {
            if (video === el && activeVideoStream === media) paused = false;
          },
          () => {
            if (video === el && activeVideoStream === media) paused = true;
          },
        );
      }
    }
  });

  // B1: Bind retained work-audio stream reactively as soon as <audio> mounts and surface autoplay failure.
  $effect(() => {
    const el = audioEl;
    const media = activeAudioStream;
    if (!el) return;
    if (el.srcObject !== media) {
      el.srcObject = media;
    }
    if (media && phase === 'streaming') {
      const allowPlayback = untrack(() => {
        syncAudioElements();
        return Boolean(effectiveCaps?.playback) && !muted && volume > 0;
      });
      if (allowPlayback) {
        const attempt = el.play();
        if (attempt && typeof attempt.then === 'function') {
          void attempt.then(
            () => {
              if (audioEl === el && activeAudioStream === media) audioBlocked = false;
            },
            () => {
              if (audioEl === el && activeAudioStream === media) audioBlocked = true;
            },
          );
        }
      } else {
        audioBlocked = false;
      }
    }
  });

  // Re-sync mute/volume routing if host playback capability or dedicated audio track availability changes.
  $effect(() => {
    void effectiveCaps?.playback;
    void hasDedicatedAudioTrack;
    untrack(() => syncAudioElements());
  });

  function syncAudioElements() {
    const allowPlayback = Boolean(effectiveCaps?.playback);
    const clampedVolume = Math.max(0, Math.min(1, volume));
    const effectiveMuted = muted || !allowPlayback || clampedVolume === 0;
    stream?.setPlaybackEnabled(!effectiveMuted);
    if (audioEl && hasDedicatedAudioTrack) {
      audioEl.muted = effectiveMuted;
      audioEl.volume = clampedVolume;
      if (video) video.muted = true;
    } else if (video) {
      if (audioEl) audioEl.muted = true;
      video.muted = effectiveMuted;
      video.volume = clampedVolume;
    }
    if (effectiveMuted) {
      audioBlocked = false;
    }
  }

  function tryResumeAudioPlayback() {
    const allowPlayback = Boolean(effectiveCaps?.playback) && !muted && volume > 0;
    if (!allowPlayback) {
      audioBlocked = false;
      return;
    }
    const target = hasDedicatedAudioTrack ? audioEl : video;
    if (!target) return;
    syncAudioElements();
    const attempt = target.play();
    if (attempt && typeof attempt.then === 'function') {
      void attempt.then(
        () => {
          audioBlocked = false;
        },
        () => {
          audioBlocked = true;
        },
      );
    }
  }

  function handleResumeAudio() {
    if (!effectiveCaps?.playback) return;
    if (muted) muted = false;
    if (volume === 0) volume = 1;
    tryResumeAudioPlayback();
  }

  function syncCursor(event?: Event) {
    if (event) {
      videoRect.invalidate();
      surfaceRect.invalidate();
      stageRect.invalidate();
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
    const pos = overlayPosition(
      ov.xNorm,
      ov.yNorm,
      { left: vRect.left - sRect.left, top: vRect.top - sRect.top, width: vRect.width, height: vRect.height },
      size,
      size,
    );
    overlayCursor = pos
      ? { url: ov.url, width: ov.width, height: ov.height, x: pos.x - ov.hotspotX, y: pos.y - ov.hotspotY }
      : null;
  }
  const cursor = new CursorController(syncCursor);

  function defaultBrowserDeviceName(): string {
    if (typeof navigator === 'undefined') return 'Browser Workstation';
    const ua = navigator.userAgent;
    const browser = /Edg\//.test(ua)
      ? 'Edge'
      : /Firefox\//.test(ua)
        ? 'Firefox'
        : /Chrome\//.test(ua)
          ? 'Chrome'
          : /Safari\//.test(ua)
            ? 'Safari'
            : 'Browser';
    const os = /Windows/.test(ua)
      ? 'Windows'
      : /Mac OS X/.test(ua)
        ? 'macOS'
        : /Linux/.test(ua)
          ? 'Linux'
          : '';
    return os ? `${browser} on ${os}` : `${browser} Workstation`;
  }

  function loadTheme(): WorkTheme {
    try {
      const saved = localStorage.getItem(THEME_KEY);
      if (saved === 'light' || saved === 'dark' || saved === 'system') return saved;
    } catch {
      // Site storage unavailable.
    }
    return 'system';
  }

  function applyTheme(next: WorkTheme) {
    theme = next;
    if (typeof document !== 'undefined') {
      document.documentElement.dataset.theme = next;
    }
    try {
      localStorage.setItem(THEME_KEY, next);
    } catch {
      // Ignore storage failures.
    }
  }

  function wakeToolbar() {
    barVisible = true;
    clearTimeout(barTimer);
    if (!barPinned) {
      barTimer = setTimeout(() => {
        if (!barHeld && !barPinned && activeDrawer === null) {
          barVisible = false;
        }
      }, BAR_HIDE_MS);
    }
  }

  function holdToolbar(held: boolean) {
    barHeld = held;
    if (held) {
      barVisible = true;
      clearTimeout(barTimer);
    } else {
      wakeToolbar();
    }
  }

  function releaseHeldInputOnly() {
    stream?.releaseAll();
    surfaceInput.resetButtons();
  }

  function releaseLocalInput(silent = false) {
    releaseHeldInputOnly();
    exitPointerLock();
    pointerLocked = false;
    pointerLockPref = false;
    surfaceFocused = false;
    surface?.blur();
    wakeToolbar();
    if (!silent) {
      notice = 'Local keyboard and pointer released.';
    }
  }

  function revokeObjectUrl(url: string | undefined) {
    if (!url) return;
    objectUrls.delete(url);
    try {
      URL.revokeObjectURL(url);
    } catch {
      // Ignore cleanup failures.
    }
  }

  function clearDrawerData() {
    receivedClipboardText = '';
    receivedClipboardImage = null;
    clipboardStatus = '';
    clipboardUnread = false;
    sharedFolders = [];
    activeShareId = null;
    folderListing = null;
    loadingFolder = false;
    loadingMoreFolder = false;
    folderError = '';
    activePolicyRevision = undefined;
    folderRequestSeq += 1;
    fileOffers = [];
    requestedDownloadIds.clear();
    for (const ctrl of uploadControllers.values()) ctrl.abort('session-closed');
    uploadControllers.clear();
    for (const url of objectUrls) {
      try {
        URL.revokeObjectURL(url);
      } catch {
        // Ignore cleanup failures.
      }
    }
    objectUrls.clear();
    transfers = [];
  }

  function openConfirmDialog(kind: 'restart' | 'end' | 'share-desktop', presentationId: string | null = null) {
    releaseLocalInput(true);
    confirmAttachmentId = activeAttachmentId;
    pendingPresentationId = presentationId;
    confirmDialog = kind;
  }

  function closeConfirmDialog() {
    confirmDialog = null;
    confirmAttachmentId = 0;
    pendingPresentationId = null;
  }

  function teardownSession(options?: { clearNotice?: boolean; invalidateToken?: boolean }) {
    if (options?.invalidateToken !== false) {
      invalidateAttachment('teardown');
    }
    clearTimeout(expiryTimer);
    expiryTimer = undefined;
    clearTimeout(statsTimer);
    statsTimer = undefined;
    clearTimeout(agentPollTimer);
    agentPollTimer = undefined;
    clearTimeout(barTimer);
    barTimer = undefined;
    statsLook = null;
    stats = null;
    agentState = null;
    agentBusy = false;
    agentTakeoverBusy = false;
    agentActionSeq += 1;
    activeTakeoverSeq = 0;
    activeTakeoverController?.abort('teardown');
    activeTakeoverController = null;
    activeNonTakeoverController?.abort('teardown');
    activeNonTakeoverController = null;
    closeConfirmDialog();
    applyingDisplay = false;
    displayError = '';
    switchingPresentation = false;
    controlReady = false;
    transportSuspended = false;
    audioBlocked = false;
    if (options?.clearNotice !== false) {
      notice = '';
    }
    cursor.reset();
    surfaceInput.reset();
    exitPointerLock();
    pointerLocked = false;
    pointerLockPref = false;
    surfaceFocused = false;
    hasDedicatedAudioTrack = false;
    activeVideoStream = null;
    activeAudioStream = null;
    activeDrawer = null;
    clearDrawerData();
    indicators = {
      microphoneActive: false,
      recordingActive: false,
      sharingDesktop: false,
      viewerCount: 0,
      inputCaptured: false,
    };
    if (video) video.srcObject = null;
    if (audioEl) audioEl.srcObject = null;
    paused = false;
    if (typeof document !== 'undefined' && document.fullscreenElement) {
      void document.exitFullscreen?.().catch(() => {});
    }
  }

  async function loadSharesAndInitialListing(myId: number, mySignal: AbortSignal | null) {
    const activeStream = stream;
    if (!activeStream || !isAttachmentCurrent(myId, mySignal)) return;
    const canRead = Boolean(effectiveCaps?.filesRead);
    const canWrite = Boolean(effectiveCaps?.filesWrite);
    if (!canRead && !canWrite) return;

    folderError = '';
    try {
      const result = await activeStream.listSharedFolders({ signal: mySignal ?? undefined });
      if (!isAttachmentCurrent(myId, mySignal) || stream !== activeStream) return;
      sharedFolders = result.folders;
      if (result.policyRevision !== undefined) {
        activePolicyRevision = result.policyRevision;
      }
      if (activeShareId === null || !result.folders.some((f) => f.id === activeShareId)) {
        activeShareId = result.folders[0]?.id ?? null;
      }
      if (canRead && activeShareId !== null) {
        await fetchFolderPage(myId, mySignal, activeShareId, '');
      } else {
        folderListing = null;
        loadingFolder = false;
        loadingMoreFolder = false;
      }
    } catch (error) {
      if (!isAttachmentCurrent(myId, mySignal)) return;
      loadingFolder = false;
      loadingMoreFolder = false;
      const msg = error instanceof Error ? error.message : String(error);
      folderError = neutral(msg);
    }
  }

  async function fetchFolderPage(
    myId: number,
    mySignal: AbortSignal | null,
    shareId: number,
    path: string,
    cursorToken?: string,
  ) {
    const activeStream = stream;
    if (!activeStream || !effectiveCaps?.filesRead || !isAttachmentCurrent(myId, mySignal)) return;
    const reqSeq = ++folderRequestSeq;
    const reqPolicyRev = activePolicyRevision;
    folderError = '';
    if (cursorToken) {
      loadingMoreFolder = true;
    } else {
      loadingFolder = true;
    }
    try {
      const page = await activeStream.browseSharedFolder(shareId, path, cursorToken, {
        signal: mySignal ?? undefined,
        policyRevision: reqPolicyRev,
      });
      if (
        !isAttachmentCurrent(myId, mySignal) ||
        stream !== activeStream ||
        reqSeq !== folderRequestSeq ||
        activePolicyRevision !== reqPolicyRev ||
        page.shareId !== shareId ||
        page.path !== path
      ) {
        return;
      }
      if (cursorToken && folderListing && folderListing.shareId === shareId && folderListing.path === path) {
        const seen = new Set(folderListing.entries.map((entry) => entry.path));
        const merged = [...folderListing.entries];
        for (const entry of page.entries) {
          if (merged.length >= MAX_FOLDER_ENTRIES) break;
          if (!seen.has(entry.path)) {
            seen.add(entry.path);
            merged.push(entry);
          }
        }
        folderListing = {
          shareId: page.shareId,
          path: page.path,
          entries: merged,
          nextCursor: merged.length >= MAX_FOLDER_ENTRIES ? undefined : page.nextCursor,
        };
      } else {
        folderListing = page;
      }
    } catch (error) {
      if (!isAttachmentCurrent(myId, mySignal) || reqSeq !== folderRequestSeq) return;
      const isPolicyChanged = error instanceof SignallingError && error.code === 'policy-changed';
      const msg = error instanceof Error ? error.message : String(error);
      folderError = neutral(msg);
      if (isPolicyChanged) {
        folderListing = null;
        void loadSharesAndInitialListing(myId, mySignal);
      }
    } finally {
      if (isAttachmentCurrent(myId, mySignal) && reqSeq === folderRequestSeq) {
        loadingFolder = false;
        loadingMoreFolder = false;
      }
    }
  }

  function toggleDrawer(target: Exclude<WorkDrawer, null>) {
    if (activeDrawer === target) {
      activeDrawer = null;
      wakeToolbar();
      return;
    }
    releaseLocalInput(true);
    activeDrawer = target;
    if (target === 'display') {
      displayError = '';
    } else if (target === 'clipboard') {
      clipboardUnread = false;
    } else if (target === 'files' && stream) {
      if (controlReady) {
        void loadSharesAndInitialListing(activeAttachmentId, activeAttachmentSignal);
      } else {
        folderError = 'Waiting for workstation control channel…';
      }
    }
    wakeToolbar();
  }

  function parseWorkAgentPayload(raw: unknown): WorkAgentState | null {
    if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return null;
    const obj = raw as Record<string, unknown>;
    const candidate =
      obj.agent && typeof obj.agent === 'object' && !Array.isArray(obj.agent)
        ? (obj.agent as Record<string, unknown>)
        : obj.session &&
            typeof obj.session === 'object' &&
            !Array.isArray(obj.session) &&
            (obj.session as Record<string, unknown>).agent &&
            typeof (obj.session as Record<string, unknown>).agent === 'object'
          ? ((obj.session as Record<string, unknown>).agent as Record<string, unknown>)
          : null;
    if (!candidate) return null;
    const recent_actions = Array.isArray(candidate.recent_actions)
      ? candidate.recent_actions
          .filter((item): item is Record<string, unknown> => Boolean(item && typeof item === 'object' && !Array.isArray(item)))
          .slice(-5)
          .map((item) => ({
            timestamp_ms: typeof item.timestamp_ms === 'number' && Number.isFinite(item.timestamp_ms) ? Math.trunc(item.timestamp_ms) : 0,
            tool: typeof item.tool === 'string' && item.tool.trim() ? neutral(item.tool.trim()) : 'action',
            summary: typeof item.summary === 'string' ? neutral(item.summary.trim()) : '',
            outcome: typeof item.outcome === 'string' && item.outcome.trim() ? neutral(item.outcome.trim()) : 'ok',
          }))
      : [];
    const awaiting_approval = candidate.awaiting_approval === true;
    const pending_request_id =
      awaiting_approval &&
      typeof candidate.pending_request_id === 'string' &&
      candidate.pending_request_id.trim()
        ? candidate.pending_request_id.trim()
        : null;
    return {
      active: candidate.active === true,
      paused: candidate.paused === true,
      awaiting_approval,
      pending_request_id,
      killed: candidate.killed === true,
      cooldown_remaining_ms:
        typeof candidate.cooldown_remaining_ms === 'number' && Number.isFinite(candidate.cooldown_remaining_ms)
          ? Math.max(0, Math.trunc(candidate.cooldown_remaining_ms))
          : 0,
      hotkey:
        typeof candidate.hotkey === 'string' && candidate.hotkey.trim()
          ? neutral(candidate.hotkey.trim())
          : 'Ctrl+Alt+Esc',
      recent_actions,
    };
  }

  async function refreshAgentConsoleSession(
    signal: AbortSignal,
    timeoutMs = AGENT_CONTROL_TIMEOUT_MS,
  ): Promise<AgentAuthRefreshResult> {
    return runAgentAuthRefresh({
      signal,
      getCsrfToken: () => agentCsrfToken,
      setCsrfToken: (token) => {
        agentCsrfToken = token;
      },
      timeoutMs,
    });
  }

  function startAgentPolling(myId: number, mySignal: AbortSignal) {
    clearTimeout(agentPollTimer);
    const AGENT_POLL_INTERVAL_MS = 2000;
    const poll = async () => {
      if (phase !== 'streaming' || !isAttachmentCurrent(myId, mySignal)) return;
      if (typeof document !== 'undefined' && document.visibilityState !== 'visible') {
        agentPollTimer = setTimeout(() => void poll(), AGENT_POLL_INTERVAL_MS);
        return;
      }
      const pollSeq = agentActionSeq;
      const outcome = await runAgentPollCycle({
        signal: mySignal,
        refreshAuth: (sig) => refreshAgentConsoleSession(sig, AGENT_CONTROL_TIMEOUT_MS),
        onData: (data) => {
          if (isAttachmentCurrent(myId, mySignal) && pollSeq === agentActionSeq && !agentTakeoverBusy) {
            agentState = parseWorkAgentPayload(data);
          }
        },
        timeoutMs: AGENT_POLL_TIMEOUT_MS,
      });
      if (outcome === 'stop') return;
      if (phase === 'streaming' && isAttachmentCurrent(myId, mySignal)) {
        agentPollTimer = setTimeout(() => void poll(), AGENT_POLL_INTERVAL_MS);
      }
    };
    agentPollTimer = setTimeout(() => void poll(), 250);
  }

  async function sendAgentControlAction(
    action: 'pause_agent' | 'takeover_agent' | 'approve_agent' | 'deny_agent' | 'reset_agent',
    successNotice: string,
    failurePrefix: string,
    requestId?: string,
  ): Promise<void> {
    if (!agentState) return;
    const isTakeover = action === 'takeover_agent';
    if (isTakeover) {
      if (agentTakeoverBusy) return;
      activeNonTakeoverController?.abort('superseded-by-takeover');
      activeNonTakeoverController = null;
      agentTakeoverBusy = true;
      agentBusy = true;
    } else {
      if (agentBusy || agentTakeoverBusy) return;
      agentBusy = true;
    }

    const mySeq = ++agentActionSeq;
    if (isTakeover) activeTakeoverSeq = mySeq;
    const myAttachmentId = activeAttachmentId;
    const myAttachmentSignal = activeAttachmentSignal;
    const bounded = createBoundedRequestController(myAttachmentSignal, AGENT_CONTROL_TIMEOUT_MS);
    const reqController = bounded.controller;
    if (isTakeover) {
      activeTakeoverController = reqController;
    } else {
      activeNonTakeoverController = reqController;
    }

    const isStillCurrent = () =>
      mySeq === agentActionSeq && isAttachmentCurrent(myAttachmentId, myAttachmentSignal);

    try {
      const result = await executeAgentControlRequest({
        action,
        requestId,
        signal: reqController.signal,
        didTimeout: bounded.didTimeout,
        getCsrfToken: () => agentCsrfToken,
        setCsrfToken: (token) => {
          agentCsrfToken = token;
        },
        refreshAuth: (sig) => refreshAgentConsoleSession(sig, AGENT_CONTROL_TIMEOUT_MS),
        isStillCurrent,
      });
      if (!isStillCurrent()) return;
      if (result.applied) {
        if (result.hasPayload) {
          agentState = parseWorkAgentPayload(result.payload);
        }
        notice = successNotice;
      }
    } catch (error) {
      if (!isStillCurrent()) return;
      const msg = bounded.didTimeout()
        ? 'Request timed out — try again'
        : error instanceof Error
          ? error.message
          : String(error);
      notice = `${failurePrefix}: ${neutral(msg)}`;
    } finally {
      bounded.cleanup();
      if (activeTakeoverController === reqController) {
        activeTakeoverController = null;
      }
      if (activeNonTakeoverController === reqController) {
        activeNonTakeoverController = null;
      }
      if (isTakeover && activeTakeoverSeq === mySeq) {
        agentTakeoverBusy = false;
      }
      if (mySeq === agentActionSeq) {
        agentBusy = false;
      }
    }
  }

  function startStatsPolling(myId: number, mySignal: AbortSignal) {
    clearTimeout(statsTimer);
    statsLook = null;
    const sample = () => {
      if (!stream || phase !== 'streaming' || !isAttachmentCurrent(myId, mySignal)) return;
      if (typeof document !== 'undefined' && document.hidden) {
        statsLook = null;
        statsTimer = setTimeout(sample, STATS_INTERVAL_MS);
        return;
      }
      const active = stream;
      void active.getStats().then((report) => {
        if (stream !== active || phase !== 'streaming' || !isAttachmentCurrent(myId, mySignal)) return;
        if (report) {
          const result = readStats(report, statsLook, performance.now());
          statsLook = result.look;
          stats = result.stats;
        }
        statsTimer = setTimeout(sample, STATS_INTERVAL_MS);
      });
    };
    statsTimer = setTimeout(sample, STATS_INTERVAL_MS);
  }

  async function handleAuthorize(request: WorkAuthRequest) {
    authError = '';
    authBusy = true;
    ending = null;
    notice = '';
    let issued: WorkAuthGrant;
    try {
      issued = await authorizeWorkSession(request);
    } catch (error) {
      authError = error instanceof Error ? error.message : String(error);
      phase = 'auth';
      authBusy = false;
      return;
    }
    authBusy = false;
    grant = issued;
    sharedFolders = issued.sharedFolders ?? [];
    activeShareId = sharedFolders[0]?.id ?? null;
    code = '';
    await attachWorkstation(issued);
  }

  function handleClipboardTextReceived(myId: number, mySignal: AbortSignal, text: string) {
    if (!isAttachmentCurrent(myId, mySignal) || !effectiveCaps?.clipboardRead) return;
    receivedClipboardText = text;
    clipboardStatus = 'Received text from workstation clipboard.';
    if (activeDrawer !== 'clipboard') clipboardUnread = true;
    notice = 'Workstation clipboard text received. Open Clipboard to copy.';
  }

  function handleClipboardImageReceived(myId: number, mySignal: AbortSignal, image: WorkClipboardImage) {
    if (!isAttachmentCurrent(myId, mySignal) || !effectiveCaps?.clipboardRead || !effectiveCaps.clipboardImage) return;
    receivedClipboardImage = image;
    clipboardStatus = 'Received image from workstation clipboard.';
    if (activeDrawer !== 'clipboard') clipboardUnread = true;
    notice = 'Workstation clipboard image received. Open Clipboard to view or save.';
  }

  function upsertTransfer(record: WorkTransferRecord) {
    const index = transfers.findIndex((item) => item.transferId === record.transferId);
    if (index >= 0) {
      const prev = transfers[index]!;
      const nextRecord = { ...prev, ...record };
      if (prev.downloadUrl && nextRecord.downloadUrl && prev.downloadUrl !== nextRecord.downloadUrl) {
        revokeObjectUrl(prev.downloadUrl);
      }
      const next = [...transfers];
      next[index] = nextRecord;
      transfers = next;
    } else {
      const combined = [record, ...transfers];
      if (combined.length > MAX_TRANSFER_HISTORY) {
        for (const evicted of combined.slice(MAX_TRANSFER_HISTORY)) {
          revokeObjectUrl(evicted.downloadUrl);
        }
      }
      transfers = combined.slice(0, MAX_TRANSFER_HISTORY);
    }
  }

  function handleHostFileOffer(myId: number, mySignal: AbortSignal, offer: WorkFileOffer) {
    if (!isAttachmentCurrent(myId, mySignal) || !effectiveCaps?.filesRead || !effectiveCaps?.clipboardRead) return;
    if (fileOffers.some((existing) => existing.transferId === offer.transferId)) {
      return;
    }
    fileOffers = [offer, ...fileOffers].slice(0, 16);
    const first = offer.files[0];
    const summary = offer.files.length === 1 && first ? `"${first.name}"` : `${offer.files.length} files`;
    notice = `Host offered ${summary} for download. Open Files to accept.`;
  }

  function handleFileTransferUpdate(myId: number, mySignal: AbortSignal, update: WorkFileTransferUpdate) {
    if (!isAttachmentCurrent(myId, mySignal)) return;
    if (!effectiveCaps?.filesRead && !effectiveCaps?.filesWrite) return;
    const existing = transfers.find((item) => item.transferId === update.transferId);
    const isRequestedDownload = requestedDownloadIds.has(update.transferId);
    if (!existing && !isRequestedDownload) {
      return;
    }
    // H1: Terminal transfer states (failed/cancelled/rejected/completed) are sticky —
    // late or generic updates can never revive a timed-out or failed upload to completed.
    if (
      existing &&
      (existing.state === 'failed' ||
        existing.state === 'cancelled' ||
        existing.state === 'rejected' ||
        existing.state === 'completed')
    ) {
      return;
    }
    const direction = existing?.direction ?? (update.transferId.startsWith('wf-') ? 'upload' : 'download');
    if (update.state === 'completed') {
      if (direction === 'upload') {
        if (!uploadControllers.has(update.transferId) || existing?.state !== 'verifying') {
          return;
        }
      } else if (!isRequestedDownload || existing?.state !== 'verifying') {
        return;
      }
    }
    if (update.state === 'failed' || update.state === 'cancelled' || update.state === 'rejected') {
      requestedDownloadIds.delete(update.transferId);
    }
    const name = update.name ?? existing?.name ?? 'file';
    upsertTransfer({
      transferId: update.transferId,
      direction,
      name,
      state: update.state,
      bytesTransferred: update.bytesTransferred ?? existing?.bytesTransferred ?? 0,
      totalBytes: update.totalBytes ?? existing?.totalBytes ?? 0,
      message: update.message,
      downloadUrl: existing?.downloadUrl,
    });
    const label = `"${name}"`;
    switch (update.state) {
      case 'completed':
        notice = `Completed workstation transfer for ${label}.`;
        break;
      case 'verifying':
        notice = update.message || `Verifying ${label}…`;
        break;
      case 'rejected':
        notice = update.message || `Host rejected workstation transfer for ${label}.`;
        break;
      case 'failed':
        notice = update.message || `Workstation transfer failed for ${label}.`;
        break;
      case 'cancelled':
        notice = update.message || `Workstation transfer cancelled for ${label}.`;
        break;
      case 'accepted':
      case 'in_progress':
        if (update.bytesTransferred !== undefined && update.totalBytes && update.totalBytes > 0) {
          const pct = Math.min(100, Math.round((update.bytesTransferred / update.totalBytes) * 100));
          notice = `Transferring ${label} (${pct}%)…`;
        } else if (update.message) {
          notice = update.message;
        }
        break;
      case 'offered':
        if (update.message) notice = update.message;
        break;
    }
  }

  function handleFileDownloaded(myId: number, mySignal: AbortSignal, file: WorkFileDownloaded) {
    if (!isAttachmentCurrent(myId, mySignal) || !effectiveCaps?.filesRead) return;
    // B3 defense-in-depth: never publish or save an unrequested download.
    if (!requestedDownloadIds.has(file.transferId)) return;
    requestedDownloadIds.delete(file.transferId);

    let downloadUrl: string | undefined;
    if (typeof Blob !== 'undefined' && typeof URL !== 'undefined' && typeof URL.createObjectURL === 'function') {
      const copy = new Uint8Array(file.bytes.byteLength);
      copy.set(file.bytes);
      const blob = new Blob([copy.buffer], { type: file.mime });
      downloadUrl = URL.createObjectURL(blob);
      objectUrls.add(downloadUrl);
      if (typeof document !== 'undefined') {
        const anchor = document.createElement('a');
        anchor.href = downloadUrl;
        anchor.download = file.name;
        anchor.click();
      }
    }
    upsertTransfer({
      transferId: file.transferId,
      direction: 'download',
      name: file.name,
      state: 'completed',
      bytesTransferred: file.totalBytes,
      totalBytes: file.totalBytes,
      downloadUrl,
    });
    notice = `Downloaded "${file.name}" from workstation.`;
  }

  async function attachWorkstation(issued: WorkAuthGrant) {
    connectController?.abort('cancelled');
    stream?.teardown();
    stream = null;
    teardownSession({ clearNotice: true, invalidateToken: true });
    grant = issued;
    sharedFolders = issued.sharedFolders ?? [];
    activeShareId = sharedFolders[0]?.id ?? null;

    const { id: myId, signal: mySignal } = beginAttachment();
    const controller = new AbortController();
    connectController = controller;
    const onAttachmentAbort = () => controller.abort('attachment-closed');
    mySignal.addEventListener('abort', onAttachmentAbort, { once: true });

    const waitingApproval = issued.approvalPending;
    phase = waitingApproval ? 'approving' : 'connecting';
    connectionState = waitingApproval ? 'approving' : 'connecting';
    try {
      const live = await WorkStream.connect(
        issued,
        {
          onMedia: (media) => {
            if (!isAttachmentCurrent(myId, mySignal)) return;
            activeVideoStream = media;
            if (video && video.srcObject !== media) {
              video.srcObject = media;
            }
          },
          onAudioStream: (audioMedia) => {
            if (!isAttachmentCurrent(myId, mySignal)) return;
            hasDedicatedAudioTrack = true;
            activeAudioStream = audioMedia;
            if (audioEl && audioEl.srcObject !== audioMedia) {
              audioEl.srcObject = audioMedia;
            }
          },
          onStateChange: (state) => {
            if (!isAttachmentCurrent(myId, mySignal)) return;
            connectionState = state;
          },
          onControlReady: (ready) => {
            if (!isAttachmentCurrent(myId, mySignal)) return;
            controlReady = ready;
            if (ready && activeDrawer === 'files') {
              void loadSharesAndInitialListing(myId, mySignal);
            }
          },
          onTransportSuspended: (suspended) => {
            if (!isAttachmentCurrent(myId, mySignal)) return;
            transportSuspended = suspended;
            if (suspended) {
              exitPointerLock();
              pointerLocked = false;
              surfaceInput.resetButtons();
              surfaceFocused = false;
              surface?.blur();
              notice = 'Workstation connection interrupted — pausing input while reconnecting…';
            } else {
              // H4: Reconcile DOM focus on transport recovery so indicator and forwarding always agree.
              surfaceFocused = Boolean(surface && document.activeElement === surface);
              notice = 'Workstation connection restored.';
            }
          },
          onApproved: (patch) => {
            if (connectController !== controller || !isAttachmentCurrent(myId, mySignal)) return;
            if (grant) grant = { ...grant, ...patch };
            if (phase === 'approving') {
              phase = 'connecting';
              connectionState = 'connecting';
            }
          },
          onGrantUpdated: (patch) => {
            if (!isAttachmentCurrent(myId, mySignal)) return;
            if (grant) grant = { ...grant, ...patch };
          },
          onAudienceUpdated: (audience: WorkAudienceMember[]) => {
            if (!isAttachmentCurrent(myId, mySignal)) return;
            if (grant) grant = { ...grant, audience };
          },
          onIndicatorsUpdated: (patch) => {
            if (!isAttachmentCurrent(myId, mySignal)) return;
            indicators = { ...indicators, ...patch };
          },
          onCursor: (data) => {
            if (!isAttachmentCurrent(myId, mySignal)) return;
            cursor.apply(data);
          },
          onClipboardText: (text) => handleClipboardTextReceived(myId, mySignal, text),
          onClipboardImage: (image) => handleClipboardImageReceived(myId, mySignal, image),
          onSharedFoldersUpdated: (folders, policyRevision) => {
            if (!isAttachmentCurrent(myId, mySignal)) return;
            const revChanged = policyRevision !== undefined && activePolicyRevision !== undefined && policyRevision !== activePolicyRevision;
            if (policyRevision !== undefined) activePolicyRevision = policyRevision;
            sharedFolders = folders;
            if (activeShareId === null || !folders.some((f) => f.id === activeShareId)) {
              activeShareId = folders[0]?.id ?? null;
              folderListing = null;
            } else if (revChanged) {
              folderListing = null;
            }
          },
          onFileOffer: (offer) => handleHostFileOffer(myId, mySignal, offer),
          onFileTransferUpdate: (update) => handleFileTransferUpdate(myId, mySignal, update),
          onFileDownloaded: (file) => handleFileDownloaded(myId, mySignal, file),
          onWorkError: ({ message, policyChanged }) => {
            if (!isAttachmentCurrent(myId, mySignal)) return;
            if (policyChanged) {
              fileOffers = [];
              folderListing = null;
              loadingFolder = false;
              loadingMoreFolder = false;
              folderError = message;
              if (activeDrawer === 'files') {
                void loadSharesAndInitialListing(myId, mySignal);
              }
            }
            notice = message;
          },
          onEnded: (why) => {
            if (myId !== activeAttachmentId) return;
            stream = null;
            teardownSession({ clearNotice: true, invalidateToken: true });
            grant = null;
            ending = why;
            connectionState = 'disconnected';
            phase = why.workstationPreserved ? 'disconnected' : 'ended';
          },
        },
        workSignalUrl(location),
        { signal: controller.signal },
      );
      if (connectController !== controller || !isAttachmentCurrent(myId, mySignal)) {
        live.teardown();
        return;
      }
      connectController = null;
      stream = live;
      // B1: Ensure streams captured synchronously before connect resolved are preserved for mount binding.
      if (!activeVideoStream) activeVideoStream = live.getVideoStream();
      if (live.hasAudioTrack()) {
        hasDedicatedAudioTrack = true;
        if (!activeAudioStream) activeAudioStream = live.getAudioStream();
      }
      controlReady = live.isControlReady();
      connectionState = 'connected';
      phase = 'streaming';
      syncAudioElements();
      wakeToolbar();
      startStatsPolling(myId, mySignal);
      startAgentPolling(myId, mySignal);
      await tick();
      if (!isAttachmentCurrent(myId, mySignal)) return;
      if (canControl) surface?.focus();
    } catch (error) {
      if (connectController === controller) {
        connectController = null;
      }
      if (controller.signal.aborted || myId !== activeAttachmentId) {
        return;
      }
      const wasApproving = phase === 'approving';
      teardownSession({ clearNotice: true, invalidateToken: true });
      stream = null;
      const errCode = error instanceof SignallingError ? error.code : 'connection-lost';
      const errMsg = error instanceof Error ? error.message : String(error);
      const resolvedEnding = describeWorkEnding(errCode, errMsg);
      grant = null;
      if (wasApproving && (errCode === 'approval-expired' || errCode === 'expired-grant')) {
        ending = null;
        authError = `${resolvedEnding.message} ${resolvedEnding.recoveryStep}`;
        connectionState = 'disconnected';
        phase = 'auth';
      } else {
        ending = resolvedEnding;
        connectionState = 'failed';
        phase = resolvedEnding.workstationPreserved ? 'disconnected' : 'ended';
      }
    } finally {
      mySignal.removeEventListener('abort', onAttachmentAbort);
    }
  }

  function handleCancelConnect() {
    invalidateAttachment('cancelled');
    connectController?.abort('cancelled');
    connectController = null;
    stream?.teardown();
    stream = null;
    teardownSession({ clearNotice: true, invalidateToken: false });
    grant = null;
    ending = null;
    authError = '';
    phase = 'auth';
    connectionState = 'disconnected';
  }

  function handleDisconnect() {
    invalidateAttachment('disconnected');
    const activeStream = stream;
    stream = null;
    activeStream?.disconnect();
    teardownSession({ clearNotice: true, invalidateToken: false });
    grant = null;
    connectionState = 'disconnected';
    ending = describeWorkEnding('disconnected');
    phase = 'disconnected';
  }

  function handlePauseAgent() {
    releaseHeldInputOnly();
    void sendAgentControlAction(
      'pause_agent',
      'AI agent paused and held inputs released.',
      'Could not pause AI agent',
    );
  }

  function handleTakeOverAgent() {
    releaseLocalInput(true);
    void sendAgentControlAction(
      'takeover_agent',
      'Took over workstation control from AI agent.',
      'Could not take over from AI agent',
    );
  }

  function handleApproveAgent(boundRequestId: string) {
    const requestId = boundRequestId.trim();
    if (!requestId) {
      notice = 'Could not approve AI agent session: Approval request is no longer pending.';
      return;
    }
    if (!agentState?.awaiting_approval || agentState.pending_request_id?.trim() !== requestId) {
      notice = 'Could not approve AI agent session: Approval request changed before confirmation.';
      return;
    }
    void sendAgentControlAction(
      'approve_agent',
      'AI agent session approved.',
      'Could not approve AI agent session',
      requestId,
    );
  }

  function handleDenyAgent() {
    releaseHeldInputOnly();
    void sendAgentControlAction(
      'deny_agent',
      'AI agent session denied and held inputs released.',
      'Could not deny AI agent session',
    );
  }

  function handleResetAgent() {
    void sendAgentControlAction(
      'reset_agent',
      'AI agent stop cleared.',
      'Could not reset AI agent',
    );
  }

  function handleRetryStream() {
    // Work WebRTC uses a single-use grant token: when the WebSocket is live, request a fresh
    // keyframe and refresh video playback softly instead of tearing down and replaying the grant.
    if (stream?.isSignallingLive()) {
      const requested = stream.requestKeyframe();
      if (video && activeVideoStream) {
        if (video.srcObject !== activeVideoStream) {
          video.srcObject = activeVideoStream;
        }
        const attempt = video.play();
        if (attempt && typeof attempt.then === 'function') {
          void attempt.then(
            () => {
              paused = false;
            },
            () => {
              paused = true;
            },
          );
        }
      }
      notice = requested
        ? 'Requested a fresh workstation keyframe.'
        : 'Workstation control channel is reconnecting. Use Re-authorize if the picture does not recover.';
      return;
    }
    invalidateAttachment('reauthorize-required');
    stream?.teardown();
    stream = null;
    teardownSession({ clearNotice: true, invalidateToken: false });
    grant = null;
    connectionState = 'disconnected';
    ending = describeWorkEnding(
      'disconnected',
      'Workstation connection closed. Re-authorize with a fresh code to reconnect.',
    );
    phase = 'disconnected';
  }

  function handleResetDisplay() {
    if (!activeDisplay || grant?.role !== 'controller') return;
    void handleConfigureDisplay({
      displayId: activeDisplay.id,
      width: activeDisplay.width,
      height: activeDisplay.height,
      scalePercent: activeDisplay.scalePercent ?? 100,
      orientation: activeDisplay.orientation ?? 0,
    });
  }

  async function handleConfirmRestart() {
    if (!isAttachmentCurrent(confirmAttachmentId, activeAttachmentSignal)) {
      closeConfirmDialog();
      return;
    }
    const activeStream = stream;
    invalidateAttachment('restart-requested');
    stream = null;
    teardownSession({ clearNotice: true, invalidateToken: false });
    grant = null;
    connectionState = 'disconnected';
    ending = describeWorkEnding(
      'restart-unconfirmed',
      'Workstation restart was requested and this browser disconnected locally, but the host has not confirmed the restart yet.',
    );
    phase = 'disconnected';
    if (!activeStream) return;
    const result = await activeStream.restartWorkstation();
    if (phase !== 'disconnected') return;
    if (result.confirmed) {
      ending = describeWorkEnding('workstation-restarting');
      phase = 'ended';
    } else if (result.rejected) {
      ending = describeWorkEnding(
        'disconnected',
        result.message || 'The host refused the workstation restart. Disconnected locally.',
      );
      phase = 'disconnected';
    } else {
      ending = describeWorkEnding(
        'restart-unconfirmed',
        'Workstation restart was requested and this browser disconnected locally, but the host has not confirmed the restart yet.',
      );
      phase = 'disconnected';
    }
  }

  async function handleConfirmEnd() {
    if (!isAttachmentCurrent(confirmAttachmentId, activeAttachmentSignal)) {
      closeConfirmDialog();
      return;
    }
    const activeStream = stream;
    invalidateAttachment('end-requested');
    stream = null;
    teardownSession({ clearNotice: true, invalidateToken: false });
    grant = null;
    connectionState = 'disconnected';
    ending = describeWorkEnding(
      'end-unconfirmed',
      'End workstation was requested and this browser disconnected locally, but the host has not confirmed sign-out yet.',
    );
    phase = 'disconnected';
    if (!activeStream) return;
    const result = await activeStream.endWorkstation();
    if (phase !== 'disconnected') return;
    if (result.confirmed) {
      ending = describeWorkEnding('workstation-ended');
      phase = 'ended';
    } else if (result.rejected) {
      ending = describeWorkEnding(
        'disconnected',
        result.message || 'The host refused ending the workstation session. Disconnected locally.',
      );
      phase = 'disconnected';
    } else {
      ending = describeWorkEnding(
        'end-unconfirmed',
        'End workstation was requested and this browser disconnected locally, but the host has not confirmed sign-out yet.',
      );
      phase = 'disconnected';
    }
  }

  async function handleSwitchDisplay(displayId: string) {
    const myId = activeAttachmentId;
    const mySignal = activeAttachmentSignal;
    const activeStream = stream;
    if (!activeStream || !isAttachmentCurrent(myId, mySignal)) return;
    try {
      const confirmed = await activeStream.switchDisplay(displayId);
      if (!isAttachmentCurrent(myId, mySignal)) return;
      if (grant) {
        grant = { ...grant, activeDisplayId: confirmed.displayId, displays: confirmed.displays };
      }
      notice = `Switched active display to ${confirmed.displayId}.`;
    } catch (error) {
      if (!isAttachmentCurrent(myId, mySignal)) return;
      notice = error instanceof Error ? error.message : String(error);
    }
  }

  async function handleConfigureDisplay(config: WorkDisplayConfig) {
    const myId = activeAttachmentId;
    const mySignal = activeAttachmentSignal;
    const activeStream = stream;
    if (!activeStream || !isAttachmentCurrent(myId, mySignal)) return;
    applyingDisplay = true;
    displayError = '';
    try {
      const confirmed = await activeStream.configureDisplay(config);
      if (!isAttachmentCurrent(myId, mySignal)) return;
      if (grant) {
        grant = {
          ...grant,
          activeDisplayId: confirmed.displayId,
          displays: confirmed.displays,
        };
      }
      const updated = confirmed.displays.find((d) => d.id === confirmed.displayId);
      activeDrawer = null;
      notice = updated
        ? `Applied display ${updated.width}×${updated.height} (${updated.scalePercent ?? config.scalePercent}% scale, ${updated.orientation ?? config.orientation}°).`
        : `Applied display ${config.width}×${config.height} (${config.scalePercent}% scale, ${config.orientation}°).`;
    } catch (error) {
      if (!isAttachmentCurrent(myId, mySignal)) return;
      displayError = error instanceof Error ? error.message : String(error);
      notice = displayError;
    } finally {
      if (isAttachmentCurrent(myId, mySignal)) {
        applyingDisplay = false;
      }
    }
  }

  function handleSwitchPresentation(presentationId: string) {
    if (!grant || switchingPresentation) return;
    if (presentationId === grant.activePresentationId) return;
    const target = grant.presentations.find((p) => p.id === presentationId);
    const isDesktop = presentationId === 'desktop' || target?.kind === 'desktop';
    if (isDesktop && !activePresentationIsDesktop) {
      openConfirmDialog('share-desktop', presentationId);
      return;
    }
    void commitPresentation(presentationId, {});
  }

  async function commitPresentation(
    presentationId: string,
    options: { disconnectViewers?: boolean; reauthorizeViewers?: string[] },
  ) {
    const myId = activeAttachmentId;
    const mySignal = activeAttachmentSignal;
    const activeStream = stream;
    if (!activeStream || !isAttachmentCurrent(myId, mySignal)) return;
    switchingPresentation = true;
    try {
      const confirmedId = await activeStream.switchPresentation(presentationId, options);
      if (!isAttachmentCurrent(myId, mySignal)) return;
      if (grant) {
        grant = { ...grant, activePresentationId: confirmedId };
      }
      const label = grant?.presentations.find((p) => p.id === confirmedId)?.label ?? confirmedId;
      notice = `Switched presentation to ${label}.`;
    } catch (error) {
      if (!isAttachmentCurrent(myId, mySignal)) return;
      notice = error instanceof Error ? error.message : String(error);
    } finally {
      if (isAttachmentCurrent(myId, mySignal)) {
        switchingPresentation = false;
      }
    }
  }

  function handleToggleMute() {
    if (!effectiveCaps?.playback) return;
    muted = !muted;
    syncAudioElements();
    if (!muted && volume > 0) {
      tryResumeAudioPlayback();
    }
  }

  function handleVolumeChange(nextVolume: number) {
    if (!effectiveCaps?.playback) return;
    const clamped = Math.max(0, Math.min(1, nextVolume));
    volume = clamped;
    if (clamped > 0 && muted) muted = false;
    else if (clamped === 0) muted = true;
    syncAudioElements();
    if (clamped > 0 && !muted) {
      tryResumeAudioPlayback();
    }
  }

  function handleToggleMic() {
    if (!effectiveCaps?.microphone) return;
    const next = !indicators.microphoneActive;
    stream?.setMicrophoneEnabled(next);
  }

  async function handleSendClipboardText(text: string): Promise<void> {
    const myId = activeAttachmentId;
    const mySignal = activeAttachmentSignal;
    const activeStream = stream;
    if (!effectiveCaps?.clipboardWrite || !activeStream || !isAttachmentCurrent(myId, mySignal)) {
      throw new SignallingError('Clipboard writes are not available in this workstation session.', 'clipboard-write-denied');
    }
    await activeStream.sendClipboardText(text, { signal: mySignal ?? undefined });
    if (!isAttachmentCurrent(myId, mySignal)) return;
    clipboardStatus = 'Workstation clipboard updated.';
    notice = 'Sent clipboard text to the workstation.';
  }

  async function handleSendClipboardImage(mime: string, bytes: Uint8Array): Promise<void> {
    const myId = activeAttachmentId;
    const mySignal = activeAttachmentSignal;
    const activeStream = stream;
    if (!effectiveCaps?.clipboardWrite || !effectiveCaps.clipboardImage || !activeStream || !isAttachmentCurrent(myId, mySignal)) {
      throw new SignallingError('Clipboard image writes are not available in this workstation session.', 'clipboard-write-denied');
    }
    await activeStream.sendClipboardImage(mime, bytes, { signal: mySignal ?? undefined });
    if (!isAttachmentCurrent(myId, mySignal)) return;
    clipboardStatus = 'Workstation clipboard image updated.';
    notice = 'Sent clipboard image to the workstation.';
  }

  async function handleRequestClipboardText(): Promise<void> {
    const myId = activeAttachmentId;
    const mySignal = activeAttachmentSignal;
    const activeStream = stream;
    if (!effectiveCaps?.clipboardRead || !activeStream || !isAttachmentCurrent(myId, mySignal)) {
      throw new SignallingError('Clipboard reads are not available in this workstation session.', 'clipboard-read-denied');
    }
    clipboardStatus = 'Requested text from workstation clipboard…';
    await activeStream.requestClipboardText({ signal: mySignal ?? undefined });
  }

  async function handleRequestClipboardImage(): Promise<void> {
    const myId = activeAttachmentId;
    const mySignal = activeAttachmentSignal;
    const activeStream = stream;
    if (!effectiveCaps?.clipboardRead || !effectiveCaps.clipboardImage || !activeStream || !isAttachmentCurrent(myId, mySignal)) {
      throw new SignallingError('Clipboard image reads are not available in this workstation session.', 'clipboard-read-denied');
    }
    clipboardStatus = 'Requested image from workstation clipboard…';
    await activeStream.requestClipboardImage({ signal: mySignal ?? undefined });
  }

  function handleSelectShare(shareId: number) {
    activeShareId = shareId;
    folderListing = null;
    folderError = '';
    if (stream && effectiveCaps?.filesRead) {
      void fetchFolderPage(activeAttachmentId, activeAttachmentSignal, shareId, '');
    }
  }

  function handleBrowseFolder(shareId: number, path: string) {
    activeShareId = shareId;
    if (stream && effectiveCaps?.filesRead) {
      void fetchFolderPage(activeAttachmentId, activeAttachmentSignal, shareId, path);
    }
  }

  function handleLoadMoreFolder(shareId: number, path: string, cursorToken: string) {
    if (!stream || !effectiveCaps?.filesRead || loadingMoreFolder) return;
    void fetchFolderPage(activeAttachmentId, activeAttachmentSignal, shareId, path, cursorToken);
  }

  function handleRefreshFiles() {
    if (!stream) return;
    void loadSharesAndInitialListing(activeAttachmentId, activeAttachmentSignal);
  }

  function handleDownloadEntry(shareId: number, entry: WorkFolderEntry) {
    const myId = activeAttachmentId;
    const mySignal = activeAttachmentSignal;
    if (!effectiveCaps?.filesRead || !stream || !isAttachmentCurrent(myId, mySignal)) return;
    try {
      const transferId = stream.requestFileDownload(shareId, entry.path, entry.name);
      requestedDownloadIds.add(transferId);
      upsertTransfer({
        transferId,
        direction: 'download',
        name: entry.name,
        state: 'in_progress',
        bytesTransferred: 0,
        totalBytes: entry.size,
      });
      notice = `Downloading "${entry.name}"…`;
    } catch (error) {
      notice = error instanceof Error ? error.message : String(error);
    }
  }

  function handleAcceptOffer(offer: WorkFileOffer) {
    const myId = activeAttachmentId;
    const mySignal = activeAttachmentSignal;
    if (
      !effectiveCaps?.filesRead ||
      !effectiveCaps?.clipboardRead ||
      !stream ||
      !isAttachmentCurrent(myId, mySignal)
    ) {
      return;
    }
    requestedDownloadIds.add(offer.transferId);
    const label = offer.files.length === 1 && offer.files[0] ? offer.files[0].name : `${offer.files.length} files`;
    try {
      stream.acceptFileOffer(offer.transferId);
    } catch (error) {
      requestedDownloadIds.delete(offer.transferId);
      notice = error instanceof Error ? error.message : String(error);
      return;
    }
    fileOffers = fileOffers.filter((item) => item.transferId !== offer.transferId);
    upsertTransfer({
      transferId: offer.transferId,
      direction: 'download',
      name: label,
      state: 'accepted',
      bytesTransferred: 0,
      totalBytes: offer.totalBytes,
    });
  }

  function handleDeclineOffer(offer: WorkFileOffer) {
    stream?.declineFileOffer(offer.transferId);
    fileOffers = fileOffers.filter((item) => item.transferId !== offer.transferId);
  }

  function handleCancelTransfer(transferId: string) {
    uploadControllers.get(transferId)?.abort('transfer-cancelled');
    uploadControllers.delete(transferId);
    requestedDownloadIds.delete(transferId);
    stream?.cancelFileTransfer(transferId);
    const existing = transfers.find((item) => item.transferId === transferId);
    if (existing) {
      upsertTransfer({ ...existing, state: 'cancelled', message: 'Cancelled by you.' });
    }
  }

  async function uploadSingleFile(
    myId: number,
    mySignal: AbortSignal | null,
    activeStream: WorkStream,
    file: File,
    shareId: number | null,
    path: string,
  ): Promise<boolean> {
    if (!isAttachmentCurrent(myId, mySignal) || stream !== activeStream || !effectiveCaps?.filesWrite || !grant) {
      return false;
    }
    const displayName = neutral(file.name);
    const transferId = `wf-${grant.generation}-${++localTransferSeq}`;
    const controller = new AbortController();
    const onAttachmentAbort = () => controller.abort('attachment-closed');
    mySignal?.addEventListener('abort', onAttachmentAbort, { once: true });
    uploadControllers.set(transferId, controller);
    upsertTransfer({
      transferId,
      direction: 'upload',
      name: displayName,
      state: 'in_progress',
      bytesTransferred: 0,
      totalBytes: file.size,
    });
    notice = `Sending "${displayName}" to the workstation…`;
    try {
      const result = await activeStream.sendFile(
        file,
        (progress) => {
          if (!isAttachmentCurrent(myId, mySignal) || stream !== activeStream) return;
          upsertTransfer({
            transferId,
            direction: 'upload',
            name: displayName,
            state: progress.state,
            bytesTransferred: progress.bytesTransferred ?? 0,
            totalBytes: progress.totalBytes ?? file.size,
            message: progress.message,
          });
          if (progress.state === 'verifying') {
            notice = `Verifying "${displayName}" on the workstation…`;
          } else if (progress.totalBytes && progress.totalBytes > 0) {
            const pct = Math.min(100, Math.round(((progress.bytesTransferred ?? 0) / progress.totalBytes) * 100));
            notice = `Sending "${displayName}" (${pct}%)…`;
          }
        },
        undefined,
        {
          transferId,
          signal: controller.signal,
          ...(shareId !== null ? { shareId, path } : {}),
        },
      );
      if (!isAttachmentCurrent(myId, mySignal) || stream !== activeStream) return false;
      upsertTransfer({
        transferId,
        direction: 'upload',
        name: neutral(result.name),
        state: 'completed',
        bytesTransferred: result.totalBytes,
        totalBytes: result.totalBytes,
      });
      const chunkLabel = result.totalChunks === 1 ? 'chunk' : 'chunks';
      notice = `Verified and saved "${neutral(result.name)}" (${result.totalChunks} ${chunkLabel}) on workstation.`;
      return true;
    } catch (error) {
      if (!isAttachmentCurrent(myId, mySignal) || stream !== activeStream) return false;
      const cancelled = error instanceof SignallingError && error.code === 'transfer-cancelled';
      const msg = error instanceof Error ? error.message : String(error);
      upsertTransfer({
        transferId,
        direction: 'upload',
        name: displayName,
        state: cancelled ? 'cancelled' : 'failed',
        bytesTransferred: transfers.find((t) => t.transferId === transferId)?.bytesTransferred ?? 0,
        totalBytes: file.size,
        message: neutral(msg),
      });
      notice = cancelled
        ? `Cancelled upload of "${displayName}".`
        : `Could not send "${displayName}": ${neutral(msg)}`;
      return true;
    } finally {
      mySignal?.removeEventListener('abort', onAttachmentAbort);
      uploadControllers.delete(transferId);
    }
  }

  async function handleUploadFiles(files: File[], shareId: number | null, path: string) {
    const myId = activeAttachmentId;
    const mySignal = activeAttachmentSignal;
    const activeStream = stream;
    const targetShare = shareId !== null ? (sharedFolders.find((f) => f.id === shareId) ?? null) : null;
    const destination = resolveWorkUploadDestination({
      filesWrite: Boolean(effectiveCaps?.filesWrite),
      clipboardWrite: Boolean(effectiveCaps?.clipboardWrite && grant?.permissions.clipboardWrite),
      activeShare: targetShare,
      path,
      hasWritableShare: sharedFolders.some((f) => !f.readOnly),
    });
    if (!activeStream || !destination.allowed || !isAttachmentCurrent(myId, mySignal)) {
      notice = destination.allowed
        ? 'File uploads are not granted for this workstation session.'
        : destination.reason;
      return;
    }
    for (const file of files) {
      if (!isAttachmentCurrent(myId, mySignal) || stream !== activeStream || phase !== 'streaming') {
        break;
      }
      const keepGoing = await uploadSingleFile(
        myId,
        mySignal,
        activeStream,
        file,
        destination.shareId,
        destination.path,
      );
      if (!keepGoing) break;
    }
  }

  async function handleFileSelected(event: Event & { currentTarget: HTMLInputElement }) {
    const input = event.currentTarget;
    const files = input.files ? Array.from(input.files) : [];
    input.value = '';
    if (!files.length) return;
    await handleUploadFiles(files, activeShareId, folderListing?.path ?? '');
  }

  async function handleHandoff() {
    const myId = activeAttachmentId;
    const mySignal = activeAttachmentSignal;
    const activeStream = stream;
    if (!effectiveCaps?.handoff || !activeStream || !grant || !isAttachmentCurrent(myId, mySignal)) return;
    const role = grant.role;
    if (role === 'controller') {
      invalidateAttachment('handoff-requested');
      stream = null;
      teardownSession({ clearNotice: true, invalidateToken: false });
      grant = null;
      connectionState = 'disconnected';
      ending = describeWorkEnding(
        'handoff-unconfirmed',
        'Controller handoff was requested and this browser disconnected locally, but the host has not confirmed it yet.',
      );
      phase = 'disconnected';
      const result = await activeStream.requestHandoff();
      if (phase !== 'disconnected') return;
      if (result.confirmed) {
        ending = describeWorkEnding(
          'disconnected',
          'Released workstation control for handoff to another authorized device.',
        );
      } else if (result.rejected) {
        ending = describeWorkEnding(
          'disconnected',
          result.message || 'Host refused controller handoff — disconnected locally.',
        );
      } else {
        ending = describeWorkEnding(
          'handoff-unconfirmed',
          'Controller handoff was requested and this browser disconnected locally, but the host has not confirmed it yet.',
        );
      }
      return;
    }
    notice = 'Requesting controller handoff (Continue here)…';
    const result = await activeStream.requestHandoff();
    if (!isAttachmentCurrent(myId, mySignal)) return;
    if (result.confirmed) {
      notice = 'Controller handoff confirmed by host.';
    } else if (result.rejected) {
      notice = result.message || 'Host refused controller handoff.';
    } else {
      notice = 'Requested controller handoff (awaiting host confirmation).';
    }
  }

  function handleToggleFullscreen() {
    if (!browserCaps.fullscreen) return;
    if (document.fullscreenElement) {
      void document.exitFullscreen?.().catch(() => {});
    } else {
      void stage?.requestFullscreen?.().catch(() => {});
    }
  }

  function shouldInterceptAgentPanic(event: KeyboardEvent): boolean {
    if (!agentState || agentState.killed) return false;
    if (!(agentState.active || agentState.paused || agentState.awaiting_approval)) return false;
    return isAgentPanicShortcut(event, agentState.hotkey);
  }

  function onGlobalKeyDown(event: KeyboardEvent) {
    if (phase !== 'streaming') return;
    if (shouldInterceptAgentPanic(event)) {
      event.preventDefault();
      event.stopPropagation();
      if (!event.repeat) handleTakeOverAgent();
      return;
    }
    if (isInputReleaseShortcut(event)) {
      event.preventDefault();
      event.stopPropagation();
      releaseLocalInput();
    }
  }

  function onSurfaceKey(event: KeyboardEvent, down: boolean) {
    if (shouldInterceptAgentPanic(event)) {
      event.preventDefault();
      event.stopPropagation();
      if (down && !event.repeat) handleTakeOverAgent();
      return;
    }
    if (down && isInputReleaseShortcut(event)) {
      event.preventDefault();
      releaseLocalInput();
      return;
    }
    if (!inputCaptured) return;
    surfaceInput.key(event, down);
  }

  function onSurfacePointerDown(event: PointerEvent) {
    if (
      phase !== 'streaming' ||
      transportSuspended ||
      !canControl ||
      confirmDialog !== null ||
      activeDrawer !== null
    ) {
      return;
    }
    if (surface && document.activeElement !== surface) {
      surface.focus();
    }
    surfaceFocused = Boolean(surface && document.activeElement === surface);
    if (inputCaptured) {
      surfaceInput.pointer(event);
    }
  }

  function onSurfaceFocus() {
    if (transportSuspended) {
      surfaceFocused = false;
      surface?.blur();
      return;
    }
    surfaceFocused = Boolean(surface && document.activeElement === surface);
  }

  function onSurfaceBlur() {
    surfaceFocused = false;
    releaseHeldInputOnly();
  }

  function onStagePointerMove(event: PointerEvent) {
    if (phase !== 'streaming') return;
    const top = stageRect.read()?.top ?? 0;
    if (event.clientY - top <= WAKE_BAND_PX) {
      wakeToolbar();
    }
  }

  function enforceGrantExpiry(currentTime = Date.now()) {
    const expiryCode = checkWorkGrantExpiry(phase, grant, currentTime);
    if (!expiryCode) return;
    const wasApproving = phase === 'approving';
    invalidateAttachment(expiryCode);
    connectController?.abort(expiryCode);
    connectController = null;
    if (stream) {
      stream.disconnect();
      stream = null;
    }
    teardownSession({ clearNotice: true, invalidateToken: false });
    grant = null;
    connectionState = 'disconnected';
    const expiryEnding = describeWorkEnding(expiryCode);
    if (wasApproving) {
      ending = null;
      authError = `${expiryEnding.message} ${expiryEnding.recoveryStep}`;
      phase = 'auth';
    } else {
      ending = expiryEnding;
      phase = 'disconnected';
    }
  }

  // H6: Schedule exact timeout at the authorization/approval deadline (no 1s polling lag).
  $effect(() => {
    clearTimeout(expiryTimer);
    expiryTimer = undefined;
    if (!grant || (phase !== 'approving' && phase !== 'connecting' && phase !== 'streaming')) {
      return;
    }
    const deadline =
      phase === 'approving' && grant.approvalExpiresAtMs !== null
        ? Math.min(grant.expiresAtMs, grant.approvalExpiresAtMs)
        : grant.expiresAtMs;
    const delay = deadline - Date.now();
    if (delay <= 0) {
      enforceGrantExpiry(Date.now());
      return;
    }
    expiryTimer = setTimeout(() => {
      const current = Date.now();
      now = current;
      enforceGrantExpiry(current);
    }, Math.min(delay, 2_147_483_647));
    return () => {
      clearTimeout(expiryTimer);
      expiryTimer = undefined;
    };
  });

  $effect(() => {
    enforceGrantExpiry(now);
  });

  onMount(() => {
    applyTheme(theme);
    browserCaps = detectBrowserCapabilities();
    const onFsChange = () => {
      fullscreen = Boolean(document.fullscreenElement);
    };
    const onPointerLockChange = () => surfaceInput.syncPointerLock();
    const onResize = () => syncCursor(new Event('resize'));
    const onWindowBlur = () => {
      if (phase !== 'streaming') return;
      surfaceFocused = false;
      surface?.blur();
      exitPointerLock();
      pointerLocked = false;
      releaseHeldInputOnly();
    };
    const onVisibilityChange = () => {
      if (document.hidden && phase === 'streaming') {
        surfaceFocused = false;
        surface?.blur();
        exitPointerLock();
        pointerLocked = false;
        releaseHeldInputOnly();
      }
    };
    document.addEventListener('fullscreenchange', onFsChange);
    document.addEventListener('pointerlockchange', onPointerLockChange);
    document.addEventListener('visibilitychange', onVisibilityChange);
    window.addEventListener('keydown', onGlobalKeyDown, true);
    window.addEventListener('blur', onWindowBlur);
    window.addEventListener('resize', onResize);

    clockTimer = setInterval(() => (now = Date.now()), 1000);

    return () => {
      document.removeEventListener('fullscreenchange', onFsChange);
      document.removeEventListener('pointerlockchange', onPointerLockChange);
      document.removeEventListener('visibilitychange', onVisibilityChange);
      window.removeEventListener('keydown', onGlobalKeyDown, true);
      window.removeEventListener('blur', onWindowBlur);
      window.removeEventListener('resize', onResize);
      clearInterval(clockTimer);
    };
  });

  onDestroy(() => {
    invalidateAttachment('unmount');
    clearTimeout(barTimer);
    clearTimeout(statsTimer);
    clearTimeout(expiryTimer);
    clearTimeout(agentPollTimer);
    agentPollTimer = undefined;
    clearInterval(clockTimer);
    activeTakeoverController?.abort('unmount');
    activeTakeoverController = null;
    activeNonTakeoverController?.abort('unmount');
    activeNonTakeoverController = null;
    clearDrawerData();
    connectController?.abort('cancelled');
    connectController = null;
    stream?.teardown();
    stream = null;
  });
</script>

<script module lang="ts">
  export const AGENT_CONTROL_TIMEOUT_MS = 5000;
  export const AGENT_POLL_TIMEOUT_MS = 10_000;

  export type AgentAuthRefreshResult = 'refreshed' | 'unauthorized' | 'transient';
  export type AgentControlAction = 'pause_agent' | 'takeover_agent' | 'approve_agent' | 'deny_agent' | 'reset_agent';

  export interface BoundedRequestController {
    controller: AbortController;
    didTimeout: () => boolean;
    cleanup: () => void;
  }

  /**
   * Creates an `AbortController` bounded by both an optional parent signal (attachment teardown /
   * unmount) and a hard deadline (`timeoutMs`), so a stalled fetch or Web Lock never permanently
   * deadlocks emergency takeover or agent monitoring.
   */
  export function createBoundedRequestController(
    parent: AbortSignal | null | undefined,
    timeoutMs: number,
  ): BoundedRequestController {
    const controller = new AbortController();
    let timedOut = false;
    const onParentAbort = () => controller.abort('attachment-closed');
    if (parent?.aborted) {
      controller.abort('attachment-closed');
    } else {
      parent?.addEventListener('abort', onParentAbort, { once: true });
    }
    const timer =
      controller.signal.aborted || !Number.isFinite(timeoutMs) || timeoutMs <= 0
        ? undefined
        : setTimeout(() => {
            timedOut = true;
            controller.abort('timeout');
          }, timeoutMs);
    return {
      controller,
      didTimeout: () => timedOut,
      cleanup: () => {
        if (timer !== undefined) clearTimeout(timer);
        parent?.removeEventListener('abort', onParentAbort);
      },
    };
  }

  type CsrfFetchOutcome =
    | { ok: true; token: string }
    | { ok: false; unauthorized: boolean; status?: number; message: string };

  async function fetchCsrfTokenWithStatus(
    signal: AbortSignal,
    fetchImpl: typeof fetch,
  ): Promise<CsrfFetchOutcome> {
    const csrfRes = await fetchImpl('/api/csrf-token', {
      credentials: 'same-origin',
      signal,
    });
    if (!csrfRes.ok) {
      return {
        ok: false,
        unauthorized: csrfRes.status === 401 || csrfRes.status === 403 || csrfRes.status === 404,
        status: csrfRes.status,
        message: `HTTP ${csrfRes.status}`,
      };
    }
    const csrfBody = (await csrfRes.json()) as { csrf_token?: string };
    if (!csrfBody.csrf_token) {
      return { ok: false, unauthorized: false, message: 'Missing CSRF token' };
    }
    return { ok: true, token: csrfBody.csrf_token };
  }

  export async function runAgentAuthRefresh(opts: {
    signal: AbortSignal;
    getCsrfToken: () => string;
    setCsrfToken: (token: string) => void;
    fetchImpl?: typeof fetch;
    locks?: Pick<LockManager, 'request'> | undefined;
    timeoutMs?: number;
  }): Promise<AgentAuthRefreshResult> {
    const fetchImpl = opts.fetchImpl ?? fetch;
    const bounded = createBoundedRequestController(opts.signal, opts.timeoutMs ?? AGENT_CONTROL_TIMEOUT_MS);
    const localSignal = bounded.controller.signal;

    let started = false;
    const run = async (): Promise<AgentAuthRefreshResult> => {
      started = true;
      if (localSignal.aborted) return 'transient';
      try {
        if (!opts.getCsrfToken()) {
          const csrf = await fetchCsrfTokenWithStatus(localSignal, fetchImpl);
          if (!csrf.ok) return csrf.unauthorized ? 'unauthorized' : 'transient';
          opts.setCsrfToken(csrf.token);
        }
        const postRefresh = () =>
          fetchImpl('/api/auth/refresh', {
            method: 'POST',
            credentials: 'same-origin',
            signal: localSignal,
            headers: { 'X-CSRF-Token': opts.getCsrfToken() },
          });
        let res = await postRefresh();
        let text = await res.text();
        if (res.status === 400 && text.includes('CSRF token required')) {
          opts.setCsrfToken('');
          const csrf = await fetchCsrfTokenWithStatus(localSignal, fetchImpl);
          if (!csrf.ok) return csrf.unauthorized ? 'unauthorized' : 'transient';
          opts.setCsrfToken(csrf.token);
          res = await postRefresh();
          text = await res.text();
        }
        if (res.status === 401 || res.status === 403) return 'unauthorized';
        if (!res.ok) return 'transient';
        try {
          const body = JSON.parse(text) as { csrf_token?: string };
          if (body.csrf_token) opts.setCsrfToken(body.csrf_token);
        } catch {
          return 'transient';
        }
        return 'refreshed';
      } catch {
        return 'transient';
      }
    };

    const locks = opts.locks ?? (typeof navigator !== 'undefined' ? navigator.locks : undefined);
    try {
      if (localSignal.aborted) {
        return 'transient';
      }
      if (!locks) {
        return await run();
      }
      let onAbort: (() => void) | undefined;
      const aborted = new Promise<AgentAuthRefreshResult>((resolve) => {
        if (localSignal.aborted) {
          resolve('transient');
          return;
        }
        onAbort = () => resolve('transient');
        localSignal.addEventListener('abort', onAbort, { once: true });
      });
      const isAbortError = (error: unknown): boolean =>
        typeof error === 'object' &&
        error !== null &&
        'name' in error &&
        (error as { name?: unknown }).name === 'AbortError';
      const isUnsupportedOptionsError = (error: unknown): boolean =>
        error instanceof TypeError ||
        (typeof error === 'object' &&
          error !== null &&
          'name' in error &&
          (error as { name?: unknown }).name === 'NotSupportedError');
      const requestWithSignal = async (): Promise<AgentAuthRefreshResult> => {
        try {
          return (await locks.request(
            'rubylight-auth-refresh',
            { signal: localSignal },
            run,
          )) as AgentAuthRefreshResult;
        } catch (error) {
          if (started || localSignal.aborted || isAbortError(error)) {
            return 'transient';
          }
          if (isUnsupportedOptionsError(error)) {
            return (await locks.request('rubylight-auth-refresh', run)) as AgentAuthRefreshResult;
          }
          return 'transient';
        }
      };
      const acquired = requestWithSignal().catch((): AgentAuthRefreshResult => 'transient');
      try {
        return await Promise.race([acquired, aborted]);
      } finally {
        if (onAbort) localSignal.removeEventListener('abort', onAbort);
      }
    } finally {
      bounded.cleanup();
    }
  }

  export async function runAgentPollCycle(opts: {
    signal: AbortSignal;
    refreshAuth: (signal: AbortSignal) => Promise<AgentAuthRefreshResult>;
    onData: (data: unknown) => void;
    fetchImpl?: typeof fetch;
    timeoutMs?: number;
  }): Promise<'continue' | 'stop'> {
    const fetchImpl = opts.fetchImpl ?? fetch;
    const bounded = createBoundedRequestController(opts.signal, opts.timeoutMs ?? AGENT_POLL_TIMEOUT_MS);
    try {
      let res = await fetchImpl('/api/workstations', {
        credentials: 'same-origin',
        signal: bounded.controller.signal,
        headers: { 'X-Rubylight-Poll': '1' },
      });
      if (opts.signal.aborted) return 'stop';
      if (res.status === 401) {
        const refreshed = await opts.refreshAuth(bounded.controller.signal);
        if (opts.signal.aborted) return 'stop';
        if (refreshed === 'unauthorized') return 'stop';
        if (refreshed === 'transient') return 'continue';
        res = await fetchImpl('/api/workstations', {
          credentials: 'same-origin',
          signal: bounded.controller.signal,
          headers: { 'X-Rubylight-Poll': '1' },
        });
        if (opts.signal.aborted) return 'stop';
      }
      if (res.status === 401 || res.status === 403 || res.status === 404) {
        // Stop polling silently when this Work origin has no console session.
        return 'stop';
      }
      if (res.ok) {
        const data = (await res.json()) as unknown;
        if (!opts.signal.aborted) {
          opts.onData(data);
        }
      }
      return 'continue';
    } catch {
      // Ignore transient poll errors (network/timeout) and keep polling while streaming.
      return opts.signal.aborted ? 'stop' : 'continue';
    } finally {
      bounded.cleanup();
    }
  }

  export async function executeAgentControlRequest(opts: {
    action: AgentControlAction;
    requestId?: string;
    signal: AbortSignal;
    didTimeout: () => boolean;
    getCsrfToken: () => string;
    setCsrfToken: (token: string) => void;
    refreshAuth: (signal: AbortSignal) => Promise<AgentAuthRefreshResult>;
    isStillCurrent: () => boolean;
    fetchImpl?: typeof fetch;
  }): Promise<{ applied: boolean; hasPayload: boolean; payload?: unknown }> {
    const fetchImpl = opts.fetchImpl ?? fetch;
    let refreshedAuth = false;
    let refreshedCsrf = false;
    const payload: Record<string, string> = { action: opts.action };
    if (
      opts.action === 'approve_agent' &&
      typeof opts.requestId === 'string' &&
      opts.requestId.trim()
    ) {
      payload.request_id = opts.requestId.trim();
    }
    for (let attempt = 0; attempt < 3; attempt += 1) {
      if (!opts.getCsrfToken()) {
        const csrf = await fetchCsrfTokenWithStatus(opts.signal, fetchImpl);
        if (!opts.isStillCurrent()) return { applied: false, hasPayload: false };
        if (!csrf.ok) throw new Error(csrf.message);
        opts.setCsrfToken(csrf.token);
      }
      const res = await fetchImpl('/api/workstations', {
        method: 'POST',
        credentials: 'same-origin',
        signal: opts.signal,
        headers: {
          'Content-Type': 'application/json',
          'X-CSRF-Token': opts.getCsrfToken(),
        },
        body: JSON.stringify(payload),
      });
      const text = await res.text();
      if (!opts.isStillCurrent()) return { applied: false, hasPayload: false };
      if (res.status === 401 && !refreshedAuth) {
        refreshedAuth = true;
        const refreshed = await opts.refreshAuth(opts.signal);
        if (!opts.isStillCurrent()) return { applied: false, hasPayload: false };
        if (opts.didTimeout()) throw new Error('Request timed out');
        if (refreshed === 'refreshed') continue;
      }
      if (res.status === 400 && !refreshedCsrf && text.includes('CSRF token required')) {
        refreshedCsrf = true;
        opts.setCsrfToken('');
        continue;
      }
      if (!res.ok) {
        let message = text || `HTTP ${res.status}`;
        try {
          const parsed = JSON.parse(text) as { error?: string };
          if (parsed.error) message = parsed.error;
        } catch {
          // Keep plain-text error body.
        }
        throw new Error(message);
      }
      try {
        return {
          applied: true,
          hasPayload: true,
          payload: text ? (JSON.parse(text) as unknown) : null,
        };
      } catch {
        // Keep last authoritative state until next poll if response wasn't JSON.
        return { applied: true, hasPayload: false };
      }
    }
    return { applied: false, hasPayload: false };
  }
</script>

<main class="work-root" class:streaming={phase === 'streaming'}>
  {#if phase !== 'streaming'}
    <div class="auth-stage">
      <WorkAuthCard
        {phase}
        bind:code
        bind:deviceName
        bind:requestedRole
        {theme}
        error={authError}
        {ending}
        {approvalRemainingSec}
        hostName={grant?.hostName ?? ''}
        busy={authBusy}
        onsubmit={handleAuthorize}
        oncancel={handleCancelConnect}
        onretry={() => {
          ending = null;
          authError = '';
          phase = 'auth';
        }}
        onthemechange={applyTheme}
        onopendiagnostics={() => (activeDrawer = activeDrawer === 'diagnostics' ? null : 'diagnostics')}
      />

      {#if activeDrawer === 'diagnostics'}
        <WorkDiagnosticsCard
          items={diagnosticItems}
          {stats}
          onclose={() => (activeDrawer = null)}
        />
      {/if}
    </div>
  {:else if grant && effectiveCaps}
    <section
      class="stream-stage"
      bind:this={stage}
      aria-label="Browser workstation surface"
      onpointermove={onStagePointerMove}
    >
      <AgentActiveOverlay
        agent={agentState}
        busy={agentBusy}
        takeoverBusy={agentTakeoverBusy}
        onpause={handlePauseAgent}
        ontakeover={handleTakeOverAgent}
        onapprove={handleApproveAgent}
        ondeny={handleDenyAgent}
        onreset={handleResetAgent}
      />

      <WorkToolbar
        visible={barVisible}
        pinned={barPinned}
        hostName={grant.hostName}
        role={grant.role}
        generation={grant.generation}
        {remainingGrantSec}
        capabilities={effectiveCaps}
        indicators={effectiveIndicators}
        displays={grant.displays}
        activeDisplayId={grant.activeDisplayId}
        presentations={grant.presentations}
        activePresentationId={grant.activePresentationId}
        {switchingPresentation}
        {muted}
        {audioBlocked}
        {volume}
        {fullscreen}
        canFullscreen={browserCaps.fullscreen}
        {theme}
        clipboardOpen={activeDrawer === 'clipboard'}
        {clipboardUnread}
        filesOpen={activeDrawer === 'files'}
        {activeTransferCount}
        displayOpen={activeDrawer === 'display'}
        audienceOpen={activeDrawer === 'audience'}
        diagnosticsOpen={activeDrawer === 'diagnostics'}
        bind:height={toolbarHeight}
        onhold={holdToolbar}
        onreleaseinput={() => releaseLocalInput()}
        onswitchdisplay={(id) => void handleSwitchDisplay(id)}
        ontoggledisplay={() => toggleDrawer('display')}
        onswitchpresentation={handleSwitchPresentation}
        ontogglemute={handleToggleMute}
        onresumeaudio={handleResumeAudio}
        onvolumechange={handleVolumeChange}
        ontogglemic={handleToggleMic}
        ontoggleclipboard={() => toggleDrawer('clipboard')}
        ontogglefiles={() => toggleDrawer('files')}
        onhandoff={() => void handleHandoff()}
        ontoggleaudience={() => toggleDrawer('audience')}
        ontogglediagnostics={() => toggleDrawer('diagnostics')}
        ontogglefullscreen={handleToggleFullscreen}
        ontogglepin={() => {
          barPinned = !barPinned;
          wakeToolbar();
        }}
        onthemechange={applyTheme}
        ondisconnect={handleDisconnect}
        onrestart={() => openConfirmDialog('restart')}
        onend={() => openConfirmDialog('end')}
      />

      {#if !barVisible && !barPinned}
        <button
          type="button"
          class="wake-handle"
          aria-label="Show workstation controls"
          onclick={wakeToolbar}
        >
          Workstation controls · {INPUT_RELEASE_SHORTCUT_LABEL}
        </button>
      {/if}

      {#if notice}
        <div class="live-notice" role="status" bind:clientHeight={noticeHeight}>
          <span>{notice}</span>
          <button type="button" class="notice-close" aria-label="Dismiss notice" onclick={() => (notice = '')}>
            Dismiss
          </button>
        </div>
      {/if}

      <!-- Dedicated audio element for the WebRTC work-audio track (volume & mute synced). -->
      <audio bind:this={audioEl} autoplay class="visually-hidden"></audio>

      <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
      <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
      <div
        class="video-surface"
        bind:this={surface}
        role="application"
        aria-label={canControl ? 'Interactive workstation display' : 'View-only workstation display'}
        tabindex="0"
        style:cursor={cursorCss || undefined}
        onfocus={onSurfaceFocus}
        onblur={onSurfaceBlur}
        onkeydown={(e) => onSurfaceKey(e, true)}
        onkeyup={(e) => onSurfaceKey(e, false)}
        onpointerdown={onSurfacePointerDown}
        onpointermove={(e) => {
          if (inputCaptured) surfaceInput.pointer(e);
        }}
        onpointerup={(e) => {
          if (inputCaptured) surfaceInput.pointer(e);
        }}
        onpointercancel={() => surfaceInput.pressed(0)}
        onlostpointercapture={() => surfaceInput.pressed(0)}
        onwheel={(e) => {
          if (inputCaptured) surfaceInput.wheel(e);
        }}
        oncontextmenu={(e) => {
          if (canControl) e.preventDefault();
        }}
      >
        <!-- svelte-ignore a11y_media_has_caption -->
        <video bind:this={video} autoplay playsinline></video>
        {#if overlayCursor}
          <img
            class="cursor-overlay"
            src={overlayCursor.url}
            alt=""
            width={overlayCursor.width}
            height={overlayCursor.height}
            style:transform={`translate(${overlayCursor.x}px, ${overlayCursor.y}px)`}
          />
        {/if}
        {#if paused || (audioBlocked && effectiveCaps.playback && !muted && volume > 0)}
          <div class="media-prompts">
            {#if paused}
              <button
                type="button"
                class="resume-play"
                onclick={() => {
                  paused = false;
                  void video?.play().catch(() => {
                    paused = true;
                  });
                }}
              >
                Click to start workstation video
              </button>
            {/if}
            {#if audioBlocked && effectiveCaps.playback && !muted && volume > 0}
              <button type="button" class="resume-play audio-prompt" onclick={handleResumeAudio}>
                Click to enable workstation audio
              </button>
            {/if}
          </div>
        {/if}
      </div>

      {#if activeDrawer}
        <div
          class="drawer-stack"
          class:with-notice={Boolean(notice)}
          style:--work-toolbar-h={barVisible || barPinned ? `${toolbarHeight}px` : '0px'}
          style:--work-notice-h={notice ? `${noticeHeight}px` : '0px'}
        >
          {#if activeDrawer === 'display' && activeDisplay && grant.role === 'controller'}
            <WorkDisplayPanel
              display={activeDisplay}
              applying={applyingDisplay}
              errorMessage={displayError}
              onapply={handleConfigureDisplay}
              onclose={() => {
                displayError = '';
                activeDrawer = null;
              }}
            />
          {:else if activeDrawer === 'clipboard' && (effectiveCaps.clipboardRead || effectiveCaps.clipboardWrite)}
            <WorkClipboardPanel
              capabilities={effectiveCaps}
              {browserCaps}
              attachmentToken={activeAttachmentId}
              attachmentSignal={activeAttachmentSignal}
              receivedText={receivedClipboardText}
              receivedImage={receivedClipboardImage}
              statusMessage={clipboardStatus}
              onsendtext={handleSendClipboardText}
              onsendimage={handleSendClipboardImage}
              onrequesttext={handleRequestClipboardText}
              onrequestimage={handleRequestClipboardImage}
              onclose={() => (activeDrawer = null)}
            />
          {:else if activeDrawer === 'files' && (effectiveCaps.filesRead || effectiveCaps.filesWrite)}
            <WorkFilesPanel
              capabilities={effectiveCaps}
              {sharedFolders}
              {activeShareId}
              listing={folderListing}
              {loadingFolder}
              loadingMore={loadingMoreFolder}
              {folderError}
              offers={fileOffers}
              {transfers}
              onselectshare={handleSelectShare}
              onbrowse={handleBrowseFolder}
              onloadmore={handleLoadMoreFolder}
              onrefresh={handleRefreshFiles}
              ondownload={handleDownloadEntry}
              onacceptoffer={handleAcceptOffer}
              ondeclineoffer={handleDeclineOffer}
              onuploadfiles={(files, shareId, path) => void handleUploadFiles(files, shareId, path)}
              oncanceltransfer={handleCancelTransfer}
              onclose={() => (activeDrawer = null)}
            />
          {:else if activeDrawer === 'audience'}
            <WorkAudiencePanel
              audience={grant.audience}
              canManage={effectiveCaps.manageAudience}
              sharingDesktop={effectiveIndicators.sharingDesktop}
              onremove={(member) => stream?.removeViewer(member.id)}
              onrevoke={(member) => stream?.revokeViewer(member.id)}
              onclose={() => (activeDrawer = null)}
            />
          {:else if activeDrawer === 'diagnostics'}
            <WorkDiagnosticsCard
              items={diagnosticItems}
              {stats}
              onclose={() => (activeDrawer = null)}
              onreleaseinput={() => releaseLocalInput()}
              onreauthorize={handleDisconnect}
              onretrystream={handleRetryStream}
              canFallbackHevc={false}
              onresetdisplay={handleResetDisplay}
              canResetDisplay={grant.role === 'controller' && Boolean(activeDisplay)}
            />
          {/if}
        </div>
      {/if}

      <input
        bind:this={fileInput}
        class="visually-hidden"
        type="file"
        multiple
        aria-label="Choose file for workstation transfer"
        onchange={handleFileSelected}
      />
    </section>
  {/if}
</main>

<Dialog
  open={confirmDialog === 'restart'}
  title="Restart workstation?"
  description="Restarts only the workstation session and its worker. This never reboots the PC or disturbs local games on the physical desktop."
  onclose={closeConfirmDialog}
>
  <div class="confirm-content">
    {#if grant && grant.affectedApps.length > 0}
      <p>The following workstation applications will stop:</p>
      <ul>
        {#each grant.affectedApps as app, index (`${index}-${app}`)}
          <li>{app}</li>
        {/each}
      </ul>
    {:else}
      <p>All applications currently running inside the workstation will stop. Save open documents before continuing.</p>
    {/if}
  </div>
  {#snippet actions()}
    <button type="button" class="dialog-btn" onclick={closeConfirmDialog}>Cancel</button>
    <button type="button" class="dialog-btn primary" onclick={() => void handleConfirmRestart()}>
      Restart workstation
    </button>
  {/snippet}
</Dialog>

<Dialog
  open={confirmDialog === 'end'}
  title="End workstation session?"
  description="Signs out the workstation session and closes every running workstation application. Any unsaved documents will be lost."
  onclose={closeConfirmDialog}
>
  <div class="confirm-content">
    {#if grant && grant.affectedApps.length > 0}
      <p>Applications that will close:</p>
      <ul>
        {#each grant.affectedApps as app, index (`${index}-${app}`)}
          <li>{app}</li>
        {/each}
      </ul>
    {/if}
    <p>Choose Disconnect instead if you want to leave your work running in the background.</p>
  </div>
  {#snippet actions()}
    <button type="button" class="dialog-btn" onclick={closeConfirmDialog}>Cancel</button>
    <button type="button" class="dialog-btn danger" onclick={() => void handleConfirmEnd()}>
      End workstation
    </button>
  {/snippet}
</Dialog>

<Dialog
  open={confirmDialog === 'share-desktop'}
  title="Switch to full workstation desktop?"
  description={viewerCount > 0
    ? 'Viewers are currently watching shared applications. Switching to the full workstation desktop will disconnect attached viewers first so private desktop windows are never exposed without consent.'
    : 'You are about to expose the full workstation desktop instead of only selected applications.'}
  onclose={closeConfirmDialog}
>
  {#snippet actions()}
    <button type="button" class="dialog-btn" onclick={closeConfirmDialog}>Cancel</button>
    {#if viewerCount > 0}
      {#if effectiveCaps?.manageAudience}
        <button
          type="button"
          class="dialog-btn"
          onclick={() => {
            if (!isAttachmentCurrent(confirmAttachmentId, activeAttachmentSignal)) {
              closeConfirmDialog();
              return;
            }
            const nextId = pendingPresentationId;
            const viewerIds = viewerMembers.map((m) => m.id);
            closeConfirmDialog();
            if (nextId) void commitPresentation(nextId, { reauthorizeViewers: viewerIds });
          }}
        >
          Re-authorize current viewers
        </button>
      {/if}
      <button
        type="button"
        class="dialog-btn primary"
        onclick={() => {
          if (!isAttachmentCurrent(confirmAttachmentId, activeAttachmentSignal)) {
            closeConfirmDialog();
            return;
          }
          const nextId = pendingPresentationId;
          closeConfirmDialog();
          if (nextId) void commitPresentation(nextId, { disconnectViewers: true });
        }}
      >
        Disconnect viewers &amp; switch to desktop
      </button>
    {:else}
      <button
        type="button"
        class="dialog-btn primary"
        onclick={() => {
          if (!isAttachmentCurrent(confirmAttachmentId, activeAttachmentSignal)) {
            closeConfirmDialog();
            return;
          }
          const nextId = pendingPresentationId;
          closeConfirmDialog();
          if (nextId) void commitPresentation(nextId, {});
        }}
      >
        Switch to desktop
      </button>
    {/if}
  {/snippet}
</Dialog>

<style>
  .work-root {
    min-height: 100dvh;
    background: var(--bg);
    color: var(--ink);
  }
  .auth-stage {
    min-height: 100dvh;
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: center;
    gap: var(--space-5);
    padding: var(--space-5);
  }
  .stream-stage {
    position: relative;
    width: 100vw;
    height: 100dvh;
    overflow: hidden;
    background: var(--media-black);
  }
  .video-surface {
    position: relative;
    width: 100%;
    height: 100%;
    display: grid;
    place-items: center;
    outline: none;
  }
  .video-surface:focus-visible {
    box-shadow: var(--ring-media-focus);
  }
  video {
    width: 100%;
    height: 100%;
    object-fit: contain;
    background: var(--media-black);
  }
  .cursor-overlay {
    position: absolute;
    top: 0;
    left: 0;
    pointer-events: none;
    z-index: var(--z-raised);
  }
  .wake-handle {
    position: fixed;
    top: 0;
    left: 50%;
    transform: translateX(-50%);
    z-index: var(--z-dock);
    min-height: var(--control-height);
    padding: var(--space-1-5) var(--space-4);
    border: 1px solid var(--line-strong);
    border-top: 0;
    border-radius: 0 0 var(--radius) var(--radius);
    background: var(--panel);
    color: var(--ink);
    font-size: var(--text-xs);
    font-weight: var(--weight-semibold);
    cursor: pointer;
    box-shadow: var(--shadow);
  }
  .wake-handle:hover {
    background: var(--panel-raised);
  }
  .live-notice {
    position: fixed;
    bottom: var(--space-3);
    inset-inline-start: var(--space-3);
    z-index: var(--z-toast);
    display: flex;
    align-items: center;
    gap: var(--space-3);
    max-width: min(32rem, calc(100vw - var(--space-5)));
    padding: var(--space-2) var(--space-4);
    border: 1px solid var(--line-strong);
    border-radius: var(--radius);
    background: var(--panel);
    color: var(--ink);
    font-size: var(--text-sm);
    box-shadow: var(--shadow-raised);
  }
  .notice-close {
    min-height: var(--control-height);
    padding: var(--space-1) var(--space-2);
    border: 1px solid var(--line);
    border-radius: var(--radius-sm);
    background: var(--sunken);
    color: var(--ink);
    font-size: var(--text-xs);
    cursor: pointer;
    flex: none;
  }
  .drawer-stack {
    position: fixed;
    top: calc(var(--work-toolbar-h, var(--bar-height)) + var(--space-3));
    bottom: var(--space-4);
    inset-inline-end: var(--space-3);
    z-index: var(--z-overlay);
    display: flex;
    flex-direction: column;
    align-items: flex-end;
    gap: var(--space-3);
    max-width: calc(100vw - var(--space-5));
    pointer-events: none;
  }
  .drawer-stack.with-notice {
    bottom: calc(var(--space-5) + var(--work-notice-h, 0px));
  }
  .drawer-stack > :global(*) {
    pointer-events: auto;
    max-height: 100%;
    overflow-y: auto;
  }
  .media-prompts {
    position: absolute;
    z-index: var(--z-sticky);
    display: flex;
    flex-wrap: wrap;
    justify-content: center;
    gap: var(--space-3);
    padding: var(--space-4);
  }
  .resume-play {
    min-height: var(--control-height);
    padding: var(--space-3) var(--space-5);
    border: 1px solid var(--accent);
    border-radius: var(--radius);
    background: var(--accent);
    color: var(--accent-ink);
    font-size: var(--text-sm);
    font-weight: var(--weight-semibold);
    cursor: pointer;
  }
  .resume-play.audio-prompt {
    border-color: var(--warn-line);
    background: var(--panel);
    color: var(--ink);
  }
  .confirm-content {
    display: grid;
    gap: var(--space-2);
    font-size: var(--text-sm);
    color: var(--ink-2);
  }
  .confirm-content ul {
    margin: 0;
    padding-inline-start: var(--space-5);
    display: grid;
    gap: var(--space-1);
    color: var(--ink);
  }
  .dialog-btn {
    min-height: var(--control-height);
    padding: var(--space-2) var(--space-4);
    border: 1px solid var(--line-strong);
    border-radius: var(--radius);
    background: var(--panel);
    color: var(--ink);
    font-size: var(--text-sm);
    font-weight: var(--weight-medium);
    cursor: pointer;
  }
  .dialog-btn.primary {
    background: var(--accent);
    border-color: var(--accent);
    color: var(--accent-ink);
  }
  .dialog-btn.danger {
    border-color: var(--danger-line);
    color: var(--danger);
  }
  .dialog-btn.danger:hover {
    background: var(--danger-soft);
    border-color: var(--danger);
  }
</style>
