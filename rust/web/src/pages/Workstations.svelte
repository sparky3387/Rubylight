<script lang="ts">
  import { onDestroy, onMount, tick, untrack } from 'svelte';
  import Badge from '../components/Badge.svelte';
  import Banner from '../components/Banner.svelte';
  import Button from '../components/Button.svelte';
  import Dialog from '../components/Dialog.svelte';
  import LoadState from '../components/LoadState.svelte';
  import Skeleton from '../components/Skeleton.svelte';
  import BackgroundGames from '../components/workstations/BackgroundGames.svelte';
  import ActiveSessionPanel from '../components/workstations/ActiveSessionPanel.svelte';
  import AgentControlPanel from '../components/workstations/AgentControlPanel.svelte';
  import ActivityPanel from '../components/workstations/ActivityPanel.svelte';
  import DeviceGrantCard from '../components/workstations/DeviceGrantCard.svelte';
  import DisplaysAndPeripheralsPanel from '../components/workstations/DisplaysAndPeripheralsPanel.svelte';
  import IdlePolicyPanel from '../components/workstations/IdlePolicyPanel.svelte';
  import ProcessesPanel from '../components/workstations/ProcessesPanel.svelte';
  import ProfilePanel from '../components/workstations/ProfilePanel.svelte';
  import ReadinessPanel from '../components/workstations/ReadinessPanel.svelte';
  import SetupPanel from '../components/workstations/SetupPanel.svelte';
  import { api, ApiError } from '../lib/api';
  import { errorMessage } from '../lib/errors';
  import { confirm, failed, notify } from '../lib/feedback.svelte';
  import { marked } from '../lib/format';
  import { guardNavigation, link } from '../lib/router.svelte';
  import {
    DEFAULT_CUSTOM_PROFILE,
    DEFAULT_HOST_PORT_RESERVATIONS,
    DEFAULT_IDLE_POLICY,
    DEFAULT_PROFILE_CAPABILITIES,
    DEFAULT_WORKSTATION_CAPABILITIES,
    DEFAULT_WORKSTATION_PROVISIONING,
    GRANT_META,
    cloneProvisioning,
    customProfilesEqual,
    deviceDisplayName,
    diffGrants,
    grantAllowedForDevice,
    grantsEqual,
    hasAnyGrant,
    idlePoliciesEqual,
    isOptionalWorkstationCheck,
    isTransitionalSetupState,
    manualRepairGuidance,
    normalizeCustomProfile,
    normalizeGrant,
    normalizeIdlePolicy,
    provisioningEqual,
    requiresGrantConfirmation,
    transitionalPollDelayMs,
    type GrantDiff,
    type WorkstationAccess,
    type WorkstationActionReply,
    type WorkstationAgentState,
    type WorkstationCustomProfile,
    type WorkstationDevice,
    type WorkstationGrant,
    type WorkstationIdlePolicy,
    type WorkstationPeripheral,
    type WorkstationProcess,
    type WorkstationProfile,
    type WorkstationProvisioning,
    type WorkstationRepairAction,
    type WorkstationSessionMember,
    type WorkstationStatus,
  } from '../lib/workstations';

  let {
    initialStatus = null,
    initialAgent = null,
  }: {
    initialStatus?: WorkstationStatus | null;
    initialAgent?: WorkstationAgentState | null;
  } = $props();

  let loadedStatus = $state<WorkstationStatus | null>(null);
  const status = $derived(loadedStatus ?? initialStatus);
  let loadError = $state('');
  let refreshing = $state(false);
  let checkedAt = $state('');
  let conflict = $state('');

  let profileDraft = $state<WorkstationProfile>('balanced');
  let customProfileDraft = $state<WorkstationCustomProfile>({ ...DEFAULT_CUSTOM_PROFILE });
  let savingProfile = $state(false);

  let idlePolicyDraft = $state<WorkstationIdlePolicy>({ ...DEFAULT_IDLE_POLICY });
  let savingIdlePolicy = $state(false);

  let provisioningDraft = $state<WorkstationProvisioning>(cloneProvisioning());
  // H12: Capture the revision that provisioningDraft was based on; never advance while dirty.
  let draftBaseRevision = $state<number | undefined>(undefined);
  let savingSetup = $state(false);
  let setupError = $state('');
  let setupOpen = $state(true);
  let setupComposerDirty = $state(false);
  let setupPortDirty = $state(false);
  let setupResetSignal = $state(0);
  let pollTimer: ReturnType<typeof setTimeout> | undefined;
  let pollErrorCount = $state(0);
  let pollError = $state('');
  let pollTick = $state(0);
  let unmounted = false;
  let manualRefreshInFlight = 0;

  let deviceDrafts = $state<Record<string, WorkstationGrant>>({});
  let openDevices = $state<Record<string, boolean>>({});
  let savingDeviceId = $state<string | null>(null);
  let revokingAll = $state(false);

  let sessionBusyAction = $state('');
  let terminatingPid = $state<number | null>(null);
  let peripheralBusyKey = $state('');
  let repairing = $state(false);
  let liveAgent = $state<WorkstationAgentState | null | undefined>(undefined);
  let pendingRepair = $state<WorkstationRepairAction | null>(null);
  let repairNotice = $state<{
    message: string;
    requiresSignOut: boolean;
    requiresRestart: boolean;
  } | null>(null);

  let pendingGrant = $state<{
    device: WorkstationDevice;
    grant: WorkstationGrant;
    diff: GrantDiff;
  } | null>(null);
  let revokeDialogOpen = $state(false);

  let latestLoad = 0;

  const devices = $derived(status?.access.devices ?? []);
  const activeSession = $derived.by(() => {
    const session = status?.session;
    if (!session || session.phase === 'idle') return null;
    return liveAgent === undefined ? session : { ...session, agent: liveAgent };
  });
  const activeAgent = $derived.by(() => {
    const candidate = liveAgent === undefined
      ? status?.agent ?? status?.session?.agent ?? initialAgent
      : liveAgent;
    if (!candidate) return null;
    return candidate.active || candidate.paused || candidate.awaiting_approval || candidate.killed
      ? candidate
      : null;
  });
  const activeApproveRequestId = $derived(
    activeAgent?.awaiting_approval && typeof activeAgent.pending_request_id === 'string'
      ? activeAgent.pending_request_id.trim()
      : '',
  );
  const savedCustomProfile = $derived(normalizeCustomProfile(status?.access.custom_profile));
  const savedIdlePolicy = $derived(normalizeIdlePolicy(status?.access.idle_policy) ?? DEFAULT_IDLE_POLICY);
  const savedProvisioning = $derived(status?.provisioning ?? DEFAULT_WORKSTATION_PROVISIONING);
  const workstationCapabilities = $derived(status?.capabilities ?? DEFAULT_WORKSTATION_CAPABILITIES);
  const portReservations = $derived(status?.port_reservations ?? DEFAULT_HOST_PORT_RESERVATIONS);
  const profileCapabilities = $derived(status?.profile_capabilities ?? DEFAULT_PROFILE_CAPABILITIES);
  const pendingRepairGuidance = $derived(
    pendingRepair && pendingRepair.automated === false ? manualRepairGuidance(pendingRepair) : null,
  );
  // The list arrives after the router's initial hash lookup. A direct link
  // from Devices should land on this heading once the host answers.
  function showLinkedAccess(node: HTMLElement) {
    if (location.hash !== '#device-access') return;
    void tick().then(() => {
      if (!node.isConnected) return;
      node.focus({ preventScroll: true });
      node.scrollIntoView({ block: 'start' });
    });
  }
  const grantedDevices = $derived(devices.filter((device) => hasAnyGrant(device.grant)));
  const profileDirty = $derived(
    status !== null &&
      (profileDraft !== status.access.profile ||
        (profileDraft === 'custom' && !customProfilesEqual(customProfileDraft, savedCustomProfile))),
  );
  const idlePolicyDirty = $derived(
    status !== null &&
      (status.access.idle_policy !== undefined || status.enabled) &&
      !idlePoliciesEqual(idlePolicyDraft, savedIdlePolicy),
  );
  const anyDirtyDevice = $derived(
    devices.some((device) => {
      const draft = deviceDrafts[device.id];
      return draft !== undefined && !grantsEqual(device.grant, draft);
    }),
  );
  const provisioningDirty = $derived(
    status !== null && !provisioningEqual(savedProvisioning, provisioningDraft),
  );
  const hasUnsavedChanges = $derived(
    profileDirty ||
      idlePolicyDirty ||
      anyDirtyDevice ||
      provisioningDirty ||
      setupComposerDirty ||
      setupPortDirty,
  );
  const mutating = $derived(
    savingProfile ||
      savingIdlePolicy ||
      savingSetup ||
      savingDeviceId !== null ||
      revokingAll ||
      sessionBusyAction !== '' ||
      terminatingPid !== null ||
      peripheralBusyKey !== '' ||
      repairing,
  );
  const stale = $derived(conflict !== '' || loadError !== '');
  const actionsLocked = $derived(mutating || refreshing || stale);
  // Owners can manage saved grants even while Work is unavailable. Only
  // suggest new access when the host offers Work and all required checks pass
  // (optional pending capability checks like unsupported microphone don't block readiness).
  const suggestAccess = $derived(
    Boolean(
      status?.enabled &&
        !stale &&
        !status.access.emergency &&
        status.checks.length &&
        status.checks.every(
          (check) =>
            check.state === 'pass' ||
            (status?.setup_state !== undefined &&
              isOptionalWorkstationCheck(check, { capabilities: workstationCapabilities })),
        ),
    ),
  );

  const deviceSummary = $derived.by(() => {
    const count = devices.length;
    if (stale) return 'These are the last known permissions. Check again before editing.';
    if (!count) return suggestAccess
      ? 'Pair a device, then return to Workstations and choose Edit access. Pairing alone gives no Work access.'
      : 'No paired devices. Pairing alone gives no Work access.';
    if (!devices.some((device) => device.enabled)) return 'Enable a trusted device in Devices before granting it Work access.';
    if (!suggestAccess) return 'Saving permissions won’t enable Work or change game access.';
    if (!grantedDevices.length) return 'Choose Edit access to allow viewing or control. Game permissions are separate.';
    if (count === 1) return 'This device has saved Work access. Game permissions are separate.';
    return `${grantedDevices.length} of ${count} devices with saved Work access. Game permissions are separate.`;
  });

  function pruneDeviceMaps(nextDevices: WorkstationDevice[]) {
    const ids = new Set(nextDevices.map((device) => device.id));
    const nextDrafts: Record<string, WorkstationGrant> = {};
    for (const [id, grant] of Object.entries(deviceDrafts)) {
      if (ids.has(id)) nextDrafts[id] = grant;
    }
    deviceDrafts = nextDrafts;

    const nextOpen: Record<string, boolean> = {};
    for (const [id, isOpen] of Object.entries(openDevices)) {
      if (ids.has(id) && isOpen) nextOpen[id] = true;
    }
    openDevices = nextOpen;
  }

  function applyUpdatedAccess(
    updated: WorkstationAccess,
    options: { resetAllDrafts?: boolean; resetDeviceId?: string; syncProfile?: boolean; syncIdlePolicy?: boolean } = {},
  ) {
    if (!status) return;
    loadedStatus = { ...status, access: updated };
    if (options.syncProfile || !profileDirty) {
      profileDraft = updated.profile;
      customProfileDraft = normalizeCustomProfile(updated.custom_profile);
    }
    if (options.syncIdlePolicy || !idlePolicyDirty) {
      idlePolicyDraft = normalizeIdlePolicy(updated.idle_policy) ?? { ...DEFAULT_IDLE_POLICY };
    }
    if (options.resetAllDrafts) {
      deviceDrafts = {};
    } else if (options.resetDeviceId) {
      const nextDrafts = { ...deviceDrafts };
      delete nextDrafts[options.resetDeviceId];
      deviceDrafts = nextDrafts;
    }
    pruneDeviceMaps(updated.devices);
  }

  function applyStatusSnapshot(
    next: WorkstationStatus,
    options: { firstLoad?: boolean; discardDrafts?: boolean; syncProvisioning?: boolean } = {},
  ) {
    const discard = options.discardDrafts === true || options.firstLoad === true;
    const keepProfile = !discard && profileDirty;
    const keepIdlePolicy = !discard && idlePolicyDirty;
    const keepProvisioning =
      !discard && !options.syncProvisioning && (provisioningDirty || setupComposerDirty || setupPortDirty);

    loadedStatus = next;
    liveAgent = next.agent ?? next.session?.agent ?? null;
    if (!keepProfile) {
      profileDraft = next.access.profile;
      customProfileDraft = normalizeCustomProfile(next.access.custom_profile);
    }
    if (!keepIdlePolicy) {
      idlePolicyDraft = normalizeIdlePolicy(next.access.idle_policy) ?? { ...DEFAULT_IDLE_POLICY };
    }
    if (!keepProvisioning) {
      provisioningDraft = cloneProvisioning(next.provisioning);
      draftBaseRevision = next.provisioning_revision;
      if (discard || options.syncProvisioning) {
        setupResetSignal += 1;
      }
    }
    if (options.firstLoad) {
      // Keep Guided Setup open during initial setup; collapse cleanly once verified & ready or on minimal legacy status.
      setupOpen =
        next.provisioning !== undefined
          ? !(next.enabled && next.setup_state === 'ready')
          : false;
    }
    if (discard) {
      deviceDrafts = {};
      setupError = '';
    }
    pruneDeviceMaps(next.access.devices);
    checkedAt = new Date().toLocaleTimeString();
  }

  async function applyActionReply(
    reply: WorkstationActionReply,
    options: { syncProvisioning?: boolean } = {},
  ) {
    if (reply.status) {
      applyStatusSnapshot(reply.status, {
        syncProvisioning: options.syncProvisioning,
      });
      return;
    }
    if (reply.access) {
      applyUpdatedAccess(reply.access);
    }
    await load(false, { preserveDirty: true, syncProvisioning: options.syncProvisioning });
  }

  function revealConflict(node: HTMLElement) {
    node.focus({ preventScroll: true });
    node.scrollIntoView({ block: 'nearest' });
  }

  function saveFailed(operation: string, error: unknown) {
    pendingGrant = null;
    pendingRepair = null;
    revokeDialogOpen = false;
    if (error instanceof ApiError && error.status === 409) {
      conflict = errorMessage(error) || 'Workstation access settings changed in another session.';
    } else if (error instanceof ApiError && error.status >= 400 && error.status < 500 && error.status !== 408) {
      failed(operation, error, 'danger');
    } else {
      // The write may have committed before teardown failed or the reply was lost.
      conflict = 'The host could not confirm whether your changes were saved.';
    }
  }

  async function load(
    manual = false,
    options: { preserveDirty?: boolean; syncProvisioning?: boolean; background?: boolean } = {},
  ) {
    if (manual && !options.preserveDirty && hasUnsavedChanges && !conflict) {
      const ok = await confirm({
        title: 'Discard unsaved changes?',
        message: 'Refreshing loads the latest saved workstation settings from this PC and discards unsaved edits.',
        confirm: 'Discard and refresh',
      });
      if (!ok) return;
    }

    const firstLoad = status === null;
    if (options.background && (manualRefreshInFlight > 0 || mutating)) return;
    const requestId = ++latestLoad;
    const isManualRefresh = manual && !options.background;
    if (isManualRefresh) {
      manualRefreshInFlight += 1;
      refreshing = true;
      clearTimeout(pollTimer);
      pollTimer = undefined;
    }
    try {
      const next = await api.workstations.status();
      if (requestId !== latestLoad || unmounted || (options.background && mutating)) return;
      // An agent refresh must never advance a draft's base revision or dismiss
      // an access conflict. Only setup transitions need a full background reload.
      if (options.background && (stale || !isTransitionalSetupState(status?.setup_state))) {
        liveAgent = next.agent ?? next.session?.agent ?? null;
        pollErrorCount = 0;
        pollError = '';
        pollTick += 1;
        return;
      }
      applyStatusSnapshot(next, {
        firstLoad,
        discardDrafts: !options.preserveDirty && !options.background,
        syncProvisioning: options.syncProvisioning,
      });
      conflict = '';
      loadError = '';
      pollErrorCount = 0;
      pollError = '';
      checkedAt = new Date().toLocaleTimeString();
      if (options.background) pollTick += 1;
    } catch (error) {
      if (requestId === latestLoad && !unmounted) {
        if (options.background) {
          // Reschedule transient failures with bounded backoff.
          pollErrorCount += 1;
          pollError = errorMessage(error);
          pollTick += 1;
        } else {
          loadError = errorMessage(error);
        }
      }
    } finally {
      if (isManualRefresh) {
        manualRefreshInFlight = Math.max(0, manualRefreshInFlight - 1);
        if (manualRefreshInFlight === 0 && !unmounted) {
          refreshing = false;
        }
      }
    }
  }

  onMount(() => {
    const initialLoad = () => {
      if (document.hidden) return;
      document.removeEventListener('visibilitychange', initialLoad);
      void load(false);
    };
    if (document.hidden) document.addEventListener('visibilitychange', initialLoad);
    else initialLoad();
    return () => document.removeEventListener('visibilitychange', initialLoad);
  });

  onDestroy(() => {
    unmounted = true;
    clearTimeout(pollTimer);
    pollTimer = undefined;
  });

  // The same snapshot carries agent approvals and takeovers even when setup is idle.
  // Use one timer and preserve drafts. Never let a poll race a write or manual refresh.
  $effect(() => {
    void pollTick;
    if (unmounted || !status || refreshing || mutating) return;
    const transitioning = !stale && isTransitionalSetupState(status.setup_state);
    const delay = Math.max(transitioning ? 0 : 3000, transitionalPollDelayMs(pollErrorCount));
    let pending = false;
    const refresh = () => {
      clearTimeout(pollTimer);
      pollTimer = undefined;
      if (document.hidden || pending || unmounted || refreshing || mutating) return;
      pending = true;
      void marked(() => load(false, { preserveDirty: true, background: true })).finally(() => {
        pending = false;
      });
    };
    const onVisibility = () => {
      clearTimeout(pollTimer);
      pollTimer = undefined;
      if (!document.hidden) refresh();
    };
    if (!document.hidden) pollTimer = setTimeout(refresh, delay);
    document.addEventListener('visibilitychange', onVisibility);
    return () => {
      clearTimeout(pollTimer);
      pollTimer = undefined;
      document.removeEventListener('visibilitychange', onVisibility);
    };
  });

  $effect(() => {
    if (!hasUnsavedChanges) return;
    const warn = (event: BeforeUnloadEvent) => event.preventDefault();
    window.addEventListener('beforeunload', warn);
    const unguard = guardNavigation(() =>
      confirm({
        title: 'Discard unsaved workstation changes?',
        message: 'Leaving will discard your edits to Workstation setup, device access or resource preference.',
        confirm: 'Discard',
      }),
    );
    return () => {
      window.removeEventListener('beforeunload', warn);
      unguard();
    };
  });

  function draftFor(device: WorkstationDevice): WorkstationGrant {
    return deviceDrafts[device.id] ?? normalizeGrant(device.grant);
  }

  function setDeviceDraft(device: WorkstationDevice, next: WorkstationGrant) {
    const normalized = normalizeGrant(next);
    if (grantsEqual(device.grant, normalized)) {
      const copy = { ...deviceDrafts };
      delete copy[device.id];
      deviceDrafts = copy;
    } else {
      deviceDrafts = { ...deviceDrafts, [device.id]: normalized };
    }
  }

  function resetDeviceDraft(device: WorkstationDevice) {
    const copy = { ...deviceDrafts };
    delete copy[device.id];
    deviceDrafts = copy;
  }

  function toggleDeviceOpen(deviceId: string) {
    openDevices = { ...openDevices, [deviceId]: !openDevices[deviceId] };
  }

  async function saveProfile(nextProfile: WorkstationProfile, custom?: WorkstationCustomProfile) {
    if (!status || actionsLocked) return;
    savingProfile = true;
    try {
      const updated = await api.workstations.saveProfile(status.access.revision, nextProfile, custom);
      applyUpdatedAccess(updated, { syncProfile: true });
      notify('Saved workstation resource preference.', 'ok');
    } catch (error) {
      saveFailed('Saving resource preference failed', error);
    } finally {
      savingProfile = false;
    }
  }

  async function saveIdlePolicy(nextPolicy: WorkstationIdlePolicy) {
    if (!status || actionsLocked) return;
    savingIdlePolicy = true;
    try {
      const updated = await api.workstations.saveIdlePolicy(status.access.revision, nextPolicy);
      applyUpdatedAccess(updated, { syncIdlePolicy: true });
      notify('Saved workstation idle policy.', 'ok');
    } catch (error) {
      saveFailed('Saving idle policy failed', error);
    } finally {
      savingIdlePolicy = false;
    }
  }

  async function runSessionAction(
    actionKey: string,
    label: string,
    successMessage: string,
    run: (revision: number, generation: number) => Promise<WorkstationActionReply>,
  ) {
    if (!status || !activeSession || actionsLocked) return;
    sessionBusyAction = actionKey;
    try {
      const reply = await run(status.access.revision, activeSession.generation);
      await applyActionReply(reply);
      notify(successMessage, 'ok');
    } catch (error) {
      saveFailed(`${label} failed`, error);
    } finally {
      sessionBusyAction = '';
    }
  }

  async function handleDisconnectController() {
    await runSessionAction(
      'disconnect_controller',
      'Disconnecting controller',
      'Disconnected workstation controller. Running apps stay open.',
      (rev, gen) => api.workstations.disconnectController(rev, gen),
    );
  }

  async function handleRemoveViewer(viewer: WorkstationSessionMember) {
    await runSessionAction(
      `remove_viewer:${viewer.id}`,
      `Removing viewer ${viewer.name}`,
      `Removed viewer ${viewer.name}.`,
      (rev, gen) => api.workstations.removeViewer(rev, gen, viewer.id),
    );
  }

  async function handleRevokeViewer(viewer: WorkstationSessionMember) {
    await runSessionAction(
      `revoke_viewer:${viewer.id}`,
      `Revoking viewer ${viewer.name}`,
      `Disconnected and revoked viewing access for ${viewer.name}.`,
      (rev, gen) => api.workstations.revokeViewer(rev, gen, viewer.id, viewer.device_id),
    );
  }

  async function handleEmergencyDisconnect() {
    if (!status || actionsLocked) return;
    sessionBusyAction = 'emergency_disconnect';
    try {
      const reply = await api.workstations.emergencyDisconnect(status.access.revision);
      await applyActionReply(reply);
      notify('Disconnected everyone from Work. New attachments require local approval.', 'ok');
    } catch (error) {
      saveFailed('Emergency disconnect failed', error);
    } finally {
      sessionBusyAction = '';
    }
  }

  async function handleRestartSession() {
    await runSessionAction(
      'restart_session',
      'Restarting workstation',
      'Workstation session restart requested. This PC was not rebooted.',
      (rev, gen) => api.workstations.restartSession(rev, gen),
    );
  }

  const EMERGENCY_AGENT_ACTIONS = new Set<'pause_agent' | 'takeover_agent' | 'deny_agent'>([
    'takeover_agent',
    'pause_agent',
    'deny_agent',
  ]);

  let agentActionSeq = 0;

  async function postAgentAction(
    action: 'pause_agent' | 'takeover_agent' | 'approve_agent' | 'deny_agent' | 'reset_agent',
    busyKey: string,
    label: string,
    successMessage: string,
    requestId?: string,
  ): Promise<void> {
    const isEmergency = EMERGENCY_AGENT_ACTIONS.has(
      action as 'pause_agent' | 'takeover_agent' | 'deny_agent',
    );
    if (isEmergency) {
      if (sessionBusyAction === busyKey) return;
      if (action !== 'takeover_agent' && sessionBusyAction !== '') return;
    } else if (actionsLocked) {
      return;
    }
    const seq = ++agentActionSeq;
    sessionBusyAction = busyKey;
    try {
      const reply = await api.workstations.agentAction(action, requestId);
      if (unmounted || seq !== agentActionSeq) return;
      liveAgent = reply.agent;
      await load(false, { preserveDirty: true });
      if (unmounted || seq !== agentActionSeq) return;
      notify(successMessage, 'ok');
    } catch (error) {
      if (!unmounted && seq === agentActionSeq) saveFailed(`${label} failed`, error);
    } finally {
      if (!unmounted && seq === agentActionSeq && sessionBusyAction === busyKey) {
        sessionBusyAction = '';
      }
    }
  }

  async function handlePauseAgent() {
    await postAgentAction(
      'pause_agent',
      'pause_agent',
      'Pausing AI agent',
      'AI agent paused and held inputs released.',
    );
  }

  async function handleTakeOverAgent() {
    await postAgentAction(
      'takeover_agent',
      'take_over_agent',
      'Taking over from AI agent',
      'Emergency takeover engaged. Held inputs were released.',
    );
  }

  async function handleApproveAgent(boundRequestId: string) {
    const requestId = boundRequestId.trim();
    if (!requestId) {
      saveFailed(
        'Approving AI agent session failed',
        new Error('Approval request is no longer pending. Refresh and try again.'),
      );
      return;
    }
    if (!activeAgent?.awaiting_approval || activeAgent.pending_request_id?.trim() !== requestId) {
      saveFailed(
        'Approving AI agent session failed',
        new Error('Approval request changed before confirmation. Refresh and try again.'),
      );
      return;
    }
    await postAgentAction(
      'approve_agent',
      'approve_agent',
      'Approving AI agent session',
      'AI agent session approved.',
      requestId,
    );
  }

  async function handleDenyAgent() {
    await postAgentAction(
      'deny_agent',
      'deny_agent',
      'Denying AI agent session',
      'AI agent session denied and held inputs released.',
    );
  }

  async function handleResetAgent() {
    await postAgentAction(
      'reset_agent',
      'reset_agent',
      'Resetting AI agent stop',
      'AI agent emergency stop cleared.',
    );
  }

  async function handleEndSession() {
    await runSessionAction(
      'end_session',
      'Ending workstation',
      'Workstation session ended.',
      (rev, gen) => api.workstations.endSession(rev, gen),
    );
  }

  async function handleTerminateProcess(proc: WorkstationProcess) {
    if (!status || !activeSession || actionsLocked) return;
    terminatingPid = proc.pid;
    try {
      const reply = await api.workstations.terminateProcess(
        status.access.revision,
        activeSession.generation,
        proc.pid,
        proc.start_time_ms,
      );
      await applyActionReply(reply);
      notify(`Terminated ${proc.name} (PID ${proc.pid}).`, 'ok');
    } catch (error) {
      saveFailed(`Terminating ${proc.name} failed`, error);
    } finally {
      terminatingPid = null;
    }
  }

  async function handleDetachPeripheral(item: WorkstationPeripheral) {
    if (!status || !activeSession || actionsLocked) return;
    peripheralBusyKey = `detach:${item.id}`;
    try {
      const reply = await api.workstations.detachPeripheral(
        status.access.revision,
        activeSession.generation,
        item.kind,
        item.id,
      );
      await applyActionReply(reply);
      notify(`Detached ${item.label}.`, 'ok');
    } catch (error) {
      saveFailed(`Detaching ${item.label} failed`, error);
    } finally {
      peripheralBusyKey = '';
    }
  }

  async function handleRevokePeripheral(item: WorkstationPeripheral) {
    if (!status || !activeSession || actionsLocked) return;
    peripheralBusyKey = `revoke:${item.id}`;
    try {
      const reply = await api.workstations.revokePeripheral(
        status.access.revision,
        activeSession.generation,
        item.kind,
        item.device_id,
      );
      await applyActionReply(reply);
      notify(`Detached and revoked ${item.label}.`, 'ok');
    } catch (error) {
      saveFailed(`Revoking ${item.label} failed`, error);
    } finally {
      peripheralBusyKey = '';
    }
  }

  async function openAndScrollToSetup() {
    setupOpen = true;
    await tick();
    const el = document.getElementById('workstation-setup');
    el?.scrollIntoView({ behavior: 'smooth', block: 'start' });
  }

  async function saveSetup(nextProvisioning: WorkstationProvisioning, options?: { basedOnSaved?: boolean }) {
    if (!status || actionsLocked) return;
    savingSetup = true;
    setupError = '';
    try {
      // H12: Always submit draftBaseRevision (captured when the draft was cloned, never advanced
      // during background refreshes while dirty) so stale drafts trigger 409 Conflict cleanly.
      const expectedRevision = options?.basedOnSaved
        ? status.provisioning_revision
        : (draftBaseRevision ?? status.provisioning_revision);
      const reply = await api.workstations.saveSetup(nextProvisioning, expectedRevision);
      await applyActionReply(reply, { syncProvisioning: true });
      const nextState = reply.status?.setup_state ?? status?.setup_state;
      notify(
        reply.message ||
          (isTransitionalSetupState(nextState)
            ? 'Saved Workstation setup — verifying isolation on this PC…'
            : nextProvisioning.enabled
              ? 'Saved Workstation Mode setup.'
              : 'Saved Workstation setup changes.'),
        'ok',
      );
    } catch (error) {
      if (error instanceof ApiError && error.status === 400) {
        setupError = errorMessage(error);
      } else {
        saveFailed('Saving Workstation setup failed', error);
      }
    } finally {
      savingSetup = false;
    }
  }

  async function confirmRepair() {
    if (!status || !pendingRepair || actionsLocked) return;
    const action = pendingRepair;
    if (action.automated === false) {
      const guidance = manualRepairGuidance(action);
      pendingRepair = null;
      if (guidance.opensSetup) {
        await openAndScrollToSetup();
        return;
      }
      await load(true, { preserveDirty: true });
      return;
    }
    repairing = true;
    try {
      const reply = await api.workstations.runRepair(action.id);
      pendingRepair = null;
      await applyActionReply(reply);
      if (reply.requires_sign_out || reply.requires_restart) {
        repairNotice = {
          message:
            reply.message ||
            (reply.requires_sign_out
              ? 'Save open work, sign out of Windows, and sign back in to finish activating this change.'
              : 'Restart Windows before this change takes effect.'),
          requiresSignOut: Boolean(reply.requires_sign_out),
          requiresRestart: Boolean(reply.requires_restart),
        };
      }
      const nextState = reply.status?.setup_state ?? status?.setup_state;
      notify(
        reply.message ||
          (isTransitionalSetupState(nextState)
            ? `Repair "${action.label}" started — re-checking PC readiness…`
            : `Completed repair: ${action.label}.`),
        'ok',
      );
    } catch (error) {
      saveFailed(`Repair "${action.label}" failed`, error);
    } finally {
      repairing = false;
    }
  }

  function requestSaveGrant(device: WorkstationDevice, nextGrant: WorkstationGrant) {
    if (!status || actionsLocked) return;
    const normalized = normalizeGrant(nextGrant);
    if (!grantAllowedForDevice(device.enabled, device.grant, normalized)) return;
    const diff = diffGrants(device.grant, normalized);
    if (grantsEqual(device.grant, normalized)) return;
    if (requiresGrantConfirmation(diff)) {
      pendingGrant = { device, grant: normalized, diff };
      return;
    }
    void commitGrant(device, normalized);
  }

  async function commitGrant(device: WorkstationDevice, nextGrant: WorkstationGrant) {
    if (!status || actionsLocked) return;
    savingDeviceId = device.id;
    try {
      const updated = await api.workstations.saveGrant(status.access.revision, device.id, nextGrant);
      applyUpdatedAccess(updated, { resetDeviceId: device.id });
      pendingGrant = null;
      // Global notices can outlive a pairing, even after a refresh or navigation.
      notify('Saved workstation access.', 'ok');
    } catch (error) {
      saveFailed('Saving workstation access failed', error);
    } finally {
      savingDeviceId = null;
    }
  }

  async function confirmRevokeAll() {
    if (!status || actionsLocked) return;
    revokingAll = true;
    try {
      const updated = await api.workstations.revokeAll(status.access.revision);
      applyUpdatedAccess(updated, { resetAllDrafts: true });
      revokeDialogOpen = false;
      notify('Revoked workstation access for all devices.', 'ok');
    } catch (error) {
      saveFailed('Revoking workstation access failed', error);
    } finally {
      revokingAll = false;
    }
  }
</script>

<div class="page">
  <header class="heading">
    <h1>Workstations</h1>
    {#if status && !stale}
      <div class="refresh">
        <span role="status">{refreshing ? 'Checking…' : `Checked ${checkedAt}`}</span>
        <Button variant="secondary" icon="refresh" disabled={mutating} busy={refreshing} onclick={() => void load(true)}>
          Refresh
        </Button>
      </div>
    {/if}
  </header>

  {#if conflict}
    <div class="conflict" tabindex="-1" use:revealConflict>
      <Banner tone="danger" live title="Review saved Work access">
        {conflict} Refresh to discard your edits and check the saved permissions before trying again.
        {#if loadError}<p>Refresh failed. {loadError}</p>{/if}
        {#snippet actions()}
          <Button size="sm" variant="primary" busy={refreshing} onclick={() => void load(true)}>
            Refresh latest settings
          </Button>
        {/snippet}
      </Banner>
    </div>
  {/if}

  {#if status === null}
    {#if loadError}
      <LoadState error={loadError} what="workstation setup" onretry={() => load(false)} />
      <a class="home" href="/" use:link>Back to Home</a>
    {:else}
      <div class="loading-stack">
        <p class="muted">Check this PC and prepare device access for a separate Windows desktop.</p>
        <Skeleton shape="block" height="148px" label="Loading workstation setup" />
        <Skeleton shape="block" height="164px" />
        <Skeleton shape="block" height="200px" />
      </div>
    {/if}
  {:else}
    {#if loadError && !conflict}
      <LoadState error={loadError} what="workstation setup" stale onretry={() => load(true)} />
    {/if}

    {#if pollError && !stale}
      <Banner
        tone="warn"
        live
        title={isTransitionalSetupState(status.setup_state) ? 'Could not refresh Workstation status' : 'Could not refresh AI agent status'}
      >
        {pollError.replace(/\.+$/, '')}. Retrying automatically…
        {#snippet actions()}
          <Button
            size="sm"
            variant="secondary"
            icon="refresh"
            disabled={mutating}
            busy={refreshing}
            onclick={() => {
              pollErrorCount = 0;
              pollError = '';
              void load(true, { preserveDirty: true });
            }}
          >
            Re-check PC
          </Button>
        {/snippet}
      </Banner>
    {/if}

    {#if repairNotice && !stale}
      <Banner
        tone="warn"
        live
        title={repairNotice.requiresSignOut
          ? 'Sign out and back in to finish'
          : 'Windows restart required'}
        ondismiss={() => (repairNotice = null)}
      >
        {repairNotice.message}
      </Banner>
    {/if}

    {#if activeAgent && (!activeSession || stale)}
      {#key activeApproveRequestId}
        {@const boundRequestId = untrack(() => activeApproveRequestId)}
        <AgentControlPanel
          agent={activeAgent}
          disabled={actionsLocked}
          allowEmergency={true}
          busyAction={sessionBusyAction}
          onpauseagent={handlePauseAgent}
          ontakeoveragent={handleTakeOverAgent}
          onapproveagent={boundRequestId ? () => handleApproveAgent(boundRequestId) : undefined}
          ondenyagent={handleDenyAgent}
          onresetagent={handleResetAgent}
        />
      {/key}
    {/if}

    <ReadinessPanel
      enabled={status.enabled}
      checks={status.checks}
      capabilities={workstationCapabilities}
      setupState={status.setup_state}
      setupMessage={status.setup_message}
      {stale}
      repair={status.repair ?? null}
      {repairing}
      disabled={actionsLocked}
      onrepair={(action) => (pendingRepair = action)}
      onopensetup={() => void openAndScrollToSetup()}
    />

    {#if status.access.emergency && !stale}
      <Banner tone="warn" title={status.access.emergency === 'disconnecting' ? 'Disconnecting everyone from Work' : 'Work disconnected at this PC'}>
        All new connections need approval at this PC until Rubylight restarts. Saved permissions still apply after restart.
      </Banner>
    {/if}

    {#if activeSession && !stale}
      <ActiveSessionPanel
        session={activeSession}
        agentOverride={activeAgent}
        disabled={actionsLocked}
        busyAction={sessionBusyAction}
        ondisconnectcontroller={handleDisconnectController}
        onremoveviewer={handleRemoveViewer}
        onrevokeviewer={handleRevokeViewer}
        onemergencydisconnect={handleEmergencyDisconnect}
        onrestart={handleRestartSession}
        onend={handleEndSession}
        onpauseagent={handlePauseAgent}
        ontakeoveragent={handleTakeOverAgent}
        onapproveagent={handleApproveAgent}
        ondenyagent={handleDenyAgent}
        onresetagent={handleResetAgent}
      />
    {/if}

    <SetupPanel
      saved={savedProvisioning}
      bind:draft={provisioningDraft}
      checks={status.checks}
      capabilities={workstationCapabilities}
      {portReservations}
      setupState={status.setup_state}
      setupMessage={status.setup_message}
      repair={status.repair ?? null}
      activeSessionRunning={Boolean(activeSession)}
      endingSession={sessionBusyAction === 'end_session'}
      bind:open={setupOpen}
      bind:composerDirty={setupComposerDirty}
      bind:portDirty={setupPortDirty}
      resetSignal={setupResetSignal}
      saving={savingSetup}
      {repairing}
      {refreshing}
      disabled={actionsLocked}
      {stale}
      serverError={setupError}
      onrefresh={() => void load(true, { preserveDirty: true })}
      onrepair={(action) => (pendingRepair = action)}
      onendsession={handleEndSession}
      onsave={saveSetup}
      onreset={() => {
        provisioningDraft = cloneProvisioning(savedProvisioning);
        draftBaseRevision = status?.provisioning_revision;
        setupError = '';
        setupResetSignal += 1;
      }}
    />

    <div class="preferences">
      <section id="device-access" aria-labelledby="access-title" tabindex="-1" use:showLinkedAccess>
        <div class="heading">
          <h2 id="access-title">Device access</h2>
          {#if grantedDevices.length > 0}
            <Button
              size="sm"
              variant="danger"
              disabled={actionsLocked}
              busy={revokingAll}
              onclick={() => (revokeDialogOpen = true)}
            >
              Revoke all access
            </Button>
          {/if}
        </div>
        <p class="summary">{deviceSummary}</p>
        {#if devices.length === 0}
          <Button href="/devices?pair=qr" variant={suggestAccess ? 'primary' : 'secondary'} icon="link">Pair a device</Button>
        {:else}
          <ul class="device-list">
            {#each devices as device (device.id)}
              <DeviceGrantCard
                {device}
                primary={suggestAccess && devices.length === 1 && grantedDevices.length === 0}
                temporaryApproval={Boolean(status.access.emergency)}
                draft={draftFor(device)}
                open={Boolean(openDevices[device.id])}
                saving={savingDeviceId === device.id}
                disabled={actionsLocked && savingDeviceId !== device.id}
                ontoggleopen={() => toggleDeviceOpen(device.id)}
                ondraftchange={(next) => setDeviceDraft(device, next)}
                onreset={() => resetDeviceDraft(device)}
                onsave={(next) => requestSaveGrant(device, next)}
              />
            {/each}
          </ul>
        {/if}
      </section>

      <div class="options">
        {#if !stale}
          <BackgroundGames mode={status.background_mode} enabled={status.enabled} />
        {/if}
        <ProfilePanel
          saved={status.access.profile}
          bind:draft={profileDraft}
          savedCustom={savedCustomProfile}
          bind:customDraft={customProfileDraft}
          capabilities={profileCapabilities}
          enabled={status.enabled}
          saving={savingProfile}
          disabled={actionsLocked}
          onsave={saveProfile}
          onreset={() => {
            profileDraft = status?.access.profile ?? 'balanced';
            customProfileDraft = normalizeCustomProfile(status?.access.custom_profile);
          }}
        />
        {#if status.access.idle_policy !== undefined || status.enabled}
          <IdlePolicyPanel
            saved={savedIdlePolicy}
            bind:draft={idlePolicyDraft}
            saving={savingIdlePolicy}
            disabled={actionsLocked}
            onsave={saveIdlePolicy}
            onreset={() => {
              idlePolicyDraft = normalizeIdlePolicy(status?.access.idle_policy) ?? { ...DEFAULT_IDLE_POLICY };
            }}
          />
        {/if}
        {#if status.displays !== undefined || status.peripherals !== undefined || activeSession}
          <DisplaysAndPeripheralsPanel
            displays={status.displays ?? []}
            peripherals={status.peripherals ?? []}
            generation={activeSession?.generation ?? null}
            disabled={actionsLocked}
            busyKey={peripheralBusyKey}
            ondetach={handleDetachPeripheral}
            onrevoke={handleRevokePeripheral}
          />
        {/if}
        {#if status.processes !== undefined || activeSession}
          <ProcessesPanel
            processes={status.processes ?? []}
            generation={activeSession?.generation ?? null}
            disabled={actionsLocked}
            {terminatingPid}
            onterminate={handleTerminateProcess}
          />
        {/if}
        {#if status.access.activity !== undefined}
          <ActivityPanel activity={status.access.activity} />
        {/if}
      </div>
    </div>
  {/if}
</div>

<Dialog
  open={pendingGrant !== null}
  title={pendingGrant ? `Confirm sensitive access for ${deviceDisplayName(pendingGrant.device.name)}?` : ''}
  description="Workstation sessions run under your signed-in Windows account. Review the access this device will have."
  dismissible={savingDeviceId === null}
  onclose={() => {
    if (savingDeviceId === null) pendingGrant = null;
  }}
>
  {#if pendingGrant}
    <div class="confirm-body">
      <ul class="sensitive-list">
        {#if pendingGrant.diff.approval === 'unattended'}
          <li>
            <div class="sensitive-title"><strong>Connect without local approval</strong></div>
            <p class="sensitive-reason">{status?.access.emergency ? 'After Rubylight restarts, anyone using this device can connect to Work when it’s available, even while you’re away.' : 'When Work is available, anyone using this device can connect while you’re away from the PC.'}</p>
          </li>
        {/if}
        {#each pendingGrant.diff.sensitiveAdded as key (key)}
          {@const meta = GRANT_META[key]}
          <li>
            <div class="sensitive-title">
              <strong>{meta.label}</strong>
              {#if meta.sensitive === 'internet'}
                <Badge tone="warn">Internet</Badge>
              {:else}
                <Badge tone="warn">Sensitive</Badge>
              {/if}
            </div>
            {#if meta.confirmReason}
              <p class="sensitive-reason">{meta.confirmReason}</p>
            {/if}
          </li>
        {/each}
      </ul>

      {#if pendingGrant.diff.removed.length > 0}
        <p class="confirm-note">
          This save will also revoke {pendingGrant.diff.removed.map((key) => GRANT_META[key].label).join(', ')}.
        </p>
      {/if}
    </div>
  {/if}

  {#snippet actions()}
    <Button variant="secondary" disabled={savingDeviceId !== null} onclick={() => (pendingGrant = null)}>
      Cancel
    </Button>
    <Button
      variant="primary"
      busy={savingDeviceId !== null}
      onclick={() => {
        if (pendingGrant) void commitGrant(pendingGrant.device, pendingGrant.grant);
      }}
    >
      Confirm and save
    </Button>
  {/snippet}
</Dialog>

<Dialog
  bind:open={revokeDialogOpen}
  title="Revoke all workstation access?"
  description="This clears every saved workstation grant across all devices. Paired devices stay paired for normal streaming."
  dismissible={!revokingAll}
>
  <div class="confirm-body">
    {#if grantedDevices.length > 0}
      <p class="confirm-note">
        Access will be removed from {grantedDevices.length} {grantedDevices.length === 1 ? 'device' : 'devices'}:
      </p>
      <ul class="revoke-names">
        {#each grantedDevices as device (device.id)}
          <li>{deviceDisplayName(device.name)}</li>
        {/each}
      </ul>
    {/if}
  </div>

  {#snippet actions()}
    <Button variant="secondary" disabled={revokingAll} onclick={() => (revokeDialogOpen = false)}>
      Cancel
    </Button>
    <Button variant="danger" busy={revokingAll} onclick={confirmRevokeAll}>
      Revoke all access
    </Button>
  {/snippet}
</Dialog>

<Dialog
  open={pendingRepair !== null}
  title={pendingRepair
    ? pendingRepair.automated === false
      ? `Manual step: ${pendingRepair.label}`
      : `Apply repair: ${pendingRepair.label}?`
    : ''}
  description={pendingRepair?.summary || 'Rubylight will only restore changes it owns and verify the result.'}
  dismissible={!repairing}
  onclose={() => {
    if (!repairing) pendingRepair = null;
  }}
>
  {#if pendingRepair}
    <div class="confirm-body">
      {#if pendingRepair.requires_elevation || pendingRepair.requires_sign_out || pendingRepair.requires_restart}
        <div class="repair-impact-badges">
          {#if pendingRepair.requires_elevation}
            <Badge tone="warn">Administrator confirmation</Badge>
          {/if}
          {#if pendingRepair.requires_sign_out}
            <Badge tone="warn">Windows sign-out required</Badge>
          {/if}
          {#if pendingRepair.requires_restart}
            <Badge tone="warn">Windows restart required</Badge>
          {/if}
        </div>
      {/if}
      {#if pendingRepair.requires_elevation}
        <p class="confirm-note">Windows may show an administrator confirmation prompt before applying this change.</p>
      {/if}
      {#if pendingRepair.requires_sign_out}
        <p class="confirm-note">After applying, save open work on this PC, sign out of Windows, and sign back in so child sessions activate.</p>
      {/if}
      {#if pendingRepair.requires_restart}
        <p class="confirm-note">A Windows restart is required after applying this change before it takes effect.</p>
      {/if}
      {#if pendingRepairGuidance}
        <p class="confirm-note">{pendingRepairGuidance.note}</p>
      {/if}
    </div>
  {/if}
  {#snippet actions()}
    <Button variant="secondary" disabled={repairing} onclick={() => (pendingRepair = null)}>
      Cancel
    </Button>
    <Button variant="primary" busy={repairing} onclick={confirmRepair}>
      {pendingRepairGuidance ? pendingRepairGuidance.actionLabel : 'Apply repair'}
    </Button>
  {/snippet}
</Dialog>

<style>
  .page {
    display: grid;
    gap: var(--space-4);
    min-width: 0;
    width: 100%;
    container-type: inline-size;
    --inset: var(--space-5);
  }
  .conflict { scroll-margin-block: var(--bar-height); }
  .heading {
    display: flex;
    align-items: center;
    justify-content: space-between;
    flex-wrap: wrap;
    gap: var(--space-2);
  }
  .refresh {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: var(--space-1) var(--space-3);
    color: var(--muted);
    font-variant-numeric: tabular-nums;
    font-size: var(--text-xs);
  }
  .home {
    display: inline-flex;
    align-items: center;
    justify-self: start;
    color: var(--accent-text);
    min-height: var(--control-height);
  }
  .preferences {
    display: grid;
    gap: var(--space-4);
    min-width: 0;
  }
  #device-access {
    padding: var(--inset);
    border-radius: var(--radius-lg);
    border: 1px solid var(--line);
    background: var(--panel);
    box-shadow: var(--edge), var(--shadow);
    scroll-margin-block-start: calc(var(--bar-height) + var(--space-3));
  }
  #device-access:has(.device-list) { padding-bottom: 0; }
  #access-title { font-size: var(--text-md); }
  .summary {
    max-width: 70ch;
    margin-block: var(--space-2) var(--space-4);
    color: var(--ink-2);
  }
  .options {
    min-width: 0;
    padding-inline: var(--inset);
    border-radius: var(--radius-lg);
    border: 1px solid var(--line);
    background: var(--panel);
    box-shadow: var(--edge), var(--shadow);
  }
  .options > :global(:first-child) {
    border-top: 0;
  }
  @container (max-width: 560px) {
    h1 { font-size: min(var(--text-xl), 14cqw); }
    .refresh { flex-direction: column-reverse; align-items: end; }
    .heading :global(.button) { padding-inline: var(--space-3); }
  }
  @media (max-width: 600px) {
    .page { --inset: var(--space-4); }
  }
  .loading-stack {
    display: grid;
    gap: var(--space-4);
  }
  .device-list {
    list-style: none;
    margin: 0;
    padding: 0;
    border-top: 1px solid var(--line);
  }
  .confirm-body {
    display: grid;
    gap: var(--space-3);
  }
  .sensitive-list {
    list-style: none;
    margin: 0;
    padding: 0;
    display: grid;
    gap: var(--space-2);
  }
  .sensitive-list li {
    display: grid;
    gap: var(--space-1);
    padding: var(--space-3);
    border: 1px solid var(--warn-line);
    border-radius: var(--radius);
    background: var(--warn-soft);
  }
  .sensitive-title {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-2);
    font-size: var(--text-sm);
    color: var(--ink);
  }
  .sensitive-reason {
    font-size: var(--text-xs);
    line-height: var(--leading-snug);
    color: var(--ink-2);
  }
  .confirm-note {
    font-size: var(--text-sm);
    line-height: var(--leading-snug);
    color: var(--ink-2);
  }
  .repair-impact-badges {
    display: flex;
    flex-wrap: wrap;
    gap: var(--space-1-5);
  }
  .revoke-names {
    margin: 0;
    padding-inline-start: var(--space-5);
    display: grid;
    gap: var(--space-1);
    font-size: var(--text-sm);
    color: var(--ink);
  }
</style>
