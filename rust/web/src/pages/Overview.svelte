<script lang="ts">
  import { onMount } from 'svelte';
  import Button from '../components/Button.svelte';
  import Icon from '../components/Icon.svelte';
  import AppCover from '../components/library/AppCover.svelte';
  import CoopCard from '../components/overview/CoopCard.svelte';
  import GuestsCard from '../components/overview/GuestsCard.svelte';
  import InviteCard from '../components/overview/InviteCard.svelte';
  import { coverPath, coverStyle } from '../components/library/app';
  import { launcherOf, LAUNCHER_NAMES } from '../components/library/selection.svelte';
  import { homeLead, problems } from '../lib/host-readiness';
  import { errorMessage as reason } from '../lib/errors';
  import { dismissWarning, fixes } from '../lib/host-fixes.svelte';
  import CopyButton from '../components/CopyButton.svelte';
  import Panel from '../components/Panel.svelte';
  import ConnectHelp from '../components/overview/ConnectHelp.svelte';
  import PairingBanner from '../components/PairingBanner.svelte';
  import PairPanel from '../components/devices/PairPanel.svelte';
  import ConnectionList from '../components/overview/ConnectionList.svelte';
  import WorkDesktops from '../components/workstations/WorkDesktops.svelte';
  import { extractWorkstationOverview } from '../lib/workstations';
  import { checkLink, gameAccess, gameStep, type GameAccess } from '../components/overview/game-readiness';
  import ReviewFix from '../components/overview/ReviewFix.svelte';
  import HostReadiness from '../components/overview/HostReadiness.svelte';
  import RunningApp from '../components/overview/RunningApp.svelte';
  import SessionDisplay from '../components/overview/SessionDisplay.svelte';
  import LiveCommandStage from '../components/overview/LiveCommandStage.svelte';
  import StreamCard from '../components/overview/StreamCard.svelte';
  import SuspendedGameBanner from '../components/session/SuspendedGameBanner.svelte';
  import { heroGame, pairedCopy, readyCopy } from '../components/overview/now-playing';
  import {
    api, ApiError, PERM, type App, type Client, type CoopSessions, type GuestInvites, type PowerStatus, type PrivacyCurtainStatus, type QuickSuspendStatus, type SessionGuestsStatus, type SessionStatus,
    type StreamSession,
  } from '../lib/api';
  import { shown as guestsShown } from '../lib/session-guests';
  import { isSuspended } from '../lib/quick-suspend';
  import { endedTitle, endedTone, endText, homeSessions, lastEnded, liveCoop } from '../lib/coop-view';
  import Banner from '../components/Banner.svelte';
  import { confirm, failed } from '../lib/feedback.svelte';
  import { marked, poll } from '../lib/format';
  import { checkPowerStatus } from '../lib/power';
  import { link } from '../lib/router.svelte';
  import { fetchSessionStatus, refreshMetadata, session } from '../lib/session.svelte';

  let sessions = $state<StreamSession[] | null>(null);
  let status = $state<SessionStatus | null>(null);
  /** Quick Suspend's state; null while unknown or when the host did not answer. */
  let quick = $state<QuickSuspendStatus | null>(null);
  /** Live physical monitor privacy curtain state; null while unknown or on older hosts. */
  let curtain = $state<PrivacyCurtainStatus | null>(null);
  let sessionsError = $state<string | null>(null);
  let statusError = $state<string | null>(null);
  let metadataError = $state<string | null>(null);
  let rechecking = $state(false);
  let detailsOpen = $state(false);
  let helpOpen = $state(false);
  let apps = $state<App[] | null>(null);
  let appsError = $state('');
  let access = $state<GameAccess | null>(null);
  let idleConnected = $state<number>();
  let latestGames = 0;
  async function loadGames() {
    const id = ++latestGames;
    try {
      const next = (await api.apps.list()).apps;
      if (!mounted || id !== latestGames) return;
      apps = next;
      appsError = '';
    } catch (error) {
      if (!mounted || id !== latestGames) return;
      appsError = reason(error);
    }
  }
  /** uuid of the device being disconnected. */
  let disconnecting = $state<string | null>(null);
  /** Undefined before pairing, a client on success, null while pairing another. */
  let welcomed = $state<Client | null>();
  const canLaunch = $derived(welcomed?.enabled && (welcomed.perm & PERM.LAUNCH_APPS) !== 0);

  // Whether devices can wake this PC, once one is paired: read on arrival and on Recheck, never polled.
  let power = $state<PowerStatus | null>(null);
  /** Why wake-on-LAN could not be read; without it the wake check silently vanished. */
  let powerError = $state<string | null>(null);
  let powerAsked = false;
  let latestPower = 0;
  async function loadPower() {
    const id = ++latestPower;
    try {
      const next = checkPowerStatus(await api.power.status());
      if (!mounted || id !== latestPower) return;
      power = next;
      powerError = null;
    } catch (error) {
      if (!mounted || id !== latestPower) return;
      power = null;
      powerError = reason(error);
    }
  }

  // Live co-op games: one card each, with the paired devices to invite while one runs.
  let coop = $state<CoopSessions | null>(null);
  let coopAt = $state(0);
  let coopError = $state('');
  let coopClients = $state<Client[] | null>(null);
  let coopClientsError = $state('');
  const coopGames = $derived(homeSessions(coop));
  const coopEnded = $derived(lastEnded(coop));
  /** The ended session whose banner was dismissed. */
  let coopDismissed = $state<number | null>(null);
  let latestCoop = 0;
  async function refreshCoop() {
    const id = ++latestCoop;
    let next: CoopSessions;
    try {
      next = await api.coop.sessions();
      if (!mounted || id !== latestCoop) return;
      coop = next;
      coopAt = Date.now();
      coopError = '';
    } catch (error) {
      if (!mounted || id !== latestCoop) return;
      // A host without co-op answers nothing to show; a card already shown says it is stale.
      coopError = reason(error);
      return;
    }
    if (!liveCoop(next).length) return;
    try {
      // After the status's await, so marked here: the poll's own mark covers only its first request.
      const list = (await marked(() => api.clients.list())).clients;
      if (!mounted || id !== latestCoop) return;
      coopClients = list;
      coopClientsError = '';
    } catch (error) {
      if (!mounted || id !== latestCoop) return;
      coopClientsError = reason(error);
    }
  }

  const metadata = $derived(session.metadata);
  const streams = $derived((sessions ?? []).filter((item) => item.role === 'stream'));
  const others = $derived((sessions ?? []).filter((item) => item.role !== 'stream'));
  const live = $derived(streams.filter((item) => item.state === 'RUNNING').length);
  // One device can have both video and input connections. Count each UUID once,
  // and never present a failed poll as a PC with no active sessions.
  const active = $derived(sessionsError ? undefined : sessions?.filter((item) => item.state === 'RUNNING'));
  const unavailable = $derived(Boolean(sessionsError || statusError || metadataError));
  const paired = $derived((metadata?.paired_devices ?? 0) > 0);
  /** One summarized sentence per stale source, for the single banner below. */
  const staleParts = $derived.by<string[]>(() => {
    const parts: string[] = [];
    if (sessionsError) parts.push(sessions ? `showing the last known stream state (${sessionsError})` : `streams could not be loaded (${sessionsError})`);
    if (statusError) parts.push(`the running app could not be refreshed (${statusError})`);
    if (metadataError) parts.push(`this PC's details could not be refreshed (${metadataError})`);
    if (powerError && paired) parts.push(`wake-on-LAN status is unknown (${powerError})`);
    return parts;
  });
  const wakePower = $derived(paired ? power : null);
  // What needs a look, ranked: the hero leads with the first and its button fixes it.
  const found = $derived(metadata ? problems(metadata, wakePower, fixes.dismissed) : []);
  const top = $derived(found[0]);
  const lead = $derived(homeLead({
    unavailable,
    loaded: Boolean(sessions && status && metadata),
    live: live > 0,
    paired,
    probing: metadata?.encoder_status.state === 'checking',
    top,
  }));
  /** Nothing paired yet: pairing is the top of Home, and stays there with the new device's card once one pairs. */
  const firstRun = $derived(Boolean(metadata) && !unavailable && !live && !top?.blocking && (!paired || welcomed !== undefined));
  const pairBelow = $derived(!firstRun && !paired && metadata && !unavailable);
  // A fresh device list is needed only for idle guidance. Keep pairing on
  // PairPanel's own list and never add a client poll to a running session.
  const checkAccess = $derived(!firstRun && !status?.appRunning && !active?.length &&
    (lead === 'ready' || lead === 'problem') && metadata?.encoder_status.state !== 'checking');
  // A paired device can be connected without streaming. Reuse the idle
  // access check for that count, and deduplicate live session connections.
  const connected = $derived(checkAccess ? idleConnected : active && new Set(active.map(item => item.uuid)).size);
  $effect(() => {
    access = null;
    idleConnected = undefined;
    if (!checkAccess || !metadata) return;
    let current = true;
    void marked(() => api.clients.list()).then(({ clients }) => {
      if (!current) return;
      access = gameAccess(clients);
      idleConnected = clients.filter(client => client.connected).length;
    }).catch(() => {
      if (current) access = 'unknown';
    });
    return () => { current = false; };
  });
  const nextStep = $derived(checkAccess ? gameStep(access, apps) : null);
  const pairedStep = $derived(welcomed && canLaunch ? gameStep(gameAccess([welcomed]), apps) : null);
  const checking = $derived(lead === 'checking' || (lead === 'problem' && metadata?.encoder_status.state === 'checking') ||
    (checkAccess && (!access || (!nextStep && !apps && !appsError))));
  // Optional wake and audio setup must not hide where to start a playable stream.
  const limited = $derived(lead === 'problem' && metadata?.encoder_status.state === 'ready' &&
    found.every((item) => item.id === 'wake' || item.id === 'audio'));
  const heroProblem = $derived(!firstRun && !nextStep && !checking && !limited && (lead === 'blocked' || lead === 'problem') ? top : undefined);
  /** The checks list itself: for the problems the hero doesn't name, or on request. */
  const showChecks = $derived(detailsOpen || found.length > (heroProblem ? 1 : 0));
  // A stream of the desktop shows no last-played game as if it were playing.
  const game = $derived.by(() => {
    const current = paired ? heroGame(apps, status) : null;
    return lead === 'live' && current?.state === 'last' ? null : current;
  });
  const addresses = $derived(
    metadata ? (metadata.pc_addresses ?? []).filter((address) => address !== metadata.pc_address) : [],
  );

  const heading = $derived.by(() => {
    if (firstRun) {
      if (welcomed) return canLaunch && !pairedStep && apps && metadata?.encoder_status.state === 'ready' && !top
        ? 'Ready to play' : 'Device paired';
      return paired ? 'Pair another device' : 'Let’s connect your device';
    }
    if (lead === 'live') return 'Streaming';
    if (lead === 'unavailable') return metadataError ? 'Can’t reach this PC' : 'Session status unavailable';
    if (checking) return 'Checking this PC…';
    if (nextStep) return nextStep.heading;
    if (heroProblem) return heroProblem.headline;
    if (status?.appRunning) return status.paused ? 'Game paused' : 'Game running';
    if (active?.length) return 'Device connected';
    if (appsError) return 'Can’t load your games';
    if (limited) return found.some((item) => item.id === 'audio') ? 'Ready without sound' : 'Ready while awake';
    return 'Ready to play';
  });
  const copy = $derived.by(() => {
    if (firstRun) {
      if (welcomed && !canLaunch) return 'This device can’t start games with its current permissions. Review its access in Devices.';
      if (welcomed && metadata?.encoder_status.state === 'checking') return 'Rubylight is still checking the video encoder.';
      if (pairedStep) return pairedStep.copy;
      if (welcomed && !apps) return appsError ? 'Check the Games library or retry below.' : 'Loading games…';
      return canLaunch && welcomed ? pairedCopy(welcomed.name, metadata?.host_name) : '';
    }
    if (lead === 'unavailable') return metadataError
      ? 'Check that Rubylight is running on this PC and try again.'
      : 'Rubylight couldn’t confirm what’s running. Retry to get the current session status.';
    if (checking) return checkAccess ? 'Checking games and device permissions…' : 'Checking streaming, displays and audio…';
    if (nextStep) return nextStep.copy;
    if (heroProblem) return heroProblem.help || heroProblem.text;
    if (game && game.state !== 'last') return game.state === 'paused'
      ? `Open Nightjar or Moonlight on a paired device to resume ${game.name}.`
      : `${game.name} is running on this PC.`;
    if (active?.length) return 'Check the connections below to see how this PC is in use.';
    if (appsError) return 'Check the Games library or retry below.';
    if (paired) return readyCopy(metadata?.host_name);
    return '';
  });
  const gameLabel = $derived(!game ? '' : game.state === 'paused' ? 'Paused' : game.state === 'running' ? 'Running' : 'Last played');
  /** A device streams: the live command stage is the top of Home, with every stream's row and Quit game in it. */
  const staged = $derived(lead === 'live' && streams.length > 0);
  const showArt = $derived(!status?.appRunning && !active?.length && !sessionsError);
  const allowPair = $derived(!firstRun && !pairBelow && !unavailable && !checking &&
    nextStep?.href !== '/devices?pair=qr');
  const browseGames = $derived(allowPair && checkAccess && access === 'ready' && apps?.length);
  const pcState = $derived(unavailable ? 'Status unavailable' : !metadata ? 'Checking…' : 'Online');
  const workOverview = $derived(extractWorkstationOverview(metadata, status));
  const showOpenWork = $derived(
    Boolean(
      workOverview &&
        (workOverview.readiness === 'ready' ||
          workOverview.phase === 'active' ||
          workOverview.phase === 'detached'),
    ),
  );
  const workAgent = $derived(
    workOverview?.agent &&
      (workOverview.agent.active || workOverview.agent.paused || workOverview.agent.awaiting_approval)
      ? workOverview.agent
      : null,
  );
  const workCard = $derived.by(() => {
    if (!workOverview) {
      return {
        href: '/workstations',
        mode: 'Check availability',
        detail: 'Review device access for a separate Windows desktop.',
        tone: 'accent' as 'accent' | 'ok' | 'warn' | 'danger',
      };
    }
    const href = workOverview.next_action?.href ?? '/workstations';
    if (workOverview.emergency) {
      return {
        href: '/workstations',
        mode: workOverview.emergency === 'disconnecting' ? 'Disconnecting' : 'Disconnected at PC',
        detail: 'New Work connections need local approval until Rubylight restarts.',
        tone: 'warn' as const,
      };
    }
    if (workOverview.phase === 'active' || workOverview.phase === 'detached' || workOverview.phase === 'blocked') {
      const mode =
        workOverview.phase === 'active'
          ? 'Active session'
          : workOverview.phase === 'detached'
            ? 'Session running'
            : 'Session blocked';
      const parts: string[] = [];
      if (workOverview.controller) parts.push(`Controller: ${workOverview.controller}`);
      else if (workOverview.phase === 'detached') parts.push('Detached — apps running');
      if (workOverview.viewer_count > 0) {
        const viewerLabel =
          workOverview.viewers.length > 0 && workOverview.viewers.length <= 2
            ? `${workOverview.viewer_count === 1 ? 'Viewer' : 'Viewers'}: ${workOverview.viewers.join(', ')}`
            : `${workOverview.viewer_count} ${workOverview.viewer_count === 1 ? 'viewer' : 'viewers'}`;
        parts.push(viewerLabel);
      }
      if (!parts.length && workOverview.next_action?.label) parts.push(workOverview.next_action.label);
      return {
        href,
        mode,
        detail: parts.join(' · ') || 'Manage the active workstation session and viewers.',
        tone: (workOverview.phase === 'blocked' ? 'danger' : workOverview.phase === 'active' ? 'ok' : 'warn') as 'ok' | 'warn' | 'danger',
      };
    }
    if (workOverview.readiness === 'ready') {
      return {
        href,
        mode: 'Ready',
        detail: workOverview.next_action?.label
          ? `${workOverview.next_action.label}${workOverview.next_action.detail ? ` — ${workOverview.next_action.detail}` : ''}`
          : 'Separate Windows desktop is ready. Review device access and resource profiles.',
        tone: 'ok' as const,
      };
    }
    if (workOverview.readiness === 'needs_repair') {
      return {
        href,
        mode: 'Repair needed',
        detail: workOverview.next_action?.label || 'Review owned workstation recovery items.',
        tone: 'warn' as const,
      };
    }
    if (workOverview.readiness === 'needs_setup') {
      return {
        href,
        mode: 'Setup needed',
        detail: workOverview.next_action?.label || 'Finish guided checks and device permissions.',
        tone: 'warn' as const,
      };
    }
    if (workOverview.readiness === 'blocked') {
      return {
        href,
        mode: 'Blocked',
        detail: workOverview.next_action?.label || 'Review blocked readiness checks for this PC.',
        tone: 'danger' as const,
      };
    }
    return {
      href,
      mode: 'Unavailable',
      detail: workOverview.next_action?.label || 'Review readiness checks and device access for a separate Windows desktop.',
      tone: 'accent' as const,
    };
  });
  // Keep the last or running game reachable by name even outside the first six.
  const shelf = $derived.by(() => {
    if (!apps) return [];
    const recent = !staged && game?.app;
    return recent ? [recent, ...apps.filter((app) => app !== recent).slice(0, 5)] : apps.slice(0, 6);
  });

  // Newest wins: a poll still in flight must not overwrite the refresh that follows a disconnect.
  let latestSessions = 0;
  async function refreshSessions() {
    const id = ++latestSessions;
    const [list, current, paused, curtainReply] = await Promise.allSettled([
      api.sessions.streams(),
      fetchSessionStatus(),
      api.sessions.suspendStatus(),
      api.privacyCurtain.status(),
    ]);
    if (id !== latestSessions) return;
    quick = paused.status === 'fulfilled' ? paused.value : null;
    curtain = curtainReply.status === 'fulfilled' ? curtainReply.value : null;
    if (list.status === 'fulfilled') {
      sessions = list.value.sessions ?? [];
      if (live) welcomed = undefined;
      sessionsError = null;
    } else {
      sessionsError = reason(list.reason);
    }
    if (current.status === 'fulfilled') {
      status = current.value;
      statusError = null;
    } else {
      statusError = reason(current.reason);
    }
  }

  let mounted = false;
  let stopMetadata: (() => void) | null = null;
  const metadataNeedsPoll = () =>
    Boolean(metadataError) || !session.metadata || session.metadata.encoder_status.state === 'checking';

  function stopMetadataPoll() {
    stopMetadata?.();
    stopMetadata = null;
  }

  function startMetadataPoll() {
    if (!mounted || stopMetadata) return;
    let stop: (() => void) | null = null;
    let cancelImmediately = false;
    stop = poll(async () => {
      await loadMetadata();
      if (!metadataNeedsPoll()) {
        if (stop) {
          stop();
          if (stopMetadata === stop) stopMetadata = null;
        } else {
          cancelImmediately = true;
        }
      }
    }, 30_000);
    if (cancelImmediately) {
      stop();
    } else {
      stopMetadata = stop;
    }
  }

  function syncMetadataPoll() {
    if (!mounted) return;
    if (metadataNeedsPoll()) startMetadataPoll();
    else stopMetadataPoll();
  }

  async function loadMetadata() {
    try {
      await refreshMetadata();
      metadataError = null;
    } catch (failure) {
      metadataError = reason(failure);
    }
  }

  async function recheck() {
    rechecking = true;
    await Promise.all([loadMetadata(), paired ? loadPower() : undefined, unavailable ? refreshSessions() : undefined]);
    syncMetadataPoll();
    rechecking = false;
  }

  /** A fix finished: a wake fix brings the new wake status; a settings fix refreshed the details itself. */
  function fixed(next: PowerStatus | null) {
    if (next) power = next;
  }

  async function disconnect(target: StreamSession) {
    const name = target.device_name || 'this device';
    const ok = await confirm({
      title: `Disconnect ${name}?`,
      message: 'Every connection from this device ends. The running app stays open, and the device can connect again.',
      confirm: 'Disconnect',
    });
    if (!ok) return;
    disconnecting = target.uuid;
    try {
      await api.clients.disconnect(target.uuid);
      await refreshSessions();
    } catch (failure) {
      failed(`Disconnecting ${name} failed`, failure);
    } finally {
      disconnecting = null;
    }
  }

  // Guests from paired devices in the running game, and devices waiting to join it.
  let deviceGuests = $state<SessionGuestsStatus | null>(null);
  // Invites to play over the internet: the links waiting and the devices paired from one.
  let invites = $state<GuestInvites | null>(null);
  let latestGuests = 0;
  let latestInvites = 0;
  function syncDeviceGuests(next: SessionGuestsStatus | null) {
    latestGuests++;
    deviceGuests = next;
    session.guestStatus = next;
  }
  function syncInvites(next: GuestInvites | null) {
    latestInvites++;
    invites = next;
  }
  async function refreshDeviceGuests() {
    const guestId = ++latestGuests;
    try {
      const next = await api.sessionGuests.status();
      if (mounted && guestId === latestGuests) syncDeviceGuests(next);
    } catch {
      // A host without guests answers nothing to show.
      if (mounted && guestId === latestGuests) syncDeviceGuests(null);
    }
    if (!mounted) return;
    const inviteId = ++latestInvites;
    try {
      // Asked after the status's await, past the poll's own mark: unmarked, it would count as someone using the
      // console every two seconds and keep the PC from sleeping while this page is open.
      const nextInvites = await marked(() => api.sessionGuests.invites());
      if (mounted && inviteId === latestInvites) invites = nextInvites;
    } catch (error) {
      // A missed answer keeps the last one: taking the card away would lose a link it shows only once. A refusal
      // (this account may no longer invite, or the host has no invites) has nothing to show.
      if (mounted && inviteId === latestInvites && error instanceof ApiError && error.status >= 400 && error.status < 500) {
        invites = null;
      }
    }
  }

  // Back from "Cannot connect": the details load again instead of keeping the outage's error until the next poll.
  let wasReconnecting = false;
  $effect(() => {
    const reconnecting = session.reconnecting;
    if (wasReconnecting && !reconnecting) void loadMetadata().then(syncMetadataPoll);
    wasReconnecting = reconnecting;
  });

  $effect(() => {
    if (!paired || powerAsked) return;
    powerAsked = true;
    void loadPower();
  });

  onMount(() => {
    mounted = true;
    void loadGames();
    const stopSessions = poll(refreshSessions, 2000);
    // Only poll /api/metadata while encoder probing is pending; once finished, stop polling
    // so Home does not trigger periodic DXGI/WASAPI/VDD enumeration during gaming.
    if (metadataNeedsPoll() || !(session.live?.streams ?? 0)) startMetadataPoll();
    const stopCoop = poll(refreshCoop, 3000);
    const stopGuests = poll(refreshDeviceGuests, 2000);
    const onVisibility = () => {
      if (document.visibilityState === 'visible' && !live && !stopMetadata) {
        void marked(loadMetadata).then(syncMetadataPoll);
      }
    };
    document.addEventListener('visibilitychange', onVisibility);
    return () => {
      mounted = false;
      document.removeEventListener('visibilitychange', onVisibility);
      stopSessions();
      stopMetadataPoll();
      stopCoop();
      stopGuests();
    };
  });
</script>

<h1 class="visually-hidden">Home</h1>

{#if session.pending.length && !firstRun && !pairBelow}
  <PairingBanner requests={session.pending} />
{/if}

{#snippet connectionHelp()}
  <button class="help" aria-expanded={helpOpen} aria-controls={helpOpen ? 'connection-help' : undefined}
    onclick={() => (helpOpen = !helpOpen)}>
    <Icon name="help" size={18} /> Connection help <Icon name="chevron" size={15} />
  </button>
{/snippet}

<section class="summary" aria-label="PC status">
  <div class="readiness">
    <div class="identity">
      <p class="machine"><bdi>{metadata?.host_name || 'This PC'}</bdi></p>
      <button class="details-link" class:open={detailsOpen} onclick={() => (detailsOpen = !detailsOpen)}
        aria-label={detailsOpen ? 'Hide PC details' : 'PC details'} aria-expanded={detailsOpen}
        aria-controls={detailsOpen ? 'pc-details checks' : undefined} aria-describedby="pc-state">
        <span class="dot" class:online={metadata && !unavailable} class:warn={unavailable}></span>
        <span id="pc-state">{pcState}</span>
        <span class="label">{detailsOpen ? 'Hide PC details' : 'PC details'}</span><Icon name="chevron" size={14} />
      </button>
    </div>
    {#if !firstRun && (active || detailsOpen)}
      <div class="counts">
        <a href="/sessions" use:link>Active sessions <strong>{active?.length ?? '–'}</strong></a>
        <a href="/devices?view=paired" use:link>Connected devices <strong>{connected ?? '–'}</strong></a>
      </div>
    {/if}
  </div>
  {#if detailsOpen}
    <div id="pc-details" class="details">
      {#if metadata}
        <Panel title="This PC">
          <dl class="facts">
            <dt class="host-address">Address</dt>
            <dd class="row host-address">
              <span class="num">{metadata.pc_address}</span>
              <CopyButton value={metadata.pc_address} label="Copy address" what="the address" />
            </dd>
            {#each addresses as address}<dt class="host-address">Other address</dt><dd class="num host-address">{address}</dd>{/each}
            <dt class="host-version">Version</dt><dd class="host-version">{metadata.version}</dd>
          </dl>
        </Panel>
      {/if}
      {@render checks()}
    </div>
  {/if}
  {#if firstRun}
    <div class="pair">
      <h2>{heading}</h2>
      {#if copy}<p role="status">{copy}</p>{/if}
      <PairPanel bare onpaired={(client) => (welcomed = client)} />
      <div class="actions">
        {#if welcomed && !canLaunch}<Button href="/devices?view=paired">Review devices</Button>{/if}
        {#if pairedStep && pairedStep.href !== '/devices?pair=qr'}<Button href={pairedStep.href}>{pairedStep.action}</Button>{/if}
        {@render connectionHelp()}
      </div>
    </div>
  {:else if !staged}
    <div class="guide" class:illustrated={showArt}>
      {#if showArt}
        <div class="landscape" class:unavailable={unavailable || heroProblem?.blocking}>
          <SessionDisplay idle />
        </div>
      {/if}
      <div class="start">
        <div class="context"><Icon name="gamepad" size={20} />Game streaming{#if !unavailable && !checking && active?.length === 0 && !status?.appRunning}{' · Idle'}{/if}</div>
        <h2>{heading}</h2>
        <p role="status">{copy}</p>
        <div class="actions">
          {#if unavailable || nextStep && access === 'unknown'}
            <Button variant="primary" icon="refresh" busy={rechecking} onclick={recheck}>Retry</Button>
          {/if}
          {#if nextStep}
            <Button variant={access === 'unknown' ? 'secondary' : 'primary'} href={nextStep.href}>{nextStep.action}</Button>
          {:else if heroProblem?.fix}
            <ReviewFix check={heroProblem} primary onfixed={fixed} onrecheck={recheck} />
          {:else if heroProblem?.href}
            <Button variant="primary" href={checkLink(heroProblem)}>{heroProblem.settings}</Button>
          {:else if heroProblem?.warning}
            <Button href="/troubleshoot" variant="primary">Troubleshoot</Button>
            <Button variant="ghost" busy={fixes.running === heroProblem.id} disabled={Boolean(fixes.running)}
              onclick={() => heroProblem && dismissWarning(heroProblem, recheck)}>Dismiss</Button>
          {:else if browseGames}
            <Button icon="gamepad" variant="primary" href="/library">Browse games</Button>
          {:else if allowPair}
            <Button icon="link" href="/devices?pair=qr">Pair a device</Button>
          {/if}
          {#if heroProblem && !showChecks}
            <Button variant="ghost" icon="refresh" busy={rechecking} onclick={recheck}>Recheck</Button>
          {/if}
          {#if !checking}{@render connectionHelp()}{/if}
        </div>
      </div>
    </div>
  {/if}
  {#if helpOpen && !staged}
    <div class="details" id="connection-help">
      <Panel title="Connect from your device"><ConnectHelp metadata={metadataError ? null : metadata} /></Panel>
    </div>
  {/if}
</section>

{#snippet checks()}
  <div id="checks" class="anchor">
    <HostReadiness {metadata} power={wakePower} error={metadataError} checking={rechecking} onrecheck={recheck}
      compact={!detailsOpen}
      onfixed={fixed} skip={detailsOpen ? undefined : heroProblem?.id} />
  </div>
{/snippet}

{#if staged}
  <LiveCommandStage label="Live stream" {streams} {game} {status} stale={Boolean(sessionsError)} {quick} {curtain} {disconnecting} ondisconnect={disconnect} onchange={refreshSessions} />
{/if}
{#if quick && isSuspended(quick)}<SuspendedGameBanner {quick} onchange={refreshSessions} />{/if}
{#if staleParts.length}
  <p class="notice danger" role="alert">Some of this page is out of date: {staleParts.join('; ')}.</p>
{/if}

{#if showChecks && !detailsOpen && !unavailable}{@render checks()}{/if}
{#if pairBelow}<PairPanel />{/if}
{#if streams.length && !staged}
  <Panel title="Connected streams" flush>
    {#each streams as stream}<StreamCard {stream} busy={disconnecting === stream.uuid} ondisconnect={disconnect} />{/each}
  </Panel>
{/if}
{#if others.length}<Panel flush><ConnectionList sessions={others} busy={disconnecting} ondisconnect={disconnect} /></Panel>{/if}
{#if status?.appRunning && !staged}<RunningApp {status} {quick} error={statusError} onchange={refreshSessions} />{/if}

{#if coopError && coopGames.length}<p class="notice danger" role="alert">Showing the last known co-op state. {coopError}</p>{/if}
{#if coopEnded?.end && coopEnded.id !== coopDismissed}
  <Banner tone={endedTone(coopEnded.end)} title={endedTitle(coopEnded)} live ondismiss={() => (coopDismissed = coopEnded.id)}>
    {endText(coopEnded.end)}
  </Banner>
{/if}
{#each coopGames as coopGame (coopGame.id)}
  <CoopCard session={coopGame} clients={coopClients} clientsError={coopClientsError} at={coopAt} onchange={refreshCoop} />
{/each}
{#if deviceGuests && guestsShown(deviceGuests)}
  <GuestsCard status={deviceGuests} onchange={syncDeviceGuests} />
{/if}
<div class="tools">
  <nav aria-label="Quick links">
    <!-- Opening Workstations runs Windows discovery. Home reads only additive summary fields from metadata/status. -->
    <div class="work-row">
      <a class="work" href={workCard.href} use:link>
        <span class="desktop"><WorkDesktops /></span>
        <span class="work-copy">
          <strong>Workstations <span class="mode" class:ok={workCard.tone === 'ok'} class:warn={workCard.tone === 'warn'} class:danger={workCard.tone === 'danger'}>{workCard.mode}</span></strong>
          <span>{workCard.detail}</span>
        </span>
        <Icon name="chevron" />
      </a>
      {#if showOpenWork || workAgent}
        <div class="work-quick-actions">
          {#if workAgent}
            <span
              class="agent-pill"
              class:paused={workAgent.paused || workAgent.awaiting_approval}
              role="status"
            >
              {workAgent.awaiting_approval
                ? 'AI Agent Awaiting Approval'
                : workAgent.paused
                  ? 'AI Agent Paused'
                  : 'AI Agent Active'}
            </span>
            <a class="agent-quick-link" href="/workstations" use:link>
              {workAgent.awaiting_approval ? 'Approve / Deny' : 'Pause / Take over'}
            </a>
          {/if}
          {#if showOpenWork}
            <a class="open-work-cta" href="/work">
              <Icon name="external" size={16} /> Open Work
            </a>
          {/if}
        </div>
      {/if}
    </div>
    {#if staged || browseGames || allowPair && (heroProblem?.fix || heroProblem?.href || heroProblem?.warning || nextStep)}
      <div class="shortcuts">
        {#if staged}<a href="/library" use:link><Icon name="gamepad" size={20} />Games</a>{/if}
        {#if allowPair}<a href="/devices?pair=qr" use:link><Icon name="link" size={20} />Pair a device</a>{/if}
      </div>
    {/if}
  </nav>
  {#if !staged || appsError}
    <div class="games-heading">
      <h2>Games</h2>
      <a href="/library" use:link>Open library <Icon name="chevron" size={15} /></a>
    </div>
    {#if appsError}
      <div class="notice danger games-error" role="alert"><span>Could not load games: {appsError}</span><Button size="sm" onclick={loadGames}>Retry</Button></div>
    {:else if !apps}
      <p class="empty muted">Loading games…</p>
    {:else if !apps.length}
      <p class="empty">Games from Steam and your other launchers appear here automatically.</p>
    {:else}
      <div class="shelf">
        {#each shelf as app (app.uuid ?? app.name)}
          {@const source = launcherOf(app)}
          <a class="game" href={app.uuid ? `/library/${encodeURIComponent(app.uuid)}` : '/library'} use:link>
            <span class="thumbnail"><AppCover name={app.name} uuid={app.uuid} path={coverPath(app)} style={coverStyle(app)} /></span>
            <span>
              <strong>{app.name}</strong>
              {#if app['not-installed']}
                <small>Not installed</small>
              {:else if game?.app === app}
                <small class="recent">{gameLabel}</small>
              {:else if source}
                <small>{LAUNCHER_NAMES[source]}</small>
              {/if}
            </span>
          </a>
        {/each}
      </div>
    {/if}
  {/if}
  {#if invites && paired}
    <InviteCard {invites} onchange={syncInvites} />
  {/if}
</div>

<style>
  .anchor {
    display: grid;
    scroll-margin-top: var(--space-4);
  }
  .summary, .tools {
    min-width: 0;
    container-type: inline-size;
  }
  .readiness, .details-link, .counts, .counts a, .actions, .shortcuts,
  .shortcuts a, .games-heading, .games-heading a, .context, .help {
    display: flex;
    align-items: center;
    gap: var(--space-2);
  }
  .readiness, .games-heading {
    justify-content: space-between;
    flex-wrap: wrap;
  }
  .machine {
    font-family: var(--font-display);
    font-size: clamp(var(--text-xl), 9.8cqw, var(--text-2xl));
    font-weight: var(--weight-bold);
    letter-spacing: var(--tracking-display);
    line-height: var(--leading-tight);
  }
  .identity { min-width: 0; }
  .details-link, .help {
    min-height: var(--control-height);
    padding: 0;
    max-width: 100%;
    border: 0;
    border-radius: var(--radius-sm);
    background: none;
    cursor: pointer;
    text-align: start;
  }
  .details-link { color: var(--ink-2); font-weight: var(--weight-medium); }
  .details-link .label {
    padding-inline-start: var(--space-3);
    margin-inline-start: var(--space-1);
    border-inline-start: 1px solid var(--line);
  }
  .details-link :global(svg), .help :global(svg:last-child) { transition: transform var(--duration-base) var(--ease-standard); }
  .details-link :global(svg) { transform: rotate(90deg); }
  .details-link.open :global(svg) { transform: rotate(-90deg); }
  .dot {
    flex: none;
    width: 9px;
    height: 9px;
    border-radius: 50%;
    background: var(--muted);
  }
  .dot.online { background: var(--ok); }
  .dot.warn { background: var(--warn); }
  .details { animation: console-enter var(--duration-base) var(--ease-enter); display: grid; gap: var(--space-4); margin-block: var(--space-3); }
  .counts { gap: var(--space-2); flex-wrap: wrap; }
  .counts a {
    min-height: var(--control-height);
    padding: 0 var(--space-3);
    border: 1px solid var(--line);
    border-radius: var(--radius-pill);
    background: var(--panel);
    text-decoration: none;
    color: var(--muted);
    font-size: var(--text-sm);
    transition:
      border-color var(--duration-fast) var(--ease-standard),
      background-color var(--duration-fast) var(--ease-standard),
      color var(--duration-fast) var(--ease-standard);
  }
  .counts a:hover {
    border-color: var(--line-strong);
    background: var(--sunken);
  }
  .counts strong { font-size: var(--text); font-variant-numeric: tabular-nums; color: var(--ink); }
  .details-link:hover, .counts a:hover, .game:hover strong, .work:hover strong { color: var(--accent-text); }
  .guide {
    margin-block-start: var(--space-3);
    padding: var(--space-5);
    border-radius: var(--radius-lg);
    background: var(--panel);
    background-image: var(--wash);
    border: 1px solid var(--line);
    box-shadow: var(--edge), var(--shadow);
  }
  .guide.illustrated {
    display: grid;
    grid-template-columns: minmax(0, 1.08fr) minmax(0, 1fr);
    gap: var(--space-7);
    align-items: center;
  }
  .landscape {
    width: 100%;
    max-width: 484px;
    justify-self: center;
    overflow: hidden;
  }
  .landscape.unavailable { filter: grayscale(1); }
  .context { color: var(--ink-2); font-weight: var(--weight-semibold); margin-bottom: var(--space-2); }
  .guide h2, .pair h2 {
    font-size: var(--text-xl);
    font-weight: var(--weight-bold);
    letter-spacing: var(--tracking-display);
    line-height: var(--leading-tight);
    text-wrap: balance;
  }
  .illustrated h2 { font-size: clamp(var(--text-xl), 4.1cqw, var(--text-hero)); }
  .start p, .pair > p {
    margin-top: var(--space-3);
    font-size: var(--text-md);
    line-height: var(--leading-snug);
    letter-spacing: var(--tracking-tight);
    max-width: 45ch;
    color: var(--ink-2);
  }
  .actions { margin-top: var(--space-4); gap: var(--space-2) var(--space-4); flex-wrap: wrap; }
  .help, .shortcuts a, .games-heading a {
    color: var(--accent-text);
    cursor: pointer;
    font-weight: var(--weight-semibold);
    min-height: var(--control-height);
    text-decoration: none;
    border-radius: var(--radius-sm);
  }
  .help:hover, .shortcuts a:hover, .games-heading a:hover { text-decoration: underline; }
  .help[aria-expanded='true'] :global(svg:last-child) { transform: rotate(90deg); }
  .pair { display: grid; gap: var(--space-4); margin-block-start: var(--space-4); }
  .pair .actions, .pair > p { margin-top: 0; }
  .tools { display: grid; gap: var(--space-4); }
  nav { display: grid; gap: var(--space-3); }
  .work-row {
    display: grid;
    gap: var(--space-1);
    border: 1px solid var(--line);
    border-radius: var(--radius-lg);
    background: var(--panel);
    box-shadow: var(--edge), var(--shadow);
    overflow: hidden;
    transition: border-color var(--duration-fast) var(--ease-standard);
  }
  .work-row:hover {
    border-color: var(--line-strong);
  }
  .work-quick-actions {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-2) var(--space-3);
    padding: var(--space-2) var(--space-4) var(--space-3);
    border-top: 1px solid var(--line);
    background: var(--sunken);
  }
  .agent-pill {
    display: inline-flex;
    align-items: center;
    padding: 2px var(--space-3);
    border: 1px solid var(--agent-active-rim);
    border-radius: var(--radius-pill);
    background: var(--agent-active-fill);
    color: var(--agent-active-ink);
    font-size: var(--text-xs);
    font-weight: var(--weight-semibold);
    box-shadow: none;
  }
  .agent-pill.paused {
    border-color: var(--agent-paused-rim);
    background: var(--agent-paused-fill);
    color: var(--agent-paused-ink);
  }
  .agent-quick-link,
  .open-work-cta {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1-5);
    min-height: var(--control-height);
    padding: 0 var(--space-3);
    border: 1px solid var(--line-strong);
    border-radius: var(--radius-sm);
    background: var(--panel);
    color: var(--ink);
    font-size: var(--text-xs);
    font-weight: var(--weight-semibold);
    text-decoration: none;
  }
  .agent-quick-link:hover,
  .open-work-cta:hover {
    background: var(--sunken);
    color: var(--accent-text);
  }
  .work {
    display: grid;
    grid-template-columns: var(--bar-height) minmax(0, 1fr) auto;
    align-items: center;
    gap: var(--space-4);
    padding: var(--space-4) var(--space-5);
    text-decoration: none;
  }
  .work :global(svg:last-child) {
    color: var(--muted);
    transition:
      transform var(--duration-fast) var(--ease-standard),
      color var(--duration-fast) var(--ease-standard);
  }
  @media (prefers-reduced-motion: no-preference) {
    .work:hover :global(svg:last-child) {
      transform: translateX(3px);
      color: var(--accent-text);
    }
  }
  .work, .game {
    transition:
      background-color var(--duration-fast) var(--ease-standard),
      border-color var(--duration-fast) var(--ease-standard),
      translate var(--duration-fast) var(--ease-standard);
  }
  .work:hover, .game:hover { background: var(--sunken); }
  @media (prefers-reduced-motion: no-preference) {
    .game:active { translate: 0 1px; }
  }
  .work-copy { display: grid; gap: 2px; color: var(--ink-2); }
  .work-copy strong {
    display: flex;
    flex-wrap: wrap;
    align-items: baseline;
    column-gap: var(--space-3);
    color: var(--ink);
    font-size: var(--text-md);
    font-weight: var(--weight-semibold);
    letter-spacing: var(--tracking-tight);
  }
  .mode {
    display: inline-flex;
    align-items: center;
    padding: 1px var(--space-2);
    border: 1px solid var(--accent-line);
    border-radius: var(--radius-pill);
    background: var(--accent-soft);
    color: var(--accent-text);
    font-size: var(--text-xs);
    font-weight: var(--weight-semibold);
    letter-spacing: 0;
  }
  .mode.ok { border-color: var(--ok-line); background: var(--ok-soft); color: var(--ok); }
  .mode.warn { border-color: var(--warn-line); background: var(--warn-soft); color: var(--warn); }
  .mode.danger { border-color: var(--danger-line); background: var(--danger-soft); color: var(--danger); }
  .shortcuts {
    gap: var(--space-2);
    flex-wrap: wrap;
  }
  .shortcuts a {
    padding: 0 var(--space-3);
    border: 1px solid var(--line);
    border-radius: var(--radius);
    background: var(--panel);
    text-decoration: none;
    transition:
      background-color var(--duration-fast) var(--ease-standard),
      border-color var(--duration-fast) var(--ease-standard);
  }
  .shortcuts a:hover {
    background: var(--sunken);
    border-color: var(--line-strong);
    text-decoration: none;
  }
  .games-heading { margin-top: var(--space-1); }
  .shelf {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(min(100%, 17.5rem), 1fr));
    gap: var(--space-3);
  }
  .game {
    display: flex;
    align-items: center;
    gap: var(--space-3);
    padding: var(--space-3);
    border: 1px solid var(--line);
    border-radius: var(--radius-lg);
    background: var(--panel);
    box-shadow: var(--edge), var(--shadow);
    text-decoration: none;
  }
  .game:hover {
    border-color: var(--line-strong);
  }
  .game:focus-visible { outline-offset: -3px; }
  .game strong { font-weight: var(--weight-semibold); }
  .thumbnail {
    flex: none;
    width: 42px;
    --radius: var(--radius-sm);
  }
  small {
    display: block;
    font-size: var(--text-xs);
    color: var(--muted);
  }
  .recent { color: var(--accent-text); font-weight: var(--weight-medium); }
  .games-error { align-items: center; justify-content: space-between; flex-wrap: wrap; }
  .empty { color: var(--ink-2); }
  @container (max-width: 760px) {
    .readiness { gap: var(--space-2); }
    .guide { margin-block-start: var(--space-2); padding: var(--space-4); }
    .guide.illustrated { grid-template-columns: minmax(0, 1fr); gap: var(--space-4); }
    .illustrated h2 { font-size: clamp(var(--text-xl), 9.4cqw, var(--text-2xl)); }
    .start p { margin-block-start: var(--space-2); font-size: var(--text); }
    .landscape { max-width: 340px; }
    .counts { gap: var(--space-2); font-size: var(--text-xs); }
    .machine { font-size: var(--text-xl); }
    .identity { width: 100%; }
    .counts strong { font-size: var(--text-sm); }
    .work { grid-template-columns: var(--space-7) minmax(0, 1fr) auto; gap: var(--space-3); padding: var(--space-4); }
    .work-copy span { font-size: var(--text-xs); }
  }
</style>
