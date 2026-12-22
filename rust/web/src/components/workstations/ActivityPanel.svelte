<script lang="ts">
  import Badge from '../Badge.svelte';
  import Button from '../Button.svelte';
  import WorkSection from './WorkSection.svelte';
  import {
    ACTIVITY_PREVIEW_LIMIT,
    activityDeviceLabel,
    activityEventMeta,
    activityPathMeta,
    formatActivityTime,
    normalizeActivity,
    type WorkstationEvent,
  } from '../../lib/workstations';

  let {
    activity,
    expanded = $bindable(false),
  }: {
    activity?: WorkstationEvent[];
    expanded?: boolean;
  } = $props();

  const listId = $props.id();
  const items = $derived(normalizeActivity(activity));
  const count = $derived(items?.length ?? 0);
  const hasMore = $derived(count > ACTIVITY_PREVIEW_LIMIT);
  const visibleItems = $derived(expanded ? items ?? [] : items?.slice(0, ACTIVITY_PREVIEW_LIMIT) ?? []);
</script>

{#if items !== undefined}
  <WorkSection title="Recent activity" meta={count ? `${count} ${count === 1 ? 'event' : 'events'}` : 'No events'}>
    <p class="intro">Rubylight keeps the latest 32 connection requests and permission changes in memory until it restarts.</p>
    {#if hasMore}
      <div class="more">
        <span class="count">Showing {visibleItems.length} of {count} events.</span>
        <Button
          size="sm"
          variant="secondary"
          {expanded}
          controls={listId}
          onclick={() => (expanded = !expanded)}
        >
          {expanded ? 'Show fewer' : `Show all ${count} events`}
        </Button>
      </div>
    {/if}

    {#if count === 0}
      <p class="empty">No workstation activity since Rubylight started.</p>
    {:else}
      <ol id={listId} class="activity-list" aria-label="Recent workstation activity">
        {#each visibleItems as event, index (`${index}-${event.at_ms}-${event.kind}`)}
          {@const meta = activityEventMeta(event.kind)}
          {@const device = activityDeviceLabel(event.kind, event.device)}
          {@const path = activityPathMeta(event.path)}
          {@const time = formatActivityTime(event.at_ms)}
          <li class="activity-item">
            <div class="item-main">
              <div class="item-head">
                <Badge tone={meta.tone}>{meta.label}</Badge>
                {#if device}
                  <bdi class="device">{device}</bdi>
                {/if}
                {#if path}
                  <Badge tone={path.tone}><span class="visually-hidden">via </span>{path.label}</Badge>
                {/if}
              </div>
              <p class="item-detail">{meta.detail}</p>
            </div>
            <div class="item-time">
              {#if time.iso}
                <time class="timestamp" datetime={time.iso}>{time.label}</time>
              {:else}
                <span class="timestamp">{time.label}</span>
              {/if}
            </div>
          </li>
        {/each}
      </ol>
    {/if}
  </WorkSection>
{/if}

<style>
  .more {
    display: flex;
    align-items: center;
    gap: var(--space-3);
    flex-wrap: wrap;
  }
  .intro, .empty {
    max-width: 70ch;
    margin-bottom: var(--space-2);
    font-size: var(--text-sm);
    color: var(--muted);
  }
  .count {
    font-size: var(--text-xs);
    color: var(--muted);
  }
  .activity-list {
    list-style: none;
    margin: 0;
    padding: 0;
  }
  .activity-item {
    display: grid;
    grid-template-columns: minmax(0, 1fr) auto;
    align-items: start;
    gap: var(--space-2) var(--space-4);
    padding-block: var(--space-3);
    border-bottom: 1px solid var(--line);
  }
  .activity-item:last-child {
    border-bottom: 0;
  }
  .item-main {
    display: grid;
    gap: var(--space-1);
    min-width: 0;
  }
  .item-head {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-1-5) var(--space-2);
    min-width: 0;
  }
  .device {
    font-size: var(--text-sm);
    font-weight: var(--weight-semibold);
    line-height: var(--leading-snug);
    color: var(--ink);
    min-width: 0;
    overflow-wrap: anywhere;
  }
  .item-detail {
    max-width: 70ch;
    font-size: var(--text-sm);
    line-height: var(--leading-snug);
    color: var(--ink-2);
  }
  .item-time {
    display: flex;
    align-items: center;
    justify-content: flex-end;
  }
  .timestamp {
    font-size: var(--text-xs);
    line-height: var(--leading-snug);
    color: var(--muted);
    font-variant-numeric: tabular-nums;
    white-space: nowrap;
  }
  @media (max-width: 600px) {
    .empty,
    .activity-item {
      padding-block: var(--space-3);
    }
    .activity-item {
      grid-template-columns: minmax(0, 1fr);
    }
    .item-time {
      justify-content: flex-start;
    }
    .timestamp {
      white-space: normal;
    }
  }
</style>
