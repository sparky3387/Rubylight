<script lang="ts">
  import { onMount, tick } from 'svelte';
  import { SvelteSet } from 'svelte/reactivity';
  import Badge from '../Badge.svelte';
  import Button from '../Button.svelte';
  import EmptyState from '../EmptyState.svelte';
  import Icon from '../Icon.svelte';
  import LoadState from '../LoadState.svelte';
  import Panel from '../Panel.svelte';
  import { api, type TokenScope } from '../../lib/api';
  import { confirm, failed, notify } from '../../lib/feedback.svelte';
  import { displayPath, methodWord, scopeGroup, scopeLabel, scopeRisk, SESSION_ONLY_SCOPES, type ScopeRisk } from './scopes';
  import { copyText } from '../../lib/clipboard';

  let { oncreated }: { oncreated: () => Promise<void> } = $props();

  let routes = $state<TokenScope[] | null>(null);
  /** Paths a token may never use; the host reports them, so an older host falls back to the known three. */
  let sessionOnly = $state<readonly string[]>([]);
  let loadError = $state('');
  let query = $state('');
  let busy = $state(false);
  let secret = $state<string | null>(null);
  /** The issued-token box, focused and scrolled to as soon as the token exists. */
  let secretBox = $state<HTMLElement>();
  const chosen = new SvelteSet<string>();

  const key = (method: string, path: string) => `${method} ${path}`;

  const shown = $derived.by(() => {
    const needle = query.trim().toLowerCase();
    if (!routes || !needle) return routes ?? [];
    return routes.filter((route) =>
      `${route.methods.join(' ')} ${route.path} ${displayPath(route.path)} ${scopeLabel(route.path)} ${scopeGroup(route.path)}`.toLowerCase().includes(needle),
    );
  });
  /** The shown paths under plain-language group headings, in host order. */
  const grouped = $derived.by(() => {
    const groups: { name: string; routes: TokenScope[] }[] = [];
    for (const route of shown) {
      const name = scopeGroup(route.path);
      const group = groups.find((item) => item.name === name);
      if (group) group.routes.push(route);
      else groups.push({ name, routes: [route] });
    }
    return groups;
  });
  const sessionOnlyPath = (path: string) => sessionOnly.includes(path);

  const scopes = $derived(
    (routes ?? [])
      .filter((route) => !sessionOnlyPath(route.path))
      .map((route) => ({ path: route.path, methods: route.methods.filter((method) => chosen.has(key(method, route.path))) }))
      .filter((scope) => scope.methods.length > 0),
  );
  /** Shown permissions and how many of them are already chosen, for "Select all shown"; session-only ones are not selectable. */
  const shownKeys = $derived(
    shown.filter((route) => !sessionOnlyPath(route.path)).flatMap((route) => route.methods.map((method) => key(method, route.path))),
  );
  const shownChosen = $derived(shownKeys.filter((name) => chosen.has(name)).length);
  const dangerCount = $derived(
    scopes.reduce(
      (count, scope) => count + scope.methods.filter((method) => scopeRisk(scope.path, method) === 'danger').length,
      0,
    ),
  );

  const riskText = (risk: ScopeRisk) => (risk === 'read' ? 'View only' : risk === 'danger' ? 'Full control' : 'Can change');
  const routeRisk = (route: TokenScope): ScopeRisk =>
    route.methods.some((method) => scopeRisk(route.path, method) === 'danger')
      ? 'danger'
      : route.methods.every((method) => scopeRisk(route.path, method) === 'read')
        ? 'read'
        : 'change';

  async function loadRoutes() {
    try {
      const reply = await api.tokens.routes();
      routes = reply.routes;
      sessionOnly = reply.session_only ?? SESSION_ONLY_SCOPES;
      loadError = '';
    } catch (error) {
      loadError = error instanceof Error ? error.message : String(error);
    }
  }

  onMount(loadRoutes);

  function toggle(method: string, path: string, on: boolean) {
    if (on && sessionOnlyPath(path)) return;
    if (on) chosen.add(key(method, path));
    else chosen.delete(key(method, path));
  }

  /** Select all permissions of the paths the search currently shows — never ones hidden by it. */
  function selectShown() {
    for (const route of shown) {
      if (sessionOnlyPath(route.path)) continue;
      for (const method of route.methods) chosen.add(key(method, route.path));
    }
  }

  async function create() {
    if (!scopes.length || busy) return;
    if (dangerCount > 0) {
      const ok = await confirm({
        title: 'Create a full-control token?',
        message: `This token includes ${dangerCount} ${dangerCount === 1 ? 'permission' : 'permissions'} that can quit or restart Rubylight, change settings, or remove devices and games. Anyone holding the token can do those things without your password. Create it anyway?`,
        confirm: 'Create token anyway',
        danger: true,
      });
      if (!ok) return;
    }
    busy = true;
    try {
      secret = (await api.tokens.create(scopes)).token;
      chosen.clear();
      query = '';
      await oncreated();
      await tick();
      secretBox?.scrollIntoView({ block: 'center' });
      secretBox?.focus({ preventScroll: true });
    } catch (error) {
      failed('Creating the token failed', error, 'danger');
    } finally {
      busy = false;
    }
  }

  async function copy() {
    if (!secret) return;
    try {
      await copyText(secret);
      notify('Token copied.', 'ok');
    } catch (error) {
      failed('Copying failed; select the token and copy it by hand', error);
    }
  }
</script>

<Panel title="Create a token" description="Choose what the script may do, in plain words. View-only permissions can look; full-control ones can also quit, restart or remove things.">
  {#if secret}
    <div class="stack issued" bind:this={secretBox} tabindex="-1" aria-label="New token">
      <p class="notice warn" role="status">
        <Icon name="alert" />
        <span>Copy this token now. It is not shown again; if you lose it, revoke it and create another.</span>
      </p>
      <div class="secret">
        <code class="mono" aria-label="New token">{secret}</code>
        <Button size="sm" icon="copy" onclick={copy}>Copy</Button>
      </div>
      <div class="row">
        <Button onclick={() => (secret = null)}>Done</Button>
      </div>
    </div>
  {:else if routes && routes.length === 0}
    <EmptyState icon="key" title="No API paths to grant">
      <p>This host offers no API paths for tokens. Update Rubylight, then come back to create one.</p>
    </EmptyState>
  {:else if routes}
    <div class="stack">
      <div class="search">
        <label class="visually-hidden" for="route-search">Search what a token can do</label>
        <span class="search-icon" aria-hidden="true"><Icon name="search" size={15} /></span>
        <input
          id="route-search"
          class="input"
          type="search"
          placeholder="Search — for example games, view, or /api/apps"
          autocomplete="off"
          spellcheck="false"
          bind:value={query}
        />
      </div>
      <div class="selection">
        <div class="row">
          <Button size="sm" disabled={busy || shownKeys.length === 0 || shownChosen === shownKeys.length} onclick={selectShown}>Select all shown</Button>
          <Button size="sm" variant="ghost" disabled={busy || !chosen.size} onclick={() => chosen.clear()}>Clear selection</Button>
        </div>
        <span class="muted">“Select all shown” only selects the paths the search shows.</span>
      </div>
      {#each grouped as group (group.name)}
        <section aria-label={group.name}>
          <h3 class="group-title">{group.name}</h3>
          <ul class="routes" aria-label={group.name}>
            {#each group.routes as route (route.path)}
              {@const risk = routeRisk(route)}
              {@const sessionOnlyRow = sessionOnlyPath(route.path)}
              <li class:picked={route.methods.some((method) => chosen.has(key(method, route.path)))}>
                <span class="path">
                  <span class="path-label">{scopeLabel(route.path)}</span>
                  <span class="mono path-raw">{displayPath(route.path)}</span>
                </span>
                <span class="methods">
                  {#each route.methods as method (method)}
                    <label class="method">
                      <input
                        type="checkbox"
                        aria-label="{method} {displayPath(route.path)}"
                        checked={chosen.has(key(method, route.path))}
                        disabled={busy || sessionOnlyRow}
                        onchange={(event) => toggle(method, route.path, event.currentTarget.checked)}
                      />
                      <span>{methodWord(method)}</span>
                      <span class="mono muted method-raw">{method}</span>
                    </label>
                  {/each}
                </span>
                {#if sessionOnlyRow}
                  <Badge tone="neutral">Host sign-in only</Badge>
                {:else}
                  <Badge tone={risk === 'danger' ? 'danger' : risk === 'change' ? 'warn' : 'neutral'}>{riskText(risk)}</Badge>
                {/if}
              </li>
            {/each}
          </ul>
        </section>
      {:else}
        <p class="none muted">No API paths match “{query.trim()}”. Search looks at names, groups, paths and methods.</p>
      {/each}
      <div class="footer">
        <span class="muted count">
          {#if chosen.size}
            {chosen.size} {chosen.size === 1 ? 'permission' : 'permissions'} on {scopes.length}
            {scopes.length === 1 ? 'path' : 'paths'}{dangerCount ? ` · ${dangerCount} full-control` : ''}
          {:else}
            No permissions selected
          {/if}
        </span>
        <div class="row">
          <!-- The ruby fill arrives with the first permission: a faded one reads as broken. -->
          <Button variant={scopes.length ? 'primary' : 'secondary'} icon="key" {busy} disabled={!scopes.length} onclick={create}>Create token</Button>
        </div>
      </div>
    </div>
  {:else}
    <LoadState error={loadError} what="the API paths" onretry={loadRoutes} />
  {/if}
</Panel>

<style>
  .issued {
    gap: var(--space-4);
  }
  .issued:focus-visible {
    outline: var(--focus-width) solid var(--focus);
    outline-offset: 2px;
  }
  .secret {
    display: flex;
    align-items: center;
    gap: var(--space-3);
    padding: var(--space-3);
    border: 1px solid var(--line-strong);
    border-radius: var(--radius);
    background: var(--sunken);
  }
  .secret code {
    flex: 1;
    min-width: 0;
    overflow-wrap: anywhere;
    user-select: all;
    font-size: var(--text-sm);
  }
  .search {
    position: relative;
    max-width: 360px;
  }
  .search .input {
    padding-left: calc(var(--space-6) - 2px);
  }
  .search-icon {
    position: absolute;
    left: 9px;
    top: 50%;
    transform: translateY(-50%);
    color: var(--muted);
    pointer-events: none;
  }
  .selection {
    display: grid;
    gap: var(--space-2);
    font-size: var(--text-sm);
  }
  .group-title {
    margin: 0 0 var(--space-2);
    font-size: var(--text-sm);
    font-weight: var(--weight-semibold);
    color: var(--ink-2);
  }
  .routes {
    list-style: none;
    margin: 0;
    padding: 0;
    border: 1px solid var(--line);
    border-radius: var(--radius);
    max-height: 420px;
    overflow: auto;
  }
  .routes li {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: var(--space-1) var(--space-4);
    padding: calc(var(--space-2) - 1px) var(--space-3);
    border-bottom: 1px solid var(--line);
  }
  .routes li:last-child {
    border-bottom: 0;
  }
  .routes li.picked {
    background: var(--sunken);
  }
  .none {
    font-size: var(--text-sm);
  }
  .path {
    /* Grows to a fixed column on wide screens so the methods line up. */
    flex: 1 1 auto;
    max-width: 320px;
    min-width: 0;
    display: grid;
    gap: 1px;
  }
  .path-label {
    font-size: var(--text-sm);
    font-weight: var(--weight-medium);
    overflow-wrap: anywhere;
  }
  .path-raw {
    font-size: var(--text-xs);
    color: var(--muted);
    overflow-wrap: anywhere;
  }
  .methods {
    display: flex;
    flex-wrap: wrap;
    gap: var(--space-3);
  }
  .method {
    display: inline-flex;
    align-items: center;
    gap: calc(var(--space-1) + 1px);
    font-size: var(--text-xs);
    cursor: pointer;
  }
  .method input {
    margin: 0;
    accent-color: var(--accent);
  }
  .method-raw {
    font-size: var(--text-xs);
  }
  .footer {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-3);
  }
  .count {
    font-size: var(--text-sm);
  }
</style>
