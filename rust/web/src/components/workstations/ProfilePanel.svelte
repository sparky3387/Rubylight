<script lang="ts">
  import WorkSection from './WorkSection.svelte';
  import Button from '../Button.svelte';
  import Icon, { type IconName } from '../Icon.svelte';
  import {
    DEFAULT_CUSTOM_PROFILE,
    DEFAULT_PROFILE_CAPABILITIES,
    PROFILE_OPTIONS,
    customProfilesEqual,
    normalizeCustomProfile,
    profileLabel,
    type WorkstationCustomProfile,
    type WorkstationProfile,
    type WorkstationProfileCapabilities,
  } from '../../lib/workstations';

  let {
    saved,
    draft = $bindable(),
    savedCustom = DEFAULT_CUSTOM_PROFILE,
    customDraft = $bindable({ ...DEFAULT_CUSTOM_PROFILE }),
    capabilities = DEFAULT_PROFILE_CAPABILITIES,
    enabled = false,
    saving = false,
    disabled = false,
    onsave,
    onreset,
  }: {
    saved: WorkstationProfile;
    draft: WorkstationProfile;
    savedCustom?: WorkstationCustomProfile;
    customDraft?: WorkstationCustomProfile;
    capabilities?: WorkstationProfileCapabilities;
    enabled?: boolean;
    saving?: boolean;
    disabled?: boolean;
    onsave: (profile: WorkstationProfile, custom?: WorkstationCustomProfile) => Promise<void> | void;
    onreset: () => void;
  } = $props();

  const idPrefix = $props.id();
  const groupName = `${idPrefix}-profile`;
  const fieldPrefix = `${idPrefix}-custom`;
  const customDirty = $derived(draft === 'custom' && !customProfilesEqual(customDraft, savedCustom));
  const customSupported = $derived(enabled || capabilities != null || saved === 'custom');
  const availableOptions = $derived(
    customSupported ? PROFILE_OPTIONS : PROFILE_OPTIONS.filter((option) => option.id !== 'custom'),
  );
  const dirty = $derived(draft !== saved || (customSupported && customDirty));

  const ICONS: Record<WorkstationProfile, IconName> = {
    balanced: 'settings',
    protect_local_gaming: 'gamepad',
    workstation_priority: 'monitor',
    custom: 'stats',
  };

  function updateCustomField(key: keyof WorkstationCustomProfile, rawValue: string) {
    const trimmed = rawValue.trim();
    const parsed = trimmed === '' ? null : Number(trimmed);
    const next = normalizeCustomProfile({
      ...customDraft,
      [key]: parsed !== null && Number.isFinite(parsed) ? parsed : null,
    });
    customDraft = next;
  }

  function handleSubmit(event: SubmitEvent) {
    event.preventDefault();
    if (!dirty || saving || disabled) return;
    void onsave(draft, draft === 'custom' ? normalizeCustomProfile(customDraft) : undefined);
  }
</script>

<WorkSection title="Resource preference" meta={dirty ? 'Unsaved change' : profileLabel(saved)} attention={dirty}>
  <p class="intro">
    {#if enabled}
      Choose how the workstation shares this PC with local games. Limits apply only to the workstation and never use a global game limiter.
    {:else}
      Choose how a future Work session shares this PC with local games. Saving this preference has no effect while Work streaming is unavailable.
    {/if}
  </p>

  <form class="profile-form" onsubmit={handleSubmit}>
    <fieldset class="profile-fieldset" disabled={saving || disabled}>
      <legend class="visually-hidden">Future workstation resource profile</legend>
      <div class="choices">
        {#each availableOptions as option (option.id)}
          <label class="choice" class:on={draft === option.id} class:locked={saving || disabled}>
            <input
              type="radio"
              name={groupName}
              value={option.id}
              checked={draft === option.id}
              disabled={saving || disabled}
              onchange={() => (draft = option.id)}
            />
            <span class="well" aria-hidden="true">
              <Icon name={ICONS[option.id]} size={20} />
            </span>
            <span class="text">
              <span class="label">
                {option.label}
                {#if option.recommended}<span class="tag">Default</span>{/if}
              </span>
              <span class="hint">{option.hint}</span>
            </span>
            <span class="tick" aria-hidden="true">
              <Icon name="check" size={14} />
            </span>
          </label>
        {/each}
      </div>
    </fieldset>

    {#if draft === 'custom'}
      <fieldset class="custom-panel" disabled={saving || disabled}>
        <legend>Custom workstation limits</legend>
        <p class="custom-note">
          Only controls enforced by this host’s workstation provider are shown. Leave a field blank for automatic scaling; global game limiters and physical display settings are never changed.
        </p>
        <div class="custom-grid">
          {#if capabilities.cpu_percent}
            <div class="limit-field">
              <label for="{fieldPrefix}-cpu">CPU budget (%)</label>
              <input
                id="{fieldPrefix}-cpu"
                class="input num"
                type="number"
                inputmode="numeric"
                min={capabilities.cpu_percent.min}
                max={capabilities.cpu_percent.max}
                step={capabilities.cpu_percent.step}
                placeholder={`Auto (${capabilities.cpu_percent.default ?? capabilities.cpu_percent.max}%)`}
                value={customDraft.cpu_percent ?? ''}
                oninput={(e) => updateCustomField('cpu_percent', e.currentTarget.value)}
              />
              <span class="range-hint">{capabilities.cpu_percent.min}–{capabilities.cpu_percent.max}% of workstation CPU allocation</span>
            </div>
          {/if}

          {#if capabilities.bandwidth_mbps}
            <div class="limit-field">
              <label for="{fieldPrefix}-bw">Bandwidth ceiling (Mbps)</label>
              <input
                id="{fieldPrefix}-bw"
                class="input num"
                type="number"
                inputmode="numeric"
                min={capabilities.bandwidth_mbps.min}
                max={capabilities.bandwidth_mbps.max}
                step={capabilities.bandwidth_mbps.step}
                placeholder={`Auto (${capabilities.bandwidth_mbps.default ?? 30} Mbps)`}
                value={customDraft.bandwidth_mbps ?? ''}
                oninput={(e) => updateCustomField('bandwidth_mbps', e.currentTarget.value)}
              />
              <span class="range-hint">{capabilities.bandwidth_mbps.min}–{capabilities.bandwidth_mbps.max} Mbps for workstation streams</span>
            </div>
          {/if}

          {#if capabilities.max_fps}
            <div class="limit-field">
              <label for="{fieldPrefix}-fps">Maximum frame rate (FPS)</label>
              <input
                id="{fieldPrefix}-fps"
                class="input num"
                type="number"
                inputmode="numeric"
                min={capabilities.max_fps.min}
                max={capabilities.max_fps.max}
                step={capabilities.max_fps.step}
                placeholder={`Auto (${capabilities.max_fps.default ?? 60} fps)`}
                value={customDraft.max_fps ?? ''}
                oninput={(e) => updateCustomField('max_fps', e.currentTarget.value)}
              />
              <span class="range-hint">{capabilities.max_fps.min}–{capabilities.max_fps.max} fps workstation capture cap</span>
            </div>
          {/if}

          {#if capabilities.gpu_limit_supported && capabilities.gpu_limit_percent}
            <div class="limit-field">
              <label for="{fieldPrefix}-gpu">Workstation GPU budget (%)</label>
              <input
                id="{fieldPrefix}-gpu"
                class="input num"
                type="number"
                inputmode="numeric"
                min={capabilities.gpu_limit_percent.min}
                max={capabilities.gpu_limit_percent.max}
                step={capabilities.gpu_limit_percent.step}
                placeholder={`Auto (${capabilities.gpu_limit_percent.default ?? capabilities.gpu_limit_percent.max}%)`}
                value={customDraft.gpu_limit_percent ?? ''}
                oninput={(e) => updateCustomField('gpu_limit_percent', e.currentTarget.value)}
              />
              <span class="range-hint">{capabilities.gpu_limit_percent.min}–{capabilities.gpu_limit_percent.max}% provider-enforced workstation GPU cap</span>
            </div>
          {/if}
        </div>

        {#if !capabilities.gpu_limit_supported}
          <p class="unsupported-note">
            GPU cap unavailable: {capabilities.gpu_limit_reason || 'This host does not expose a workstation-scoped GPU limit control.'}
          </p>
        {/if}
      </fieldset>
    {/if}

    <div class="footer">
      {#if dirty}
        <p class="note">
          {#if draft !== saved}
            Change from <strong>{profileLabel(saved)}</strong> to <strong>{profileLabel(draft)}</strong> when saved.
          {:else}
            Updated custom workstation limits will apply when saved.
          {/if}
        </p>
      {/if}
      <div class="buttons">
        <Button size="sm" variant="secondary" disabled={!dirty || saving} onclick={onreset}>
          Reset
        </Button>
        <Button size="sm" variant="primary" type="submit" disabled={!dirty || disabled} busy={saving}>
          Save preference
        </Button>
      </div>
    </div>
  </form>
</WorkSection>

<style>
  .intro { max-width: 70ch; color: var(--ink-2); margin-bottom: var(--space-4); }
  .profile-form {
    display: grid;
    gap: var(--space-4);
    min-width: 0;
  }
  .profile-fieldset {
    margin: 0;
    padding: 0;
    border: 0;
    min-width: 0;
  }
  .choices {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(min(260px, 100%), 1fr));
    gap: var(--space-3);
  }
  .choice {
    position: relative;
    display: grid;
    grid-template-columns: auto minmax(0, 1fr) auto;
    align-items: start;
    gap: var(--space-3);
    padding: var(--space-3);
    border: 1px solid var(--line);
    border-radius: var(--radius-lg);
    background: var(--panel);
    cursor: pointer;
    transition:
      border-color var(--duration-fast) var(--ease-standard),
      background-color var(--duration-fast) var(--ease-standard);
  }
  .choice:hover:not(.locked) {
    border-color: var(--line-strong);
  }
  .choice.on {
    border-color: var(--accent);
    background: var(--accent-soft);
  }
  .choice.locked {
    cursor: default;
    opacity: 0.72;
  }
  .choice input {
    position: absolute;
    inset: 0;
    width: 100%;
    height: 100%;
    margin: 0;
    opacity: 0;
    cursor: inherit;
  }
  .choice:has(input:focus-visible) {
    outline: var(--focus-width) solid var(--focus);
    outline-offset: var(--focus-offset);
  }
  .well {
    display: grid;
    place-items: center;
    width: 32px;
    height: 32px;
    border: 1px solid var(--line);
    border-radius: var(--radius);
    background: var(--sunken);
    color: var(--ink-2);
  }
  .on .well {
    border-color: var(--accent);
    background: var(--accent);
    color: var(--accent-ink);
  }
  .text {
    display: grid;
    gap: var(--space-1);
    min-width: 0;
  }
  .label {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-1) var(--space-2);
    font-weight: var(--weight-semibold);
    font-size: var(--text-sm);
    color: var(--ink);
  }
  .tag {
    padding: 1px var(--space-2);
    border: 1px solid var(--ok-line);
    border-radius: var(--radius-pill);
    background: var(--ok-soft);
    color: var(--ok);
    font-size: var(--text-xs);
    font-weight: var(--weight-medium);
  }
  .hint {
    color: var(--ink-2);
    font-size: var(--text-sm);
    line-height: var(--leading-snug);
  }
  .tick {
    display: grid;
    place-items: center;
    width: 22px;
    height: 22px;
    border: 1px solid var(--line-strong);
    border-radius: 50%;
    background: var(--field);
    color: transparent;
  }
  .on .tick {
    border-color: var(--accent);
    background: var(--accent);
    color: var(--accent-ink);
  }
  .footer {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-3) var(--space-4);
    padding-top: var(--space-3);
    border-top: 1px solid var(--line);
  }
  .note {
    max-width: 70ch;
    font-size: var(--text-sm);
    line-height: var(--leading-snug);
    color: var(--muted);
  }
  .note strong {
    color: var(--ink);
    font-weight: var(--weight-semibold);
  }
  .buttons {
    margin-inline-start: auto;
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-2);
  }
  .custom-panel {
    margin: 0;
    padding: var(--space-4);
    border: 1px solid var(--line);
    border-radius: var(--radius-lg);
    background: var(--sunken);
    display: grid;
    gap: var(--space-3);
    min-width: 0;
  }
  .custom-panel legend {
    font-weight: var(--weight-semibold);
    font-size: var(--text-sm);
    color: var(--ink);
    padding-inline: var(--space-1);
  }
  .custom-note,
  .unsupported-note {
    font-size: var(--text-xs);
    line-height: var(--leading-snug);
    color: var(--ink-2);
    max-width: 72ch;
  }
  .unsupported-note {
    padding: var(--space-2) var(--space-3);
    border: 1px solid var(--line);
    border-radius: var(--radius-sm);
    background: var(--panel);
    color: var(--muted);
  }
  .custom-grid {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(min(210px, 100%), 1fr));
    gap: var(--space-3);
  }
  .limit-field {
    display: grid;
    gap: var(--space-1);
    min-width: 0;
  }
  .limit-field label {
    font-size: var(--text-sm);
    font-weight: var(--weight-medium);
    color: var(--ink);
  }
  .range-hint {
    font-size: var(--text-xs);
    color: var(--muted);
    line-height: var(--leading-snug);
  }
  @media (forced-colors: active) {
    .choice.on {
      outline: 2px solid Highlight;
    }
  }
</style>
