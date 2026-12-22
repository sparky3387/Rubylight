<script lang="ts">
  import Badge from '../components/Badge.svelte';
  import BrandMark from '../components/BrandMark.svelte';
  import Icon from '../components/Icon.svelte';
  import {
    WORK_AUTH_CODE_BYTES,
    WORK_DEVICE_NAME_MAX_BYTES,
    formatRemainingGrant,
    validateWorkAuthInput,
    type WorkAuthRequest,
    type WorkEnding,
    type WorkRole,
    type WorkTheme,
  } from '../lib/webrtc/work';

  let {
    phase,
    code = $bindable(''),
    deviceName = $bindable(''),
    requestedRole = $bindable<WorkRole>('controller'),
    theme = 'system',
    error = '',
    ending = null,
    approvalRemainingSec = null,
    hostName = '',
    busy = false,
    onsubmit,
    oncancel,
    onretry,
    onthemechange,
    onopendiagnostics,
  }: {
    phase: 'auth' | 'approving' | 'connecting' | 'disconnected' | 'ended';
    code?: string;
    deviceName?: string;
    requestedRole?: WorkRole;
    theme?: WorkTheme;
    error?: string;
    ending?: WorkEnding | null;
    approvalRemainingSec?: number | null;
    hostName?: string;
    busy?: boolean;
    onsubmit: (request: WorkAuthRequest) => Promise<void> | void;
    oncancel: () => void;
    onretry: () => void;
    onthemechange: (next: WorkTheme) => void;
    onopendiagnostics: () => void;
  } = $props();

  const idPrefix = $props.id();
  const codeId = `${idPrefix}-code`;
  const codeHintId = `${idPrefix}-code-hint`;
  const nameId = `${idPrefix}-name`;
  const nameHintId = `${idPrefix}-name-hint`;
  const roleGroup = `${idPrefix}-role`;

  let attemptedSubmit = $state(false);
  const authValidation = $derived(validateWorkAuthInput(code, deviceName));
  const showCodeError = $derived(
    Boolean(authValidation.codeError) && (attemptedSubmit || code.trim().length > 0),
  );
  const showNameError = $derived(
    Boolean(authValidation.deviceNameError) && (attemptedSubmit || deviceName.length > 0),
  );
  const canSubmit = $derived(!busy && authValidation.valid);

  function handleSubmit(event: SubmitEvent) {
    event.preventDefault();
    attemptedSubmit = true;
    if (!canSubmit) return;
    void onsubmit({
      code: code.trim(),
      deviceName: deviceName.trim(),
      requestedRole,
    });
  }
</script>

<section class="auth-card" aria-labelledby="work-auth-title">
  <header class="card-head">
    <div class="brand">
      <BrandMark size={26} />
      <span class="brand-label">Rubylight Work</span>
      <Badge tone="neutral">Isolated browser session</Badge>
    </div>
    <div class="head-controls">
      <label class="visually-hidden" for="work-theme-select">Theme</label>
      <select
        id="work-theme-select"
        class="select theme-select"
        value={theme}
        aria-label="Theme"
        onchange={(e) => onthemechange(e.currentTarget.value as WorkTheme)}
      >
        <option value="system">System theme</option>
        <option value="light">Light</option>
        <option value="dark">Dark</option>
      </select>
    </div>
  </header>

  {#if phase === 'auth'}
    <div class="intro">
      <h1 id="work-auth-title">Authorize browser workstation</h1>
      <p>
        Enter an explicit one-time workstation authorization code issued by the PC owner. Grants expire automatically and never reuse admin-console cookies or guest links.
      </p>
    </div>

    {#if error}
      <div class="notice danger" role="alert">
        <Icon name="alert" size={18} />
        <span>{error}</span>
      </div>
    {/if}

    <form class="auth-form" onsubmit={handleSubmit}>
      <div class="field-group">
        <label for={codeId}>Workstation authorization code</label>
        <input
          id={codeId}
          class="input mono"
          type="text"
          autocomplete="one-time-code"
          autocapitalize="off"
          spellcheck="false"
          required
          disabled={busy}
          aria-invalid={showCodeError}
          aria-describedby={codeHintId}
          bind:value={code}
          placeholder="Enter 64-character expiring grant code"
        />
        {#if showCodeError}
          <span id={codeHintId} class="field-error" role="alert">{authValidation.codeError}</span>
        {:else}
          <span id={codeHintId} class="hint">
            Issued specifically for this browser workstation session by the PC owner ({WORK_AUTH_CODE_BYTES} bytes).
          </span>
        {/if}
      </div>

      <div class="field-group">
        <label for={nameId}>Device name</label>
        <input
          id={nameId}
          class="input"
          type="text"
          required
          disabled={busy}
          aria-invalid={showNameError}
          aria-describedby={nameHintId}
          bind:value={deviceName}
          placeholder="Work Laptop Browser"
        />
        {#if showNameError}
          <span id={nameHintId} class="field-error" role="alert">{authValidation.deviceNameError}</span>
        {:else}
          <span id={nameHintId} class="hint">
            Shown on the PC and in the workstation audience list ({authValidation.deviceNameBytes}/{WORK_DEVICE_NAME_MAX_BYTES} UTF-8 bytes).
          </span>
        {/if}
      </div>

      <fieldset class="role-fieldset" disabled={busy}>
        <legend>Requested session role</legend>
        <div class="role-grid">
          <label class="role-choice" class:selected={requestedRole === 'controller'}>
            <input
              type="radio"
              name={roleGroup}
              value="controller"
              checked={requestedRole === 'controller'}
              onchange={() => (requestedRole = 'controller')}
            />
            <span class="role-title">Controller</span>
            <span class="role-desc">Keyboard, pointer and explicitly granted browser integrations.</span>
          </label>
          <label class="role-choice" class:selected={requestedRole === 'viewer'}>
            <input
              type="radio"
              name={roleGroup}
              value="viewer"
              checked={requestedRole === 'viewer'}
              onchange={() => (requestedRole = 'viewer')}
            />
            <span class="role-title">View only</span>
            <span class="role-desc">Watch the shared presentation without input, clipboard or device access.</span>
          </label>
        </div>
      </fieldset>

      <div class="actions">
        <button type="button" class="btn secondary" onclick={onopendiagnostics}>
          <Icon name="info" size={16} />
          Diagnostics
        </button>
        <button type="submit" class="btn primary" disabled={!canSubmit}>
          <Icon name="lock" size={16} />
          {busy ? 'Authorizing…' : 'Authorize and attach'}
        </button>
      </div>
    </form>
  {:else if phase === 'approving'}
    <div class="state-box">
      <h1 id="work-auth-title">Waiting for approval at {hostName || 'the PC'}</h1>
      <p>
        Confirm this workstation attachment on the physical PC. Requests default to Deny and expire automatically.
      </p>
      {#if approvalRemainingSec !== null}
        <Badge tone="warn">Approval window: {formatRemainingGrant(approvalRemainingSec)}</Badge>
      {/if}
      <div class="actions">
        <button type="button" class="btn secondary" onclick={oncancel}>Cancel request</button>
      </div>
    </div>
  {:else if phase === 'connecting'}
    <div class="state-box">
      <h1 id="work-auth-title" role="status">Connecting to workstation…</h1>
      <p>Verifying session generation, permissions and encrypted WebRTC media routes on {hostName || 'this PC'}.</p>
      <div class="actions">
        <button type="button" class="btn secondary" onclick={oncancel}>Cancel</button>
      </div>
    </div>
  {:else if ending}
    <div class="state-box">
      <div class="ending-head">
        <h1 id="work-auth-title">
          {#if ending.unconfirmed}
            Requested — disconnected locally (awaiting host confirmation)
          {:else if ending.workstationPreserved}
            Disconnected from workstation
          {:else}
            Workstation session ended
          {/if}
        </h1>
        <Badge tone={ending.unconfirmed ? 'warn' : ending.workstationPreserved ? 'ok' : 'warn'}>
          {#if ending.unconfirmed}
            Awaiting host confirmation
          {:else if ending.workstationPreserved}
            Work apps preserved
          {:else}
            Session closed
          {/if}
        </Badge>
      </div>
      <p role="status">{ending.message}</p>
      <p class="recovery-step">{ending.recoveryStep}</p>
      <div class="actions">
        <button type="button" class="btn secondary" onclick={onopendiagnostics}>
          <Icon name="info" size={16} />
          Diagnostics
        </button>
        <button type="button" class="btn primary" onclick={onretry}>
          <Icon name="refresh" size={16} />
          {ending.recoverable ? 'Authorize again' : 'Return to sign-in'}
        </button>
      </div>
    </div>
  {/if}
</section>

<style>
  .auth-card {
    display: grid;
    gap: var(--space-5);
    width: min(38rem, 100%);
    padding: var(--space-6);
    border: 1px solid var(--line);
    border-radius: var(--radius-xl);
    background: var(--panel);
    background-image: var(--wash-accent);
    color: var(--ink);
    box-shadow: var(--edge), var(--shadow-raised);
  }
  .card-head {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2) var(--space-3);
    padding-bottom: var(--space-4);
    border-bottom: 1px solid var(--line);
  }
  .brand {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-2);
    min-width: 0;
  }
  .brand-label {
    font-family: var(--font-display);
    font-size: var(--text-md);
    font-weight: var(--weight-bold);
    letter-spacing: var(--tracking-tight);
  }
  .theme-select {
    width: auto;
    min-width: 8rem;
    font-size: var(--text-xs);
    padding-block: var(--space-1-5);
  }
  .intro,
  .state-box {
    display: grid;
    gap: var(--space-2);
  }
  h1 {
    font-size: var(--text-xl);
    letter-spacing: var(--tracking-display);
  }
  .intro p,
  .state-box p {
    font-size: var(--text-sm);
    line-height: var(--leading);
    color: var(--ink-2);
  }
  .recovery-step {
    padding: var(--space-3);
    border: 1px solid var(--line);
    border-radius: var(--radius);
    background: var(--sunken);
    color: var(--ink);
  }
  .ending-head {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
  }
  .auth-form {
    display: grid;
    gap: var(--space-4);
  }
  .field-group {
    display: grid;
    gap: var(--space-1);
  }
  .field-group label {
    font-size: var(--text-sm);
    font-weight: var(--weight-semibold);
    color: var(--ink);
  }
  .hint {
    font-size: var(--text-xs);
    color: var(--muted);
  }
  .field-error {
    font-size: var(--text-xs);
    color: var(--danger);
    font-weight: var(--weight-medium);
    line-height: var(--leading-snug);
  }
  .role-fieldset {
    margin: 0;
    padding: 0;
    border: 0;
    display: grid;
    gap: var(--space-2);
  }
  .role-fieldset legend {
    font-size: var(--text-sm);
    font-weight: var(--weight-semibold);
    color: var(--ink);
    margin-bottom: var(--space-1);
  }
  .role-grid {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(min(210px, 100%), 1fr));
    gap: var(--space-2);
  }
  .role-choice {
    position: relative;
    display: grid;
    gap: var(--space-1);
    padding: var(--space-3) var(--space-4);
    border: 1px solid var(--line);
    border-radius: var(--radius);
    background: var(--sunken);
    cursor: pointer;
    transition:
      border-color var(--duration-fast) var(--ease-standard),
      background-color var(--duration-fast) var(--ease-standard);
  }
  .role-choice:hover:not(.selected) {
    border-color: var(--line-strong);
    background: var(--panel-raised);
  }
  .role-choice.selected {
    border-color: var(--accent);
    background: var(--accent-soft);
    box-shadow: var(--ring-accent);
  }
  @media (max-width: 520px) {
    .auth-card {
      padding: var(--space-4);
      border-radius: var(--radius-lg);
    }
  }
  .role-choice input {
    position: absolute;
    inset: 0;
    opacity: 0;
    margin: 0;
    cursor: pointer;
  }
  .role-choice:has(input:focus-visible) {
    outline: var(--focus-width) solid var(--focus);
    outline-offset: var(--focus-offset);
  }
  .role-title {
    font-size: var(--text-sm);
    font-weight: var(--weight-semibold);
    color: var(--ink);
  }
  .role-desc {
    font-size: var(--text-xs);
    line-height: var(--leading-snug);
    color: var(--ink-2);
  }
  .actions {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: flex-end;
    gap: var(--space-2);
    padding-top: var(--space-2);
    border-top: 1px solid var(--line);
  }
  .btn {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    gap: var(--space-2);
    min-height: var(--control-height);
    padding: var(--space-2) var(--space-4);
    border-radius: var(--radius);
    border: 1px solid var(--line-strong);
    background: var(--panel);
    color: var(--ink);
    font-size: var(--text-sm);
    font-weight: var(--weight-medium);
    cursor: pointer;
  }
  .btn.primary {
    background: var(--accent);
    border-color: var(--accent);
    color: var(--accent-ink);
  }
  .btn.primary:hover:not(:disabled) {
    background: var(--accent-strong);
    border-color: var(--accent-strong);
  }
  .btn.secondary:hover:not(:disabled) {
    background: var(--sunken);
  }
  .btn:disabled {
    background: var(--sunken);
    border-color: var(--line);
    color: var(--muted);
    cursor: not-allowed;
  }
  @media (forced-colors: active) {
    .role-choice.selected {
      outline: 2px solid Highlight;
    }
  }
</style>
