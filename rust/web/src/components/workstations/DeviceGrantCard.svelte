<script lang="ts">
  import Badge from '../Badge.svelte';
  import Banner from '../Banner.svelte';
  import Button from '../Button.svelte';
  import Toggle from '../Toggle.svelte';
  import {
    EMPTY_GRANT,
    GRANT_GROUPS,
    GRANT_META,
    canToggleGrantField,
    deviceDisplayName,
    diffGrants,
    extraGrantSummary,
    grantAccessLevel,
    grantAllowedForDevice,
    grantsEqual,
    hasAnyGrant,
    normalizeGrant,
    requiresGrantConfirmation,
    setGrantField,
    type GrantKey,
    type WorkstationDevice,
    type WorkstationGrant,
  } from '../../lib/workstations';

  let {
    device,
    draft,
    open = false,
    primary = false,
    temporaryApproval = false,
    saving = false,
    disabled = false,
    ontoggleopen,
    ondraftchange,
    onreset,
    onsave,
  }: {
    device: WorkstationDevice;
    draft: WorkstationGrant;
    open?: boolean;
    primary?: boolean;
    temporaryApproval?: boolean;
    saving?: boolean;
    disabled?: boolean;
    ontoggleopen: () => void;
    ondraftchange: (next: WorkstationGrant) => void;
    onreset: () => void;
    onsave: (next: WorkstationGrant) => Promise<void> | void;
  } = $props();

  const panelId = $props.id();
  const displayName = $derived(deviceDisplayName(device.name));
  const initial = $derived([...displayName][0]?.toLocaleUpperCase() ?? '?');
  const saved = $derived(normalizeGrant(device.grant));
  const currentDraft = $derived(normalizeGrant(draft));
  const savedLevel = $derived(grantAccessLevel(saved));
  const extraSummary = $derived(extraGrantSummary(saved));
  const dirty = $derived(!grantsEqual(saved, currentDraft));
  const diff = $derived(diffGrants(saved, currentDraft));
  const needsConfirm = $derived(requiresGrantConfirmation(diff));
  const allowed = $derived(grantAllowedForDevice(device.enabled, saved, currentDraft));
  const readOnlyDisabled = $derived(!device.enabled && !hasAnyGrant(saved));

  function updateField(key: GrantKey, nextValue: boolean) {
    if (saving || disabled) return;
    if (nextValue && !canToggleGrantField(device.enabled, saved, currentDraft, key)) return;
    const next = setGrantField(currentDraft, key, nextValue);
    if (!grantAllowedForDevice(device.enabled, saved, next)) return;
    ondraftchange(next);
  }

  function clearDraft() {
    if (saving || disabled) return;
    ondraftchange({ ...EMPTY_GRANT });
  }

  function handleSubmit(event: SubmitEvent) {
    event.preventDefault();
    if (!dirty || saving || disabled || !allowed) return;
    void onsave(currentDraft);
  }

  function hintFor(key: GrantKey): string {
    const meta = GRANT_META[key];
    if (!device.enabled && !saved[key]) {
      return 'Disabled devices cannot acquire workstation rights.';
    }
    if (meta.requires === 'view' && !currentDraft.view) {
      return 'Requires View workstation.';
    }
    if (meta.requires === 'control' && !currentDraft.control) {
      return 'Requires Control workstation.';
    }
    return meta.hint;
  }
</script>

{#snippet fields(keys: readonly GrantKey[])}
  <div class="toggles">
    {#each keys as key (key)}
      {@const meta = GRANT_META[key]}
      {@const canToggle = !saving && !disabled && canToggleGrantField(device.enabled, saved, currentDraft, key)}
      <div class="grant-row">
        <Toggle
          label={meta.label}
          hint={hintFor(key)}
          checked={currentDraft[key]}
          disabled={!canToggle}
          onchange={(next) => updateField(key, next)}
        />
        {#if meta.sensitive === 'internet' && currentDraft.view}
          <Badge tone="warn">Internet</Badge>
        {:else if meta.sensitive === 'sensitive'}
          <Badge tone="warn">Sensitive</Badge>
        {/if}
      </div>
    {/each}
  </div>
{/snippet}

<li class="device-item" class:open>
  <div class="device-head">
    <span class="avatar" class:granted={savedLevel !== 'none'} aria-hidden="true">{initial}</span>

    <div class="identity">
      <div class="title-row">
        <h3 class="name"><bdi>{displayName}</bdi></h3>
        {#if !device.enabled}
          <Badge tone="warn">Disabled</Badge>
        {/if}
        {#if savedLevel === 'control'}
          <Badge tone="accent">Control</Badge>
        {:else if savedLevel === 'view'}
          <Badge tone="ok">View only</Badge>
        {:else}
          <Badge tone="neutral">No access</Badge>
        {/if}
        {#if saved.wan}
          <Badge tone="warn">Internet</Badge>
        {/if}
        {#if saved.require_approval}
          <Badge tone="neutral">Approval required</Badge>
        {:else if saved.view && temporaryApproval}
          <Badge tone="neutral">Approval until restart</Badge>
        {:else if saved.view}
          <Badge tone="warn">No local approval</Badge>
        {/if}
        {#if dirty}
          <Badge tone="warn">Unsaved changes</Badge>
        {/if}
      </div>

      {#if !device.enabled}
        <p class="summary">{saved.view ? 'Disabled in Devices. You can still remove saved access.' : 'Enable this device in Devices to grant Work access.'}</p>
      {:else if extraSummary}
        <p class="summary">Additional permissions include {extraSummary}.</p>
      {:else if saved.view}
        <p class="summary">{saved.wan ? 'Internet access allowed.' : 'Local network only.'} No data, peripheral or terminal access.</p>
      {/if}
    </div>

    <div class="head-actions">
      {#if readOnlyDisabled && !open}
        <Button size="sm" href="/devices?view=paired" icon="devices">Open Devices</Button>
      {:else}
        <Button
          size="sm"
          variant={primary && !open && !disabled ? 'primary' : 'secondary'}
          icon={open ? 'x' : 'key'}
          expanded={open}
          controls={open ? panelId : undefined}
          onclick={ontoggleopen}
        >
          {open ? 'Close' : disabled ? 'Review access' : 'Edit access'}<span class="visually-hidden"> for {displayName}</span>
        </Button>
      {/if}
    </div>
  </div>

  {#if open}
    <form id={panelId} class="grant-form" onsubmit={handleSubmit} aria-label="Workstation access for {displayName}">
      {#if !device.enabled}
        <Banner tone="warn" title="Device is disabled">
          {#snippet actions()}<Button size="sm" href="/devices?view=paired">Open Devices</Button>{/snippet}
          {#if hasAnyGrant(saved)}
            This device is disabled in Devices and cannot acquire new rights. You can still revoke existing rights below.
          {:else}
            This device is disabled in Devices and cannot acquire workstation rights until it is enabled again.
          {/if}
        </Banner>
      {/if}

      {#if !readOnlyDisabled}
        <p class="trust-note">
          Work uses your signed-in Windows account. Only allow devices you trust. Saving access won’t start a session.
        </p>

        {#each GRANT_GROUPS as group (group.id)}
          {#if group.id === 'access'}
            <fieldset class="base-access">
              <legend>{group.title}</legend>
              {@render fields(group.keys)}
            </fieldset>
          {:else if currentDraft.control}
            {@const count = group.keys.filter((key) => currentDraft[key]).length}
            <details class="optional">
              <summary>{group.title} <span>{count} allowed</span></summary>
              {@render fields(group.keys)}
            </details>
          {/if}
        {/each}
        {#if !currentDraft.control}
          <p class="prerequisites">
            Control workstation is required to share files, clipboard, notifications, audio, peripherals or terminal access.
          </p>
        {/if}
      {/if}

      {#if dirty}
        <div class="review" role="region" aria-label="Changes review for {displayName}">
          <div class="review-head">
            <span class="eyebrow">Changes review</span>
            {#if needsConfirm}
              <Badge tone="warn">Confirmation required</Badge>
            {/if}
          </div>

          <div class="diff-columns">
            {#if diff.added.length > 0}
              <div class="diff-block">
                <p class="diff-title added">Granting ({diff.added.length})</p>
                <ul class="diff-list">
                  {#each diff.added as key (key)}
                    <li>
                      <span class="marker added" aria-hidden="true">+</span>
                      <span>{GRANT_META[key].label}</span>
                      {#if GRANT_META[key].sensitive === 'internet'}
                        <Badge tone="warn">Internet</Badge>
                      {:else if GRANT_META[key].sensitive === 'sensitive'}
                        <Badge tone="warn">Sensitive</Badge>
                      {/if}
                    </li>
                  {/each}
                </ul>
              </div>
            {/if}

            {#if diff.removed.length > 0}
              <div class="diff-block">
                <p class="diff-title removed">Revoking ({diff.removed.length})</p>
                <ul class="diff-list">
                  {#each diff.removed as key (key)}
                    <li>
                      <span class="marker removed" aria-hidden="true">−</span>
                      <span>{GRANT_META[key].label}</span>
                    </li>
                  {/each}
                </ul>
              </div>
            {/if}
          </div>

          {#if diff.approval === 'unattended'}
            <p class="review-note">{temporaryApproval ? 'After Rubylight restarts, this device can connect without approval when Work is available.' : 'When Work is available, this device can connect without approval at this PC.'}</p>
          {:else if diff.approval === 'required'}
            <p class="review-note">Someone at this PC must approve each connection.</p>
          {/if}
          {#if needsConfirm && diff.sensitiveAdded.length > 0}
            <p class="review-note">
              Review sensitive permissions and internet access before you confirm.
            </p>
          {/if}
        </div>
      {/if}

      {#if !readOnlyDisabled}
        <div class="form-footer">
          <div class="footer-left">
            {#if hasAnyGrant(currentDraft)}
              <Button
                size="sm"
                variant="danger"
                disabled={saving || disabled}
                onclick={clearDraft}
              >
                Clear all rights
              </Button>
            {/if}
          </div>
          <div class="footer-right">
            <Button size="sm" variant="secondary" disabled={!dirty || saving} onclick={onreset}>
              Reset
            </Button>
            <Button
              size="sm"
              variant="primary"
              type="submit"
              disabled={!dirty || disabled || !allowed}
              busy={saving}
            >
              Save access
            </Button>
          </div>
        </div>
      {/if}
    </form>
  {/if}
</li>

<style>
  .device-item {
    container-type: inline-size;
    border-bottom: 1px solid var(--line);
  }
  .device-item:last-child {
    border-bottom: 0;
  }
  .device-head {
    display: grid;
    grid-template-columns: auto minmax(0, 1fr) auto;
    align-items: center;
    gap: var(--space-3) var(--space-4);
    padding-block: var(--space-4);
  }
  .open .device-head {
    border-bottom: 1px solid var(--line);
  }
  .avatar {
    display: grid;
    place-items: center;
    width: max(40px, 1.4em);
    height: max(40px, 1.4em);
    line-height: 1;
    border-radius: var(--radius);
    border: 1px solid var(--line);
    background: var(--sunken);
    color: var(--ink-2);
    font-family: var(--font-display);
    font-weight: var(--weight-bold);
    font-size: var(--text-md);
  }
  .avatar.granted {
    border-color: var(--accent-line);
    background: var(--accent-soft);
    color: var(--accent-text);
  }
  .identity {
    display: grid;
    gap: var(--space-1);
    min-width: 0;
  }
  .title-row {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-1-5) var(--space-2);
    min-width: 0;
  }
  .name {
    font-size: var(--text);
    font-weight: var(--weight-semibold);
    color: var(--ink);
    min-width: 0;
    overflow-wrap: anywhere;
  }
  .summary {
    max-width: 70ch;
    font-size: var(--text-sm);
    line-height: var(--leading-snug);
    color: var(--muted);
  }
  .head-actions {
    display: flex;
    align-items: center;
    justify-content: flex-end;
    gap: var(--space-2);
  }
  .grant-form {
    display: grid;
    gap: var(--space-3);
    animation: console-fade var(--duration-base) var(--ease-enter);
    padding-block: var(--space-4);
    min-width: 0;
  }
  .trust-note, .prerequisites {
    max-width: 76ch;
    font-size: var(--text-sm);
    line-height: var(--leading-snug);
    color: var(--ink-2);
  }
  .base-access {
    margin: 0;
    padding: 0;
    border: 0;
    min-width: 0;
  }
  legend {
    font-weight: var(--weight-semibold);
    padding: var(--space-2) 0;
  }
  .optional { border-top: 1px solid var(--line); }
  .optional summary {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    font-weight: var(--weight-semibold);
  }
  .optional summary span {
    margin-inline-start: auto;
    font-size: var(--text-xs);
    font-weight: var(--weight-regular);
    color: var(--muted);
  }
  .optional summary::after { margin-inline-end: var(--space-2); flex: none; }
  .optional summary:hover { color: var(--accent-text); }
  .toggles {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(min(100%, 22rem), 1fr));
    gap: var(--space-4) var(--space-6);
  }
  .optional .toggles { padding-block: var(--space-2); }
  .grant-row :global(.toggle.disabled) { opacity: 1; color: var(--muted); }
  .grant-row :global(.toggle.disabled .track) { opacity: .6; }
  .grant-row {
    display: flex;
    align-items: flex-start;
    justify-content: space-between;
    gap: var(--space-2);
    min-width: 0;
  }
  .grant-row > :global(.toggle) {
    flex: 1 1 auto;
    min-width: 0;
  }
  .grant-row > :global(.badge) {
    margin-top: var(--space-2);
    flex: none;
  }
  .review {
    display: grid;
    gap: var(--space-3);
    padding: var(--space-4);
    border: 1px solid var(--line-strong);
    border-radius: var(--radius);
    background: var(--panel);
  }
  .review-head {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
  }
  .diff-columns {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(min(220px, 100%), 1fr));
    gap: var(--space-3) var(--space-5);
  }
  .diff-block {
    display: grid;
    gap: var(--space-2);
    align-content: start;
    min-width: 0;
  }
  .diff-title {
    font-size: var(--text-xs);
    font-weight: var(--weight-semibold);
    letter-spacing: var(--tracking-label);
    text-transform: uppercase;
  }
  .diff-title.added {
    color: var(--ok);
  }
  .diff-title.removed {
    color: var(--danger);
  }
  .diff-list {
    list-style: none;
    margin: 0;
    padding: 0;
    display: grid;
    gap: var(--space-1-5);
  }
  .diff-list li {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-2);
    font-size: var(--text-sm);
    color: var(--ink);
  }
  .marker {
    display: inline-grid;
    place-items: center;
    width: 18px;
    height: 18px;
    border-radius: var(--radius-xs);
    font-family: var(--mono);
    font-size: var(--text-xs);
    font-weight: var(--weight-bold);
    flex: none;
  }
  .marker.added {
    background: var(--ok-soft);
    color: var(--ok);
    border: 1px solid var(--ok-line);
  }
  .marker.removed {
    background: var(--danger-soft);
    color: var(--danger);
    border: 1px solid var(--danger-line);
  }
  .review-note {
    font-size: var(--text-xs);
    line-height: var(--leading-snug);
    color: var(--warn);
  }
  .form-footer {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-3);
    padding-top: var(--space-3);
    border-top: 1px solid var(--line);
  }
  .footer-left,
  .footer-right {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-2);
  }
  @container (max-width: 480px) {
    .device-head {
      grid-template-columns: auto minmax(0, 1fr);
      gap: var(--space-3);
    }
    .head-actions {
      grid-column: 1 / -1;
      justify-content: stretch;
    }
    .head-actions :global(.button) { width: 100%; }
    .grant-row { flex-wrap: wrap; }
    .grant-row > :global(.badge) { margin-top: 0; margin-inline-start: calc(40px + var(--space-3)); }
    .optional summary { flex-wrap: wrap; }
  }
</style>
