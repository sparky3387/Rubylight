<script lang="ts">
  import Button from '../Button.svelte';
  import Switch from '../settings/Switch.svelte';
  import WorkSection from './WorkSection.svelte';
  import {
    DEFAULT_IDLE_POLICY,
    IDLE_MODE_OPTIONS,
    idlePoliciesEqual,
    idlePolicySummary,
    type WorkstationIdleMode,
    type WorkstationIdlePolicy,
  } from '../../lib/workstations';

  let {
    saved = DEFAULT_IDLE_POLICY,
    draft = $bindable({ ...DEFAULT_IDLE_POLICY }),
    saving = false,
    disabled = false,
    onsave,
    onreset,
  }: {
    saved?: WorkstationIdlePolicy;
    draft?: WorkstationIdlePolicy;
    saving?: boolean;
    disabled?: boolean;
    onsave: (policy: WorkstationIdlePolicy) => Promise<void> | void;
    onreset: () => void;
  } = $props();

  const idPrefix = $props.id();
  const groupName = `${idPrefix}-mode`;
  const timeoutId = `${idPrefix}-timeout`;
  const lockId = `${idPrefix}-lock`;
  const dirty = $derived(!idlePoliciesEqual(saved, draft));

  function setMode(mode: WorkstationIdleMode) {
    draft = {
      ...draft,
      mode,
      timeout_minutes: mode === 'preserve' ? null : (draft.timeout_minutes ?? 30),
    };
  }

  function setTimeoutMinutes(rawValue: string) {
    const parsed = Number(rawValue);
    if (!Number.isFinite(parsed)) return;
    const clamped = Math.min(1440, Math.max(1, Math.round(parsed)));
    draft = { ...draft, timeout_minutes: clamped };
  }

  function handleSubmit(event: SubmitEvent) {
    event.preventDefault();
    if (!dirty || saving || disabled) return;
    void onsave({
      mode: draft.mode,
      timeout_minutes: draft.mode === 'preserve' ? null : (draft.timeout_minutes ?? 30),
      disconnect_on_lock: draft.disconnect_on_lock,
    });
  }
</script>

<WorkSection title="Idle policy" meta={dirty ? 'Unsaved change' : idlePolicySummary(saved)} attention={dirty}>
  <p class="intro">
    Choose what happens after the last device disconnects or stays idle. By default, workstation applications and layout stay preserved indefinitely.
  </p>

  <form class="idle-form" onsubmit={handleSubmit}>
    <fieldset class="mode-fieldset" disabled={saving || disabled}>
      <legend class="visually-hidden">Workstation idle behavior</legend>
      <div class="modes">
        {#each IDLE_MODE_OPTIONS as option (option.id)}
          <label class="mode-card" class:on={draft.mode === option.id} class:locked={saving || disabled}>
            <input
              type="radio"
              name={groupName}
              value={option.id}
              checked={draft.mode === option.id}
              disabled={saving || disabled}
              onchange={() => setMode(option.id)}
            />
            <span class="mode-text">
              <span class="mode-label">
                {option.label}
                {#if option.recommended}<span class="tag">Default</span>{/if}
              </span>
              <span class="mode-hint">{option.hint}</span>
            </span>
          </label>
        {/each}
      </div>
    </fieldset>

    {#if draft.mode !== 'preserve'}
      <div class="timeout-row">
        <label for={timeoutId}>
          {draft.mode === 'auto_detach' ? 'Detach idle attachments after (minutes)' : 'End detached workstation after (minutes)'}
        </label>
        <input
          id={timeoutId}
          class="input num timeout-input"
          type="number"
          inputmode="numeric"
          min="1"
          max="1440"
          step="5"
          disabled={saving || disabled}
          value={draft.timeout_minutes ?? 30}
          oninput={(e) => setTimeoutMinutes(e.currentTarget.value)}
        />
      </div>
    {/if}

    <div class="lock-row">
      <div class="lock-copy">
        <label for={lockId}>Disconnect on PC lock</label>
        <p id="{lockId}-hint" class="lock-hint">
          End remote attachments when the physical PC locks. Rubylight never unlocks Windows and always blocks if session isolation becomes uncertain.
        </p>
      </div>
      <Switch
        id={lockId}
        checked={draft.disconnect_on_lock}
        describedby="{lockId}-hint"
        disabled={saving || disabled}
        onchange={(next) => (draft = { ...draft, disconnect_on_lock: next })}
      />
    </div>

    <div class="footer">
      {#if dirty}
        <p class="note">New policy: <strong>{idlePolicySummary(draft)}</strong></p>
      {/if}
      <div class="buttons">
        <Button size="sm" variant="secondary" disabled={!dirty || saving} onclick={onreset}>
          Reset
        </Button>
        <Button size="sm" variant="primary" type="submit" disabled={!dirty || disabled} busy={saving}>
          Save idle policy
        </Button>
      </div>
    </div>
  </form>
</WorkSection>

<style>
  .intro {
    max-width: 70ch;
    color: var(--ink-2);
    margin-bottom: var(--space-4);
  }
  .idle-form {
    display: grid;
    gap: var(--space-4);
    min-width: 0;
  }
  .mode-fieldset {
    margin: 0;
    padding: 0;
    border: 0;
    min-width: 0;
  }
  .modes {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(min(240px, 100%), 1fr));
    gap: var(--space-3);
  }
  .mode-card {
    position: relative;
    display: grid;
    gap: var(--space-1);
    padding: var(--space-3);
    border: 1px solid var(--line);
    border-radius: var(--radius-lg);
    background: var(--panel);
    cursor: pointer;
    transition:
      border-color var(--duration-fast) var(--ease-standard),
      background-color var(--duration-fast) var(--ease-standard);
  }
  .mode-card:hover:not(.locked) {
    border-color: var(--line-strong);
  }
  .mode-card.on {
    border-color: var(--accent);
    background: var(--accent-soft);
  }
  .mode-card.locked {
    cursor: default;
    opacity: 0.72;
  }
  .mode-card input {
    position: absolute;
    inset: 0;
    width: 100%;
    height: 100%;
    margin: 0;
    opacity: 0;
    cursor: inherit;
  }
  .mode-card:has(input:focus-visible) {
    outline: var(--focus-width) solid var(--focus);
    outline-offset: var(--focus-offset);
  }
  .mode-text {
    display: grid;
    gap: var(--space-1);
  }
  .mode-label {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-2);
    font-size: var(--text-sm);
    font-weight: var(--weight-semibold);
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
  .mode-hint {
    font-size: var(--text-sm);
    line-height: var(--leading-snug);
    color: var(--ink-2);
  }
  .timeout-row {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2) var(--space-4);
    padding: var(--space-3);
    border: 1px solid var(--line);
    border-radius: var(--radius);
    background: var(--sunken);
  }
  .timeout-row label {
    font-size: var(--text-sm);
    font-weight: var(--weight-medium);
    color: var(--ink);
  }
  .timeout-input {
    max-width: 10rem;
  }
  .lock-row {
    display: flex;
    align-items: flex-start;
    justify-content: space-between;
    gap: var(--space-4);
    padding: var(--space-3);
    border: 1px solid var(--line);
    border-radius: var(--radius);
    background: var(--panel);
  }
  .lock-copy {
    display: grid;
    gap: var(--space-1);
    min-width: 0;
  }
  .lock-copy label {
    font-size: var(--text-sm);
    font-weight: var(--weight-semibold);
    color: var(--ink);
  }
  .lock-hint {
    font-size: var(--text-xs);
    line-height: var(--leading-snug);
    color: var(--muted);
    max-width: 64ch;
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
    font-size: var(--text-sm);
    color: var(--muted);
  }
  .note strong {
    color: var(--ink);
  }
  .buttons {
    margin-inline-start: auto;
    display: flex;
    flex-wrap: wrap;
    gap: var(--space-2);
  }
  @media (forced-colors: active) {
    .mode-card.on {
      outline: 2px solid Highlight;
    }
  }
</style>
