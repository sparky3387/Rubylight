<script lang="ts">
  import Badge from '../components/Badge.svelte';
  import Icon from '../components/Icon.svelte';
  import type { WorkAudienceMember } from '../lib/webrtc/work';

  let {
    audience,
    canManage = false,
    sharingDesktop = false,
    onremove,
    onrevoke,
    onclose,
  }: {
    audience: WorkAudienceMember[];
    canManage?: boolean;
    sharingDesktop?: boolean;
    onremove: (member: WorkAudienceMember) => void;
    onrevoke: (member: WorkAudienceMember) => void;
    onclose: () => void;
  } = $props();

  const controller = $derived(audience.find((m) => m.role === 'controller') ?? null);
  const viewers = $derived(audience.filter((m) => m.role === 'viewer'));
</script>

<aside class="audience-panel" aria-labelledby="work-audience-title">
  <header class="panel-head">
    <div>
      <h2 id="work-audience-title">Audience and control</h2>
      <p class="sub">One remote controller at a time. Viewers never receive input, clipboard or device rights.</p>
    </div>
    <button type="button" class="close-btn" aria-label="Close audience panel" onclick={onclose}>
      <Icon name="x" size={16} />
    </button>
  </header>

  {#if sharingDesktop && viewers.length > 0}
    <div class="notice warn" role="status">
      <Icon name="alert" size={16} />
      <span>Full workstation desktop is currently shared with {viewers.length} {viewers.length === 1 ? 'viewer' : 'viewers'}. Sensitive prompts are hidden automatically.</span>
    </div>
  {/if}

  <div class="section">
    <h3>Active controller</h3>
    {#if controller}
      <div class="member-card">
        <div class="member-info">
          <bdi class="member-name">{controller.name}</bdi>
          <div class="tags">
            <Badge tone="accent">Controller</Badge>
            {#if controller.path === 'lan'}
              <Badge tone="neutral">Local network</Badge>
            {:else if controller.path === 'wan'}
              <Badge tone="warn">Internet</Badge>
            {/if}
          </div>
        </div>
      </div>
    {:else}
      <p class="empty">No active remote controller is attached.</p>
    {/if}
  </div>

  <div class="section">
    <h3>Viewers ({viewers.length})</h3>
    {#if viewers.length === 0}
      <p class="empty">No viewers are currently watching this presentation.</p>
    {:else}
      <ul class="viewer-list">
        {#each viewers as viewer (viewer.id)}
          <li class="member-card">
            <div class="member-info">
              <bdi class="member-name">{viewer.name}</bdi>
              <div class="tags">
                <Badge tone="neutral">View only</Badge>
                {#if viewer.path === 'lan'}
                  <Badge tone="neutral">Local network</Badge>
                {:else if viewer.path === 'wan'}
                  <Badge tone="warn">Internet</Badge>
                {/if}
              </div>
              {#if viewer.presentationLabel}
                <span class="scope">Viewing: {viewer.presentationLabel}</span>
              {/if}
            </div>
            {#if canManage}
              <div class="member-actions">
                <button type="button" class="action-btn" onclick={() => onremove(viewer)}>Remove</button>
                <button type="button" class="action-btn danger" onclick={() => onrevoke(viewer)}>Revoke</button>
              </div>
            {/if}
          </li>
        {/each}
      </ul>
    {/if}
  </div>
</aside>

<style>
  /* Opaque neutral panel with fine divider; no stream-time blur. */
  .audience-panel {
    display: grid;
    gap: var(--space-4);
    align-content: start;
    width: min(24rem, 100%);
    padding: var(--space-4);
    border: 1px solid var(--line);
    border-radius: var(--radius-lg);
    background: var(--panel);
    color: var(--ink);
    box-shadow: var(--edge), var(--shadow-raised);
  }
  .panel-head {
    display: flex;
    align-items: flex-start;
    justify-content: space-between;
    gap: var(--space-3);
    padding-bottom: var(--space-3);
    border-bottom: 1px solid var(--line);
  }
  h2 {
    font-size: var(--text-md);
  }
  .sub {
    margin-top: var(--space-1);
    font-size: var(--text-xs);
    line-height: var(--leading-snug);
    color: var(--muted);
  }
  .close-btn {
    display: grid;
    place-items: center;
    border: 1px solid var(--line);
    border-radius: var(--radius-sm);
    background: var(--panel-raised);
    color: var(--ink);
    cursor: pointer;
  }
  .close-btn:hover {
    background: var(--sunken);
  }
  .section {
    display: grid;
    gap: var(--space-2);
  }
  h3 {
    font-size: var(--text-xs);
    text-transform: uppercase;
    letter-spacing: var(--tracking-label);
    color: var(--muted);
  }
  .empty {
    font-size: var(--text-sm);
    color: var(--muted);
  }
  .viewer-list {
    list-style: none;
    margin: 0;
    padding: 0;
    display: grid;
    gap: var(--space-2);
  }
  .member-card {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    padding: var(--space-3);
    border: 1px solid var(--line);
    border-radius: var(--radius);
    background: var(--sunken);
  }
  .member-info {
    display: grid;
    gap: var(--space-1);
    min-width: 0;
  }
  .member-name {
    font-size: var(--text-sm);
    font-weight: var(--weight-semibold);
    color: var(--ink);
    overflow-wrap: anywhere;
  }
  .tags {
    display: flex;
    flex-wrap: wrap;
    gap: var(--space-1);
  }
  .scope {
    font-size: var(--text-xs);
    color: var(--muted);
  }
  .member-actions {
    display: flex;
    flex-wrap: wrap;
    gap: var(--space-1-5);
  }
  .action-btn {
    min-height: var(--control-height);
    padding: var(--space-1-5) var(--space-3);
    border: 1px solid var(--line-strong);
    border-radius: var(--radius-sm);
    background: var(--panel);
    color: var(--ink);
    font-size: var(--text-xs);
    font-weight: var(--weight-medium);
    cursor: pointer;
  }
  .action-btn:hover {
    background: var(--panel-raised);
  }
  .action-btn.danger {
    border-color: var(--danger-line);
    color: var(--danger);
  }
  .action-btn.danger:hover {
    background: var(--danger-soft);
    border-color: var(--danger);
  }
</style>
