<script lang="ts">
  import { api, type App } from '../../lib/api';
  import { errorMessage } from '../../lib/errors';
  import { settingLink } from '../../lib/quick-switch';
  import { link } from '../../lib/router.svelte';
  import Badge from '../Badge.svelte';
  import Banner from '../Banner.svelte';
  import Button from '../Button.svelte';
  import Dialog from '../Dialog.svelte';
  import Icon from '../Icon.svelte';
  import PathPicker from '../PathPicker.svelte';
  import StatusPill from '../StatusPill.svelte';
  import Toggle from '../Toggle.svelte';
  import {
    DEFAULT_HOST_PORT_RESERVATIONS,
    DEFAULT_WORKSTATION_CAPABILITIES,
    DEFAULT_WORK_PORT,
    MAX_WORKSTATION_APPLICATIONS,
    MAX_WORKSTATION_SHARED_FOLDERS,
    allocateProvisioningId,
    checkStateLabel,
    checkStatePill,
    cloneProvisioning,
    extractLibraryExecutable,
    formatHostPortConflict,
    formatReservedPortsHint,
    inferExeDisplayName,
    inferFolderDisplayName,
    isHostReservedPort,
    observeProvisioningIds,
    parseServerSetupErrors,
    parseStrictPort,
    provisioningEqual,
    setupStateLabel,
    setupStatePill,
    summarizeChecks,
    toAsciiLowerCase,
    validateProvisioning,
    validateWindowsDrivePath,
    type HostPortReservations,
    type WorkstationApprovedApp,
    type WorkstationCapabilities,
    type WorkstationCheck,
    type WorkstationProvisioning,
    type WorkstationRepairAction,
    type WorkstationSetupState,
    type WorkstationSharedFolder,
  } from '../../lib/workstations';

  let {
    saved,
    draft = $bindable(),
    checks,
    capabilities = DEFAULT_WORKSTATION_CAPABILITIES,
    portReservations = DEFAULT_HOST_PORT_RESERVATIONS,
    setupState,
    setupMessage,
    repair = null,
    activeSessionRunning = false,
    endingSession = false,
    open = $bindable(true),
    composerDirty = $bindable(false),
    portDirty = $bindable(false),
    resetSignal = 0,
    saving = false,
    repairing = false,
    refreshing = false,
    disabled = false,
    stale = false,
    serverError = '',
    onrefresh,
    onrepair,
    onendsession,
    onsave,
    onreset,
  }: {
    saved: WorkstationProvisioning;
    draft: WorkstationProvisioning;
    checks: WorkstationCheck[];
    capabilities?: WorkstationCapabilities;
    portReservations?: HostPortReservations;
    setupState?: WorkstationSetupState;
    setupMessage?: string;
    repair?: WorkstationRepairAction | null;
    activeSessionRunning?: boolean;
    endingSession?: boolean;
    open?: boolean;
    composerDirty?: boolean;
    portDirty?: boolean;
    resetSignal?: number;
    saving?: boolean;
    repairing?: boolean;
    refreshing?: boolean;
    disabled?: boolean;
    stale?: boolean;
    serverError?: string;
    onrefresh?: () => Promise<void> | void;
    onrepair?: (action: WorkstationRepairAction) => void;
    onendsession?: () => Promise<void> | void;
    onsave: (next: WorkstationProvisioning, options?: { basedOnSaved?: boolean }) => Promise<void> | void;
    onreset: () => void;
  } = $props();

  const uid = $props.id();

  let newAppName = $state('');
  let newAppPath = $state('');
  let newAppError = $state('');

  let newFolderName = $state('');
  let newFolderPath = $state('');
  let newFolderReadOnly = $state(true);
  let newFolderError = $state('');

  let portText = $state('');
  let syncedPortValue = $state<number | null>(null);
  let lastResetSignal = 0;

  let libraryOpen = $state(false);
  let libraryLoading = $state(false);
  let libraryError = $state('');
  let libraryApps = $state<App[] | null>(null);

  let turnOffDialogOpen = $state(false);

  function clearComposers() {
    newAppName = '';
    newAppPath = '';
    newAppError = '';
    newFolderName = '';
    newFolderPath = '';
    newFolderReadOnly = true;
    newFolderError = '';
  }

  // H12: Observe all seen app/folder IDs into the module-level high-water map so
  // remounting SetupPanel never reuses removed IDs.
  $effect(() => {
    observeProvisioningIds('applications', [...saved.applications, ...draft.applications]);
    observeProvisioningIds('shared_folders', [...saved.shared_folders, ...draft.shared_folders]);
  });

  $effect(() => {
    if (draft.port !== syncedPortValue) {
      syncedPortValue = draft.port;
      portText = String(draft.port);
    }
  });

  $effect(() => {
    if (resetSignal !== lastResetSignal) {
      lastResetSignal = resetSignal;
      clearComposers();
      syncedPortValue = draft.port;
      portText = String(draft.port);
    }
  });

  const hasUnsafeIds = $derived(
    saved.has_unsafe_ids === true ||
      draft.has_unsafe_ids === true ||
      draft.applications.some((app) => Boolean(app.unsafe_id)) ||
      draft.shared_folders.some((folder) => Boolean(folder.unsafe_id)),
  );
  const hasComposerDraft = $derived(
    Boolean(newAppName.trim() || newAppPath.trim() || newFolderName.trim() || newFolderPath.trim()),
  );
  // M3: Any divergence of raw portText from saved.port (including invalid strings like "abc" or "99999")
  // marks the form dirty AND propagates to Workstations.svelte's navigation/beforeunload guard.
  const portTextDirty = $derived(syncedPortValue !== null && portText.trim() !== String(saved.port));
  $effect(() => {
    composerDirty = hasComposerDraft;
  });
  $effect(() => {
    portDirty = portTextDirty;
  });

  const locked = $derived(saving || disabled || stale || hasUnsafeIds);
  const dirty = $derived(!provisioningEqual(saved, draft) || portTextDirty);
  const hasAnyEdits = $derived(dirty || hasComposerDraft);
  const checkSummary = $derived(summarizeChecks(checks));
  const orderedChecks = $derived([
    ...checks.filter((check) => check.state === 'blocked'),
    ...checks.filter((check) => check.state === 'unknown'),
    ...checks.filter((check) => check.state === 'pending'),
    ...checks.filter((check) => check.state === 'pass'),
  ]);

  const effectiveSetupState = $derived<WorkstationSetupState>(
    setupState ??
      (saved.enabled
        ? checkSummary.blocked > 0
          ? 'blocked'
          : 'ready'
        : checkSummary.blocked > 0
          ? 'blocked'
          : 'unconfigured'),
  );

  const effectivePortText = $derived(syncedPortValue === null ? String(draft.port) : portText);
  const enableValidation = $derived(
    validateProvisioning(draft, {
      desktopPresentationVerified: capabilities.desktop_presentation,
      microphoneSupported: capabilities.microphone,
      portReservations,
      portText: effectivePortText,
      targetEnabled: true,
    }),
  );
  const draftValidation = $derived(
    validateProvisioning(draft, {
      desktopPresentationVerified: capabilities.desktop_presentation,
      microphoneSupported: capabilities.microphone,
      portReservations,
      portText: effectivePortText,
      targetEnabled: false,
    }),
  );
  const serverFieldErrors = $derived(serverError ? parseServerSetupErrors(serverError, draft) : {});

  const portError = $derived(
    (saved.enabled || draft.enabled || portTextDirty ? enableValidation.port : draftValidation.port) ??
      serverFieldErrors.port ??
      '',
  );
  const microphoneError = $derived(enableValidation.microphone ?? '');
  const policySizeError = $derived(enableValidation.policySize ?? '');
  const unsafeIdsError = $derived(enableValidation.unsafeIds ?? '');
  const presentationError = $derived(enableValidation.presentation ?? serverFieldErrors.presentation ?? '');
  const applicationsBanner = $derived(
    (saved.enabled || dirty ? enableValidation.applicationsBanner : undefined) ??
      serverFieldErrors.applicationsBanner ??
      '',
  );
  const sharedFoldersBanner = $derived(
    enableValidation.sharedFoldersBanner ?? serverFieldErrors.sharedFoldersBanner ?? '',
  );

  const canRetryBlockedVerification = $derived(
    saved.enabled && !dirty && setupState === 'blocked',
  );
  const canEnableOrSave = $derived(
    !locked &&
      enableValidation.valid &&
      (saved.enabled ? dirty || setupState === 'blocked' : true),
  );
  const canSaveDraft = $derived(!locked && !saved.enabled && dirty && draftValidation.valid);

  const configuredPaths = $derived(
    new Set(draft.applications.map((app) => app.path.trim().toLowerCase())),
  );

  const importableLibraryApps = $derived.by(() => {
    if (!libraryApps) return [];
    const entries: { uuid: string; name: string; path: string; added: boolean }[] = [];
    for (const app of libraryApps) {
      const exe = extractLibraryExecutable(app.cmd);
      if (!exe) continue;
      entries.push({
        uuid: app.uuid ?? `${entries.length}-${exe}`,
        name: app.name?.trim() || inferExeDisplayName(exe),
        path: exe,
        added: configuredPaths.has(exe.toLowerCase()),
      });
    }
    return entries;
  });

  const setupStatusBanner = $derived.by(() => {
    if (setupState === 'checking') {
      return {
        tone: 'info' as const,
        title: 'Checking isolation…',
        body:
          setupMessage ||
          'Rubylight is verifying session, display, input, audio and clipboard isolation before opening the listener.',
      };
    }
    if (setupState === 'starting') {
      return {
        tone: 'info' as const,
        title: 'Starting Workstation Mode…',
        body:
          setupMessage ||
          'Rubylight is starting the Workstation listener and confirming readiness.',
      };
    }
    if (setupState === 'repairing') {
      return {
        tone: 'info' as const,
        title: 'Applying repair…',
        body:
          setupMessage ||
          'Rubylight is applying the repair and re-checking Workstation readiness.',
      };
    }
    if (setupState === 'needs_sign_out') {
      return {
        tone: 'warn' as const,
        title: 'Sign out and back in to activate child sessions',
        body:
          setupMessage ||
          'Windows child sessions are now enabled. Save open work on this PC, sign out of Windows, and sign back in.',
      };
    }
    if (setupState === 'needs_restart') {
      return {
        tone: 'warn' as const,
        title: 'Windows restart required',
        body:
          setupMessage ||
          'Restart this PC to finish applying the Workstation Mode changes, then return here to verify.',
      };
    }
    if (setupState === 'blocked') {
      return {
        tone: 'danger' as const,
        title: 'Blocked — see PC checks above',
        body:
          setupMessage ||
          'Resolve the blocked PC checks in Step 1 before remote devices can connect to Workstation Mode.',
      };
    }
    if (setupState === 'ready') {
      return {
        tone: 'ok' as const,
        title: 'Workstation Mode is ready',
        body:
          setupMessage ||
          'Approved applications, shared folders and listener settings are saved and verified.',
      };
    }
    return null;
  });

  const summaryLine = $derived(
    [
      `${draft.applications.length} ${draft.applications.length === 1 ? 'app' : 'apps'}`,
      `${draft.shared_folders.length} shared ${draft.shared_folders.length === 1 ? 'folder' : 'folders'}`,
      draft.port === 0 ? 'Port 0 (disabled)' : `Port ${draft.port}`,
      draft.playback ? 'Playback on' : 'Playback off',
      ...(capabilities.microphone || draft.microphone ? [draft.microphone ? 'Mic on' : 'Mic off'] : []),
    ].join(' · '),
  );

  function repairImpactTags(action: WorkstationRepairAction): string[] {
    const tags: string[] = [];
    if (action.requires_elevation) tags.push('Admin prompt');
    if (action.requires_sign_out) tags.push('Sign-out required');
    if (action.requires_restart) tags.push('Windows restart');
    if (action.automated === false) tags.push('Manual step');
    return tags;
  }

  function appErrorFor(id: number): { name?: string; path?: string } {
    return {
      name: enableValidation.applicationErrors[id]?.name ?? serverFieldErrors.applicationErrors?.[id]?.name,
      path: enableValidation.applicationErrors[id]?.path ?? serverFieldErrors.applicationErrors?.[id]?.path,
    };
  }

  function folderErrorFor(id: number): { name?: string; path?: string } {
    return {
      name: enableValidation.sharedFolderErrors[id]?.name ?? serverFieldErrors.sharedFolderErrors?.[id]?.name,
      path: enableValidation.sharedFolderErrors[id]?.path ?? serverFieldErrors.sharedFolderErrors?.[id]?.path,
    };
  }

  function handleAddApp() {
    if (locked) return;
    newAppError = '';
    if (draft.applications.length >= MAX_WORKSTATION_APPLICATIONS) {
      newAppError = `At most ${MAX_WORKSTATION_APPLICATIONS} approved applications are allowed.`;
      return;
    }
    const path = newAppPath.trim();
    const check = validateWindowsDrivePath(path, true);
    if (!check.ok) {
      newAppError = check.reason;
      return;
    }
    if (configuredPaths.has(path.toLowerCase())) {
      newAppError = 'That executable is already in your approved applications list.';
      return;
    }
    const name = newAppName.trim() || inferExeDisplayName(path);
    const nextId = allocateProvisioningId('applications', draft.applications);
    const nextApp: WorkstationApprovedApp = {
      id: nextId,
      name,
      path,
    };
    draft = { ...draft, applications: [...draft.applications, nextApp] };
    newAppName = '';
    newAppPath = '';
  }

  function updateApp(id: number, patch: Partial<WorkstationApprovedApp>) {
    draft = {
      ...draft,
      applications: draft.applications.map((app) => (app.id === id ? { ...app, ...patch } : app)),
    };
  }

  function moveApp(index: number, delta: -1 | 1) {
    const target = index + delta;
    if (target < 0 || target >= draft.applications.length) return;
    const copy = [...draft.applications];
    const [moved] = copy.splice(index, 1);
    if (!moved) return;
    copy.splice(target, 0, moved);
    draft = { ...draft, applications: copy };
  }

  function removeApp(id: number) {
    draft = { ...draft, applications: draft.applications.filter((app) => app.id !== id) };
  }

  async function toggleLibraryImport() {
    libraryOpen = !libraryOpen;
    if (!libraryOpen || libraryApps !== null || libraryLoading) return;
    await loadLibraryApps();
  }

  async function loadLibraryApps() {
    libraryLoading = true;
    libraryError = '';
    try {
      const doc = await api.apps.list();
      libraryApps = Array.isArray(doc?.apps) ? doc.apps : [];
    } catch (error) {
      libraryError = errorMessage(error);
    } finally {
      libraryLoading = false;
    }
  }

  function importLibraryApp(entry: { name: string; path: string }) {
    if (locked || draft.applications.length >= MAX_WORKSTATION_APPLICATIONS) return;
    if (configuredPaths.has(entry.path.toLowerCase())) return;
    const nextId = allocateProvisioningId('applications', draft.applications);
    const nextApp: WorkstationApprovedApp = {
      id: nextId,
      name: entry.name,
      path: entry.path,
    };
    draft = { ...draft, applications: [...draft.applications, nextApp] };
  }

  function handleAddFolder() {
    if (locked) return;
    newFolderError = '';
    if (draft.shared_folders.length >= MAX_WORKSTATION_SHARED_FOLDERS) {
      newFolderError = `At most ${MAX_WORKSTATION_SHARED_FOLDERS} shared folders are allowed.`;
      return;
    }
    const path = newFolderPath.trim();
    const check = validateWindowsDrivePath(path, false);
    if (!check.ok) {
      newFolderError = check.reason;
      return;
    }
    const name = newFolderName.trim() || inferFolderDisplayName(path);
    if (!name || /[\/\\:]/.test(name) || name === '.' || name === '..') {
      newFolderError = 'Enter a folder label without slashes or colons.';
      return;
    }
    if (draft.shared_folders.some((folder) => toAsciiLowerCase(folder.name.trim()) === toAsciiLowerCase(name))) {
      newFolderError = `A shared folder named "${name}" is already listed.`;
      return;
    }
    const nextId = allocateProvisioningId('shared_folders', draft.shared_folders);
    const nextFolder: WorkstationSharedFolder = {
      id: nextId,
      name,
      path,
      read_only: newFolderReadOnly,
    };
    draft = { ...draft, shared_folders: [...draft.shared_folders, nextFolder] };
    newFolderName = '';
    newFolderPath = '';
    newFolderReadOnly = true;
  }

  function updateFolder(id: number, patch: Partial<WorkstationSharedFolder>) {
    draft = {
      ...draft,
      shared_folders: draft.shared_folders.map((folder) =>
        folder.id === id ? { ...folder, ...patch } : folder,
      ),
    };
  }

  function removeFolder(id: number) {
    draft = { ...draft, shared_folders: draft.shared_folders.filter((folder) => folder.id !== id) };
  }

  function handlePortInput(raw: string) {
    portText = raw;
    const parsed = parseStrictPort(raw);
    if (parsed !== null) {
      syncedPortValue = parsed;
      draft = { ...draft, port: parsed };
    }
  }

  function handleUseDefaultPort() {
    syncedPortValue = DEFAULT_WORK_PORT;
    portText = String(DEFAULT_WORK_PORT);
    draft = { ...draft, port: DEFAULT_WORK_PORT };
  }

  function handleDiscardEdits() {
    clearComposers();
    syncedPortValue = saved.port;
    portText = String(saved.port);
    onreset();
  }

  function handleEnableOrSave() {
    if (!canEnableOrSave) return;
    void onsave({ ...draft, enabled: true });
  }

  function handleSaveDraft() {
    if (!canSaveDraft) return;
    void onsave({ ...draft, enabled: false });
  }

  function handleRequestTurnOff() {
    if (locked || !saved.enabled) return;
    if (activeSessionRunning || hasAnyEdits) {
      turnOffDialogOpen = true;
      return;
    }
    // H11: Turn off always submits the saved policy (never unrelated dirty edits).
    void onsave({ ...cloneProvisioning(saved), enabled: false }, { basedOnSaved: true });
  }

  function confirmTurnOff() {
    if (activeSessionRunning || locked) return;
    turnOffDialogOpen = false;
    clearComposers();
    void onsave({ ...cloneProvisioning(saved), enabled: false }, { basedOnSaved: true });
  }
</script>

<section id="workstation-setup" class="setup-card" class:compact={!open} aria-labelledby="{uid}-title">
  <header class="setup-head">
    <div class="head-copy">
      {#if open}
        <div class="head-title-row">
          <span class="eyebrow">Guided setup</span>
          <StatusPill
            status={setupStatePill(effectiveSetupState)}
            label={setupStateLabel(effectiveSetupState)}
          />
          {#if hasAnyEdits}
            <Badge tone="warn">Unsaved changes</Badge>
          {/if}
        </div>
      {/if}
      <h2 id="{uid}-title">Workstation Mode setup &amp; provisioning</h2>
      <p class="head-summary">{summaryLine}</p>
    </div>

    <div class="head-actions">
      <Button
        size="sm"
        variant={open ? 'secondary' : saved.enabled ? 'secondary' : 'primary'}
        expanded={open}
        controls="{uid}-steps"
        onclick={() => (open = !open)}
      >
        {open ? 'Collapse setup' : saved.enabled ? 'Edit setup' : 'Configure setup'}
      </Button>
    </div>
  </header>

  {#if open}
    <div id="{uid}-steps" class="steps">
      {#if hasUnsafeIds && unsafeIdsError}
        <div class="step">
          <Banner tone="danger" live title="Saved Workstation IDs cannot be edited in browser">
            {unsafeIdsError}
          </Banner>
        </div>
      {/if}

      <!-- Step 1: PC checks & safe repairs -->
      <section class="step" aria-labelledby="{uid}-step-1">
        <div class="step-head">
          <span class="step-num" class:ok={checks.length > 0 && checkSummary.blocked === 0 && checkSummary.pending === 0 && checkSummary.unknown === 0} aria-hidden="true">1</span>
          <div class="step-copy">
            <h3 id="{uid}-step-1">PC checks &amp; safe repairs</h3>
            <p class="step-hint">
              Windows edition, local sign-in, child sessions, loopback RDP, hardware encoder, audio routes and clipboard privacy.
            </p>
          </div>
          <div class="step-meta">
            {#if checks.length > 0}
              <span class="check-counts">
                {[
                  checkSummary.pass && `${checkSummary.pass} passed`,
                  checkSummary.blocked && `${checkSummary.blocked} blocked`,
                  checkSummary.pending && `${checkSummary.pending} pending`,
                  checkSummary.unknown && `${checkSummary.unknown} unknown`,
                ]
                  .filter(Boolean)
                  .join(' · ')}
              </span>
            {/if}
            {#if onrefresh}
              <Button size="sm" variant="ghost" icon="refresh" disabled={saving || repairing} busy={refreshing} onclick={() => void onrefresh()}>
                Re-check PC
              </Button>
            {/if}
          </div>
        </div>

        {#if repair && !stale && onrepair && !orderedChecks.some((c) => c.state === 'blocked' && c.repair?.id === repair.id)}
          {@const impacts = repairImpactTags(repair)}
          <div class="repair-callout">
            <div class="repair-callout-copy">
              <strong>{repair.label}</strong>
              {#if repair.summary}<p>{repair.summary}</p>{/if}
              {#if impacts.length}
                <div class="impact-row">
                  {#each impacts as tag (tag)}
                    <Badge tone="warn">{tag}</Badge>
                  {/each}
                </div>
              {/if}
            </div>
            <Button
              size="sm"
              variant="primary"
              icon="maintenance"
              disabled={locked || repairing}
              busy={repairing}
              onclick={() => onrepair(repair)}
            >
              Review repair
            </Button>
          </div>
        {/if}

        {#if orderedChecks.length === 0}
          <p class="empty-note">No PC checks have been reported yet. Use Re-check PC after Rubylight finishes startup.</p>
        {:else}
          <ul class="check-list">
            {#each orderedChecks as check (check.id)}
              <li class="check-row" class:blocked={check.state === 'blocked'}>
                <div class="check-main">
                  <div class="check-title">
                    <span class="check-name">{check.title}</span>
                    <StatusPill status={checkStatePill(check.state)} label={checkStateLabel(check.state)} />
                  </div>
                  {#if check.detail}
                    <p class="check-detail">{check.detail}</p>
                  {/if}
                  {#if check.id === 'encoder' && check.state === 'blocked' && !stale}
                    <a class="inline-link" href={settingLink('encoder')} use:link>
                      Open Encoder settings <Icon name="chevron" size={14} />
                    </a>
                  {/if}
                </div>
                {#if check.repair && !stale && onrepair}
                  {@const impacts = repairImpactTags(check.repair)}
                  <div class="check-repair">
                    <Button
                      size="sm"
                      variant={check.state === 'blocked' ? 'primary' : 'secondary'}
                      icon="maintenance"
                      disabled={locked || repairing}
                      busy={repairing}
                      onclick={() => check.repair && onrepair(check.repair)}
                    >
                      {check.repair.label || 'Review repair'}
                    </Button>
                    {#if impacts.length}
                      <div class="impact-row">
                        {#each impacts as tag (tag)}
                          <Badge tone="warn">{tag}</Badge>
                        {/each}
                      </div>
                    {/if}
                  </div>
                {/if}
              </li>
            {/each}
          </ul>
        {/if}
      </section>

      <!-- Step 2: Approved applications -->
      <section class="step" aria-labelledby="{uid}-step-2">
        <div class="step-head">
          <span class="step-num" class:ok={draft.applications.length > 0 && !applicationsBanner} aria-hidden="true">2</span>
          <div class="step-copy">
            <h3 id="{uid}-step-2">Approved applications</h3>
            <p class="step-hint">
              Only executables listed here can launch inside the isolated workstation. Pick local Windows <code>.exe</code> programs (up to {MAX_WORKSTATION_APPLICATIONS}).
            </p>
          </div>
          <div class="step-meta">
            <Badge tone={draft.applications.length > 0 ? 'ok' : 'neutral'}>
              {draft.applications.length} / {MAX_WORKSTATION_APPLICATIONS}
            </Badge>
          </div>
        </div>

        {#if applicationsBanner}
          <Banner tone="warn" live title="Approved applications required">{applicationsBanner}</Banner>
        {/if}

        {#if draft.applications.length > 0}
          <ol class="item-list" aria-label="Approved workstation applications">
            {#each draft.applications as app, index (app.id)}
              {@const err = appErrorFor(app.id)}
              <li class="item-card">
                <div class="item-grid">
                  <div class="field">
                    <label for="{uid}-app-name-{app.id}">Application name</label>
                    <input
                      id="{uid}-app-name-{app.id}"
                      class="input"
                      type="text"
                      disabled={locked}
                      aria-invalid={Boolean(err.name)}
                      aria-describedby={err.name ? `${uid}-app-name-err-${app.id}` : undefined}
                      value={app.name}
                      placeholder="Display name"
                      oninput={(e) => updateApp(app.id, { name: e.currentTarget.value })}
                    />
                    {#if app.name.trim().length > 18}
                      <p class="full-value-preview">{app.name}</p>
                    {/if}
                    {#if err.name}
                      <p id="{uid}-app-name-err-{app.id}" class="field-error" role="alert">{err.name}</p>
                    {/if}
                  </div>

                  <div class="field">
                    <label for="{uid}-app-path-{app.id}">Executable path (.exe)</label>
                    <PathPicker
                      kind="executable"
                      value={app.path}
                      onpick={(picked) =>
                        updateApp(app.id, {
                          path: picked,
                          name: app.name.trim() ? app.name : inferExeDisplayName(picked),
                        })}
                    >
                      <input
                        id="{uid}-app-path-{app.id}"
                        class="input mono"
                        type="text"
                        disabled={locked}
                        aria-invalid={Boolean(err.path)}
                        aria-describedby={err.path ? `${uid}-app-path-err-${app.id}` : undefined}
                        value={app.path}
                        placeholder="C:\Program Files\App\app.exe"
                        oninput={(e) => updateApp(app.id, { path: e.currentTarget.value })}
                      />
                    </PathPicker>
                    {#if app.path.trim()}
                      <p class="full-path-preview">
                        <span class="preview-label">Full path:</span>
                        <code class="preview-value">{app.path}</code>
                      </p>
                    {/if}
                    {#if err.path}
                      <p id="{uid}-app-path-err-{app.id}" class="field-error" role="alert">{err.path}</p>
                    {/if}
                  </div>
                </div>

                <div class="item-actions">
                  <span class="order-tag num">#{index + 1}</span>
                  <Button
                    size="sm"
                    variant="ghost"
                    icon="up"
                    title="Move {app.name || 'application'} up"
                    disabled={locked || index === 0}
                    onclick={() => moveApp(index, -1)}
                  >
                    Up
                  </Button>
                  <Button
                    size="sm"
                    variant="ghost"
                    title="Move {app.name || 'application'} down"
                    disabled={locked || index === draft.applications.length - 1}
                    onclick={() => moveApp(index, 1)}
                  >
                    Down
                  </Button>
                  <Button
                    size="sm"
                    variant="danger"
                    icon="trash"
                    disabled={locked}
                    onclick={() => removeApp(app.id)}
                  >
                    Remove
                  </Button>
                </div>
              </li>
            {/each}
          </ol>
        {/if}

        <div class="composer">
          <div class="composer-head">
            <h4>Add application</h4>
            <Button
              size="sm"
              variant="ghost"
              icon="library"
              expanded={libraryOpen}
              controls="{uid}-library-import"
              disabled={locked}
              onclick={() => void toggleLibraryImport()}
            >
              {libraryOpen ? 'Hide Games & Apps import' : 'Import from Games & Apps'}
            </Button>
          </div>

          <div class="item-grid">
            <div class="field">
              <label for="{uid}-new-app-name">Display name</label>
              <input
                id="{uid}-new-app-name"
                class="input"
                type="text"
                disabled={locked || draft.applications.length >= MAX_WORKSTATION_APPLICATIONS}
                bind:value={newAppName}
                placeholder="e.g. Visual Studio Code"
              />
              {#if newAppName.trim().length > 18}
                <p class="full-value-preview">{newAppName}</p>
              {/if}
            </div>
            <div class="field">
              <label for="{uid}-new-app-path">Executable path (.exe)</label>
              <PathPicker
                kind="executable"
                value={newAppPath}
                onpick={(picked) => {
                  newAppPath = picked;
                  newAppError = '';
                  if (!newAppName.trim()) newAppName = inferExeDisplayName(picked);
                }}
              >
                <input
                  id="{uid}-new-app-path"
                  class="input mono"
                  type="text"
                  disabled={locked || draft.applications.length >= MAX_WORKSTATION_APPLICATIONS}
                  aria-invalid={Boolean(newAppError)}
                  aria-describedby={newAppError ? `${uid}-new-app-err` : undefined}
                  bind:value={newAppPath}
                  oninput={() => (newAppError = '')}
                  placeholder="C:\Program Files\App\app.exe"
                />
              </PathPicker>
              {#if newAppPath.trim()}
                <p class="full-path-preview">
                  <span class="preview-label">Full path:</span>
                  <code class="preview-value">{newAppPath}</code>
                </p>
              {/if}
              {#if newAppError}
                <p id="{uid}-new-app-err" class="field-error" role="alert">{newAppError}</p>
              {/if}
            </div>
          </div>

          <div class="composer-actions">
            <Button
              size="sm"
              variant="secondary"
              icon="plus"
              disabled={locked || draft.applications.length >= MAX_WORKSTATION_APPLICATIONS || !newAppPath.trim()}
              onclick={handleAddApp}
            >
              Add application
            </Button>
          </div>

          {#if libraryOpen}
            <div id="{uid}-library-import" class="import-box">
              <div class="import-head">
                <strong>Import local executables from Games &amp; Apps</strong>
                <Button size="sm" variant="ghost" icon="refresh" busy={libraryLoading} onclick={() => void loadLibraryApps()}>
                  Refresh list
                </Button>
              </div>
              {#if libraryLoading && libraryApps === null}
                <p class="empty-note">Loading Games &amp; Apps library…</p>
              {:else if libraryError}
                <div class="notice danger" role="alert">
                  <span>Could not load Games &amp; Apps: {libraryError}</span>
                </div>
              {:else if importableLibraryApps.length === 0}
                <p class="empty-note">
                  No library entries point directly to a local Windows <code>.exe</code> path. Use Browse above to choose any installed program.
                </p>
              {:else}
                <ul class="import-list">
                  {#each importableLibraryApps as entry (entry.uuid)}
                    <li class="import-row">
                      <div class="import-info">
                        <strong>{entry.name}</strong>
                        <span class="mono import-path">{entry.path}</span>
                      </div>
                      <Button
                        size="sm"
                        variant="secondary"
                        icon={entry.added ? 'check' : 'plus'}
                        disabled={locked || entry.added || draft.applications.length >= MAX_WORKSTATION_APPLICATIONS}
                        onclick={() => importLibraryApp(entry)}
                      >
                        {entry.added ? 'Added' : 'Import'}
                      </Button>
                    </li>
                  {/each}
                </ul>
              {/if}
            </div>
          {/if}
        </div>
      </section>

      <!-- Step 3: Shared folders -->
      <section class="step" aria-labelledby="{uid}-step-3">
        <div class="step-head">
          <span class="step-num" class:ok={draft.shared_folders.length > 0 && !sharedFoldersBanner} aria-hidden="true">3</span>
          <div class="step-copy">
            <h3 id="{uid}-step-3">Shared folders</h3>
            <p class="step-hint">
              Optional folders that authorized controllers can browse or exchange files with. Drive roots like <code>C:\</code> are blocked for safety; pick a specific folder.
            </p>
          </div>
          <div class="step-meta">
            <Badge tone={draft.shared_folders.length > 0 ? 'ok' : 'neutral'}>
              {draft.shared_folders.length} / {MAX_WORKSTATION_SHARED_FOLDERS}
            </Badge>
          </div>
        </div>

        {#if sharedFoldersBanner}
          <Banner tone="warn" live title="Check shared folders">{sharedFoldersBanner}</Banner>
        {/if}

        {#if draft.shared_folders.length > 0}
          <ul class="item-list" aria-label="Approved workstation shared folders">
            {#each draft.shared_folders as folder (folder.id)}
              {@const err = folderErrorFor(folder.id)}
              <li class="item-card">
                <div class="item-grid">
                  <div class="field">
                    <label for="{uid}-folder-name-{folder.id}">Folder label</label>
                    <input
                      id="{uid}-folder-name-{folder.id}"
                      class="input"
                      type="text"
                      disabled={locked}
                      aria-invalid={Boolean(err.name)}
                      aria-describedby={err.name ? `${uid}-folder-name-err-${folder.id}` : undefined}
                      value={folder.name}
                      placeholder="e.g. Projects"
                      oninput={(e) => updateFolder(folder.id, { name: e.currentTarget.value })}
                    />
                    {#if folder.name.trim().length > 18}
                      <p class="full-value-preview">{folder.name}</p>
                    {/if}
                    {#if err.name}
                      <p id="{uid}-folder-name-err-{folder.id}" class="field-error" role="alert">{err.name}</p>
                    {/if}
                  </div>

                  <div class="field">
                    <label for="{uid}-folder-path-{folder.id}">Folder path</label>
                    <PathPicker
                      kind="directory"
                      value={folder.path}
                      onpick={(picked) =>
                        updateFolder(folder.id, {
                          path: picked,
                          name: folder.name.trim() ? folder.name : inferFolderDisplayName(picked),
                        })}
                    >
                      <input
                        id="{uid}-folder-path-{folder.id}"
                        class="input mono"
                        type="text"
                        disabled={locked}
                        aria-invalid={Boolean(err.path)}
                        aria-describedby={err.path ? `${uid}-folder-path-err-${folder.id}` : undefined}
                        value={folder.path}
                        placeholder="C:\Users\Name\Documents\Work"
                        oninput={(e) => updateFolder(folder.id, { path: e.currentTarget.value })}
                      />
                    </PathPicker>
                    {#if folder.path.trim()}
                      <p class="full-path-preview">
                        <span class="preview-label">Full path:</span>
                        <code class="preview-value">{folder.path}</code>
                      </p>
                    {/if}
                    {#if err.path}
                      <p id="{uid}-folder-path-err-{folder.id}" class="field-error" role="alert">{err.path}</p>
                    {/if}
                  </div>
                </div>

                <div class="folder-footer">
                  <div class="folder-access">
                    <Toggle
                      label="Read-only"
                      hint="Prevent remote uploads or changes inside this folder."
                      checked={folder.read_only}
                      disabled={locked}
                      onchange={(next) => updateFolder(folder.id, { read_only: next })}
                    />
                    <Badge tone={folder.read_only ? 'neutral' : 'warn'}>
                      {folder.read_only ? 'Read-only' : 'Read & write'}
                    </Badge>
                  </div>
                  <Button
                    size="sm"
                    variant="danger"
                    icon="trash"
                    disabled={locked}
                    onclick={() => removeFolder(folder.id)}
                  >
                    Remove
                  </Button>
                </div>
              </li>
            {/each}
          </ul>
        {/if}

        <div class="composer">
          <h4>Add shared folder</h4>
          <div class="item-grid">
            <div class="field">
              <label for="{uid}-new-folder-name">Folder label</label>
              <input
                id="{uid}-new-folder-name"
                class="input"
                type="text"
                disabled={locked || draft.shared_folders.length >= MAX_WORKSTATION_SHARED_FOLDERS}
                bind:value={newFolderName}
                placeholder="e.g. Work Files"
              />
              {#if newFolderName.trim().length > 18}
                <p class="full-value-preview">{newFolderName}</p>
              {/if}
            </div>
            <div class="field">
              <label for="{uid}-new-folder-path">Folder path</label>
              <PathPicker
                kind="directory"
                value={newFolderPath}
                onpick={(picked) => {
                  newFolderPath = picked;
                  newFolderError = '';
                  if (!newFolderName.trim()) newFolderName = inferFolderDisplayName(picked);
                }}
              >
                <input
                  id="{uid}-new-folder-path"
                  class="input mono"
                  type="text"
                  disabled={locked || draft.shared_folders.length >= MAX_WORKSTATION_SHARED_FOLDERS}
                  aria-invalid={Boolean(newFolderError)}
                  aria-describedby={newFolderError ? `${uid}-new-folder-err` : undefined}
                  bind:value={newFolderPath}
                  oninput={() => (newFolderError = '')}
                  placeholder="C:\Users\Name\Work"
                />
              </PathPicker>
              {#if newFolderPath.trim()}
                <p class="full-path-preview">
                  <span class="preview-label">Full path:</span>
                  <code class="preview-value">{newFolderPath}</code>
                </p>
              {/if}
              {#if newFolderError}
                <p id="{uid}-new-folder-err" class="field-error" role="alert">{newFolderError}</p>
              {/if}
            </div>
          </div>

          <div class="folder-footer">
            <Toggle
              label="Read-only"
              hint="Recommended when remote devices only need to browse and download files."
              bind:checked={newFolderReadOnly}
              disabled={locked || draft.shared_folders.length >= MAX_WORKSTATION_SHARED_FOLDERS}
            />
            <Button
              size="sm"
              variant="secondary"
              icon="plus"
              disabled={locked || draft.shared_folders.length >= MAX_WORKSTATION_SHARED_FOLDERS || !newFolderPath.trim()}
              onclick={handleAddFolder}
            >
              Add shared folder
            </Button>
          </div>
        </div>
      </section>

      <!-- Step 4: Listener, audio & presentation -->
      <section class="step" aria-labelledby="{uid}-step-4">
        <div class="step-head">
          <span class="step-num" class:ok={!portError && !presentationError} aria-hidden="true">4</span>
          <div class="step-copy">
            <h3 id="{uid}-step-4">Listener, audio &amp; presentation</h3>
            <p class="step-hint">
              Configure the dedicated workstation port, isolated audio routes and default remote presentation.
            </p>
          </div>
        </div>

        <div class="options-grid">
          <div class="field port-field">
            <label for="{uid}-port">Dedicated Workstation TCP port</label>
            <div class="port-row">
              <input
                id="{uid}-port"
                class="input num"
                type="text"
                inputmode="numeric"
                autocomplete="off"
                spellcheck="false"
                disabled={locked}
                aria-invalid={Boolean(portError)}
                aria-describedby="{uid}-port-hint"
                value={effectivePortText}
                oninput={(e) => handlePortInput(e.currentTarget.value)}
              />
              {#if draft.port !== DEFAULT_WORK_PORT || effectivePortText.trim() !== String(DEFAULT_WORK_PORT)}
                <Button
                  size="sm"
                  variant="ghost"
                  disabled={locked}
                  onclick={handleUseDefaultPort}
                >
                  Use {DEFAULT_WORK_PORT}
                </Button>
              {/if}
            </div>
            {#if portError}
              <p id="{uid}-port-hint" class="field-error" role="alert">{portError}</p>
            {:else if isHostReservedPort(draft.port, portReservations)}
              <p id="{uid}-port-hint" class="field-error" role="alert">
                {formatHostPortConflict(draft.port, portReservations)}
              </p>
            {:else if draft.port === 0 && !saved.enabled}
              <p id="{uid}-port-hint" class="field-hint">
                Port 0 keeps the listener disabled until you choose a port (default {DEFAULT_WORK_PORT}) and enable Workstation Mode.
              </p>
            {:else}
              <p id="{uid}-port-hint" class="field-hint">
                Default is {DEFAULT_WORK_PORT}. {formatReservedPortsHint(portReservations)}
              </p>
            {/if}
          </div>

          <div class="audio-toggles">
            <Toggle
              label="Isolated audio playback"
              hint="Route workstation sound through a dedicated virtual output to the remote controller. Never switches PC speakers."
              checked={draft.playback}
              disabled={locked}
              onchange={(next) => (draft = { ...draft, playback: next })}
            />
            <div class="mic-option">
              <Toggle
                label="Isolated microphone"
                hint={capabilities.microphone
                  ? 'Nightjar controllers with Microphone permission can forward voice input into the workstation (browser /work/ sessions are playback-only).'
                  : draft.microphone
                    ? 'Saved configuration currently has Isolated microphone enabled, but this host build does not support isolated microphone forwarding. Turn it off before saving.'
                    : 'This host build does not support isolated microphone forwarding.'}
                checked={draft.microphone}
                disabled={locked || (!capabilities.microphone && !draft.microphone)}
                onchange={(next) => {
                  if (capabilities.microphone || !next) draft = { ...draft, microphone: next };
                }}
              />
              {#if !capabilities.microphone}
                <div class="mic-badge">
                  <Badge tone={draft.microphone ? 'warn' : 'neutral'}>
                    {draft.microphone ? 'Saved on (unsupported)' : 'Unavailable on this host'}
                  </Badge>
                </div>
              {/if}
            </div>
            {#if !capabilities.microphone && draft.microphone}
              <Banner tone="warn" live title="Saved microphone setting is unsupported on this build">
                {microphoneError}
                {#snippet actions()}
                  <Button
                    size="sm"
                    variant="secondary"
                    disabled={locked}
                    onclick={() => (draft = { ...draft, microphone: false })}
                  >
                    Turn off microphone
                  </Button>
                {/snippet}
              </Banner>
            {/if}
            <p class="field-hint display-note">
              Display support: single isolated panel (custom resolution, 100–500% DPI scale and 0°/90°/180°/270° orientation).
            </p>
          </div>
        </div>

        <fieldset class="pres-fieldset" disabled={locked}>
          <legend>Default presentation</legend>
          <div class="pres-grid">
            <label class="pres-choice" class:selected={draft.presentation_default === 'apps'}>
              <input
                type="radio"
                name="{uid}-presentation"
                value="apps"
                checked={draft.presentation_default === 'apps'}
                onchange={() => (draft = { ...draft, presentation_default: 'apps' })}
              />
              <span class="pres-title">
                Approved applications
                <Badge tone="neutral">Default</Badge>
              </span>
              <span class="pres-desc">
                Stream windows only from the applications approved in Step 2. Keeps the rest of the session private.
              </span>
            </label>

            <label
              class="pres-choice"
              class:selected={draft.presentation_default === 'desktop'}
              class:unavailable={!capabilities.desktop_presentation}
            >
              <input
                type="radio"
                name="{uid}-presentation"
                value="desktop"
                checked={draft.presentation_default === 'desktop'}
                disabled={!capabilities.desktop_presentation}
                onchange={() => (draft = { ...draft, presentation_default: 'desktop' })}
              />
              <span class="pres-title">
                Full workstation desktop
                {#if !capabilities.desktop_presentation}
                  <Badge tone="neutral">Not verified on this host</Badge>
                {/if}
              </span>
              <span class="pres-desc">
                {#if capabilities.desktop_presentation}
                  Stream the complete isolated workstation desktop with multi-window layout.
                {:else}
                  Full-desktop capture has not been verified on this host yet. Use Approved applications for now.
                {/if}
              </span>
            </label>
          </div>
          {#if presentationError}
            <p class="field-error" role="alert">{presentationError}</p>
          {/if}
        </fieldset>
      </section>

      <!-- Footer feedback & CTA -->
      <footer class="setup-footer">
        {#if policySizeError}
          <Banner tone="danger" live title="Workstation policy exceeds 64 KiB limit">{policySizeError}</Banner>
        {/if}

        {#if serverError}
          <Banner tone="danger" live title="Could not save Workstation setup">{serverError}</Banner>
        {/if}

        {#if setupStatusBanner}
          <Banner tone={setupStatusBanner.tone} live title={setupStatusBanner.title}>
            {setupStatusBanner.body}
            {#snippet actions()}
              {#if setupState === 'blocked' && repair && !stale && onrepair}
                <Button
                  size="sm"
                  variant="primary"
                  icon="maintenance"
                  disabled={locked || repairing}
                  busy={repairing}
                  onclick={() => onrepair(repair)}
                >
                  {repair.label || 'Review repair'}
                </Button>
              {/if}
            {/snippet}
          </Banner>
        {/if}

        <div class="cta-row">
          <div class="cta-primary">
            {#if saved.enabled}
              <Button
                variant="primary"
                icon={canRetryBlockedVerification ? 'refresh' : 'check'}
                disabled={!canEnableOrSave}
                busy={saving}
                onclick={handleEnableOrSave}
              >
                {canRetryBlockedVerification ? 'Retry verification' : 'Save changes'}
              </Button>
            {:else}
              <Button
                variant="primary"
                icon="check"
                disabled={!canEnableOrSave}
                busy={saving}
                onclick={handleEnableOrSave}
              >
                Enable &amp; verify Workstation Mode
              </Button>
              {#if dirty}
                <Button
                  variant="secondary"
                  disabled={!canSaveDraft}
                  busy={saving}
                  onclick={handleSaveDraft}
                >
                  Save draft
                </Button>
              {/if}
            {/if}

            {#if hasAnyEdits}
              <Button variant="ghost" disabled={saving} onclick={handleDiscardEdits}>
                Discard edits
              </Button>
            {/if}
          </div>

          {#if saved.enabled}
            <Button
              variant="danger"
              disabled={locked}
              busy={saving}
              onclick={handleRequestTurnOff}
            >
              Turn off Workstation Mode
            </Button>
          {/if}
        </div>

        {#if !enableValidation.valid && !saved.enabled}
          <p class="cta-hint">
            To enable Workstation Mode: {enableValidation.summary[0]}
          </p>
        {/if}
      </footer>
    </div>
  {/if}
</section>

<Dialog
  bind:open={turnOffDialogOpen}
  title={activeSessionRunning ? 'End active workstation session first' : 'Turn off Workstation Mode?'}
  description={activeSessionRunning
    ? 'A workstation session is currently running or detached. Rubylight refuses to retire Workstation Mode until the active session is ended.'
    : 'Turning off Workstation Mode uses your currently saved configuration and discards unsaved edits in this form.'}
  dismissible={!saving && !endingSession}
>
  {#if activeSessionRunning}
    <p class="dialog-note">
      End the running workstation session first (this closes apps running inside the workstation), then turn off Workstation Mode. Your approved applications, shared folders and saved device permissions stay preserved.
    </p>
  {:else}
    <p class="dialog-note">
      Unrelated draft changes will not be saved. Your saved approved applications, shared folders and device permissions stay preserved so you can turn Workstation Mode back on later.
    </p>
  {/if}
  {#snippet actions()}
    <Button variant="secondary" disabled={saving || endingSession} onclick={() => (turnOffDialogOpen = false)}>
      Cancel
    </Button>
    {#if activeSessionRunning}
      {#if onendsession}
        <Button
          variant="danger"
          busy={endingSession}
          disabled={saving}
          onclick={() => void onendsession()}
        >
          End active workstation session
        </Button>
      {/if}
    {:else}
      <Button variant="danger" busy={saving} onclick={confirmTurnOff}>
        Discard edits &amp; turn off
      </Button>
    {/if}
  {/snippet}
</Dialog>

<style>
  .setup-card {
    container-type: inline-size;
    min-width: 0;
    border: 1px solid var(--line);
    border-radius: var(--radius-lg);
    background: var(--panel);
  }
  .setup-head {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-3);
    padding: var(--inset);
  }
  .setup-card.compact .setup-head {
    padding: var(--space-3) var(--inset);
  }
  .setup-card.compact .head-copy h2 {
    font-size: var(--text-md);
  }
  .head-copy {
    display: grid;
    gap: var(--space-1);
    min-width: 0;
  }
  .head-title-row {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-2);
  }
  .head-copy h2 {
    font-size: var(--text-lg);
  }
  .head-summary {
    font-size: var(--text-sm);
    color: var(--muted);
    font-variant-numeric: tabular-nums;
  }
  .head-actions {
    flex: none;
  }
  .steps {
    display: grid;
    border-top: 1px solid var(--line);
  }
  .step {
    display: grid;
    gap: var(--space-4);
    padding: var(--inset);
    border-bottom: 1px solid var(--line);
    min-width: 0;
  }
  .step-head {
    display: grid;
    grid-template-columns: auto minmax(0, 1fr) auto;
    align-items: start;
    gap: var(--space-3);
  }
  .step-num {
    display: grid;
    place-items: center;
    width: var(--space-6);
    height: var(--space-6);
    border-radius: 50%;
    border: 1px solid var(--line-strong);
    background: var(--sunken);
    color: var(--ink);
    font-family: var(--mono);
    font-size: var(--text-sm);
    font-weight: var(--weight-bold);
    flex: none;
  }
  .step-num.ok {
    border-color: var(--ok-line);
    background: var(--ok-soft);
    color: var(--ok);
  }
  .step-copy {
    display: grid;
    gap: var(--space-1);
    min-width: 0;
  }
  .step-copy h3 {
    font-size: var(--text-md);
  }
  .step-hint {
    font-size: var(--text-sm);
    color: var(--ink-2);
    max-width: 72ch;
  }
  .step-meta {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: flex-end;
    gap: var(--space-2);
  }
  .check-counts {
    font-size: var(--text-xs);
    color: var(--muted);
    font-variant-numeric: tabular-nums;
  }
  .repair-callout {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-3);
    padding: var(--space-3) var(--space-4);
    border: 1px solid var(--warn-line);
    border-radius: var(--radius);
    background: var(--warn-soft);
  }
  .repair-callout-copy {
    display: grid;
    gap: var(--space-1);
    min-width: 0;
  }
  .repair-callout-copy p {
    font-size: var(--text-sm);
    color: var(--ink-2);
  }
  .check-list {
    list-style: none;
    margin: 0;
    padding: 0;
    border: 1px solid var(--line);
    border-radius: var(--radius);
    background: var(--sunken);
  }
  .check-row {
    display: flex;
    flex-wrap: wrap;
    align-items: flex-start;
    justify-content: space-between;
    gap: var(--space-3);
    padding: var(--space-3) var(--space-4);
    min-width: 0;
  }
  .check-row + .check-row {
    border-top: 1px solid var(--line);
  }
  .check-row.blocked {
    box-shadow: var(--mark-danger);
  }
  .check-main {
    display: grid;
    gap: var(--space-1);
    flex: 1 1 260px;
    min-width: 0;
  }
  .check-title {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-2);
    min-width: 0;
  }
  .check-name {
    font-size: var(--text-sm);
    font-weight: var(--weight-semibold);
    color: var(--ink);
    overflow-wrap: anywhere;
  }
  .check-detail {
    font-size: var(--text-sm);
    color: var(--ink-2);
    line-height: var(--leading-snug);
    overflow-wrap: anywhere;
  }
  .check-repair {
    display: grid;
    justify-items: end;
    gap: var(--space-1-5);
    flex: 0 1 auto;
    min-width: 0;
    max-width: 100%;
  }
  .check-repair :global(button) {
    max-width: 100%;
    height: auto;
    white-space: normal;
    text-align: start;
  }
  .impact-row {
    display: flex;
    flex-wrap: wrap;
    gap: var(--space-1);
  }
  .inline-link {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
    min-height: var(--control-height);
    color: var(--accent-text);
    font-size: var(--text-sm);
    font-weight: var(--weight-semibold);
    text-decoration: none;
    justify-self: start;
  }
  .inline-link:hover {
    text-decoration: underline;
  }
  .item-list {
    list-style: none;
    margin: 0;
    padding: 0;
    display: grid;
    gap: var(--space-3);
  }
  .item-card,
  .composer {
    display: grid;
    gap: var(--space-3);
    padding: var(--space-4);
    border: 1px solid var(--line);
    border-radius: var(--radius);
    background: var(--sunken);
    min-width: 0;
  }
  .composer {
    background: var(--panel-raised);
  }
  .composer h4 {
    margin: 0;
    font-size: var(--text-sm);
    font-weight: var(--weight-semibold);
    color: var(--ink);
  }
  .composer-head {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
  }
  .item-grid {
    display: grid;
    grid-template-columns: minmax(0, 1fr) minmax(0, 2fr);
    gap: var(--space-3);
    align-items: start;
  }
  .field {
    display: grid;
    gap: var(--space-1-5);
    min-width: 0;
  }
  .field label {
    font-size: var(--text-xs);
    font-weight: var(--weight-semibold);
    color: var(--ink-2);
  }
  .field-hint {
    font-size: var(--text-xs);
    color: var(--muted);
    line-height: var(--leading-snug);
  }
  .full-path-preview,
  .full-value-preview {
    margin: 0;
    padding: var(--space-1-5) var(--space-2);
    border: 1px solid var(--line);
    border-radius: var(--radius-sm);
    background: var(--panel);
    font-size: var(--text-xs);
    color: var(--ink-2);
    line-height: var(--leading-snug);
    overflow-wrap: anywhere;
    word-break: break-word;
  }
  .preview-label {
    color: var(--muted);
    font-weight: var(--weight-medium);
    margin-inline-end: var(--space-1);
  }
  .preview-value {
    font-family: var(--mono);
    color: var(--ink);
    overflow-wrap: anywhere;
    word-break: break-word;
  }
  .field-error {
    font-size: var(--text-xs);
    color: var(--danger);
    font-weight: var(--weight-medium);
    line-height: var(--leading-snug);
  }
  .item-actions {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: flex-end;
    gap: var(--space-2);
    padding-top: var(--space-2);
    border-top: 1px solid var(--line);
  }
  .order-tag {
    margin-inline-end: auto;
    font-size: var(--text-xs);
    color: var(--muted);
  }
  .composer-actions {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-2);
  }
  .import-box {
    display: grid;
    gap: var(--space-3);
    padding: var(--space-3);
    border: 1px solid var(--line);
    border-radius: var(--radius);
    background: var(--sunken);
  }
  .import-head {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    font-size: var(--text-sm);
  }
  .import-list {
    list-style: none;
    margin: 0;
    padding: 0;
    display: grid;
    gap: var(--space-2);
    max-height: 260px;
    overflow-y: auto;
  }
  .import-row {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    padding: var(--space-2) var(--space-3);
    border: 1px solid var(--line);
    border-radius: var(--radius-sm);
    background: var(--panel);
  }
  .import-info {
    display: grid;
    gap: 2px;
    min-width: 0;
    flex: 1 1 200px;
  }
  .import-info strong {
    font-size: var(--text-sm);
  }
  .import-path {
    font-size: var(--text-xs);
    color: var(--muted);
    overflow-wrap: anywhere;
  }
  .folder-footer {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-3);
    padding-top: var(--space-2);
    border-top: 1px solid var(--line);
  }
  .folder-access {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-2);
    min-width: 0;
  }
  .options-grid {
    display: grid;
    grid-template-columns: minmax(0, 1fr) minmax(0, 1.4fr);
    gap: var(--space-4) var(--space-5);
    align-items: start;
  }
  .port-row {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-2);
  }
  .port-field input {
    max-width: 11rem;
  }
  .audio-toggles {
    display: grid;
    gap: var(--space-2);
  }
  .mic-option {
    display: grid;
    grid-template-columns: minmax(0, 1fr) auto;
    align-items: start;
    gap: var(--space-2);
  }
  .mic-badge {
    padding-top: var(--space-1-5);
  }
  .display-note {
    padding-top: var(--space-2);
    border-top: 1px solid var(--line);
  }
  .pres-fieldset {
    margin: 0;
    padding: 0;
    border: 0;
    display: grid;
    gap: var(--space-2);
  }
  .pres-fieldset legend {
    font-size: var(--text-sm);
    font-weight: var(--weight-semibold);
    color: var(--ink);
    margin-bottom: var(--space-1);
  }
  .pres-grid {
    display: grid;
    grid-template-columns: repeat(2, minmax(0, 1fr));
    gap: var(--space-3);
  }
  .pres-choice {
    position: relative;
    display: grid;
    gap: var(--space-1-5);
    padding: var(--space-3) var(--space-4);
    border: 1px solid var(--line);
    border-radius: var(--radius);
    background: var(--sunken);
    cursor: pointer;
    transition:
      border-color var(--duration-fast) var(--ease-standard),
      background var(--duration-fast) var(--ease-standard);
  }
  .pres-choice.selected {
    border-color: var(--accent);
    background: var(--accent-soft);
  }
  .pres-choice.unavailable {
    border-style: dashed;
    background: var(--panel);
    cursor: not-allowed;
  }
  .pres-choice input {
    position: absolute;
    inset: 0;
    opacity: 0;
    margin: 0;
    cursor: inherit;
  }
  .pres-choice:has(input:focus-visible) {
    outline: var(--focus-width) solid var(--focus);
    outline-offset: var(--focus-offset);
  }
  .pres-title {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-2);
    font-size: var(--text-sm);
    font-weight: var(--weight-semibold);
    color: var(--ink);
  }
  .pres-desc {
    font-size: var(--text-xs);
    color: var(--ink-2);
    line-height: var(--leading-snug);
  }
  .setup-footer {
    display: grid;
    gap: var(--space-3);
    padding: var(--inset);
    background: var(--panel-raised);
    border-radius: 0 0 calc(var(--radius-lg) - 1px) calc(var(--radius-lg) - 1px);
  }
  .cta-row {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-3);
  }
  .cta-primary {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-2);
  }
  .cta-hint {
    font-size: var(--text-xs);
    color: var(--muted);
  }
  .empty-note,
  .dialog-note {
    font-size: var(--text-sm);
    color: var(--ink-2);
    line-height: var(--leading-snug);
  }
  @container (max-width: 720px) {
    .item-grid,
    .options-grid,
    .pres-grid {
      grid-template-columns: minmax(0, 1fr);
    }
    .step-head {
      grid-template-columns: auto minmax(0, 1fr);
    }
    .step-meta {
      grid-column: 1 / -1;
      justify-content: flex-start;
    }
    .check-repair {
      justify-items: start;
      width: 100%;
    }
    .mic-option {
      grid-template-columns: minmax(0, 1fr);
    }
    .mic-badge {
      padding-top: 0;
    }
  }
</style>
