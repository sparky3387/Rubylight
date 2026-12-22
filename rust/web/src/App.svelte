<script lang="ts">
  import { onMount, tick, type Component } from 'svelte';
  import Icon from './components/Icon.svelte';
  import Button from './components/Button.svelte';
  import AuthLayout from './components/AuthLayout.svelte';
  import BrandMark from './components/BrandMark.svelte';
  import CopyButton from './components/CopyButton.svelte';
  import ConfirmHost from './components/ConfirmHost.svelte';
  import Toaster from './components/Toaster.svelte';
  import PairingBanner from './components/PairingBanner.svelte';
  import GuestJoinBanner from './components/GuestJoinBanner.svelte';
  import QuickSwitcher from './components/QuickSwitcher.svelte';
  import LiveBadge from './components/shell/LiveBadge.svelte';
  import ThemeSwitch from './components/shell/ThemeSwitch.svelte';
  import { api, setSignedOutHandler } from './lib/api';
  import { failed } from './lib/feedback.svelte';
  import { poll } from './lib/format';
  import { advanced, isCurrent, primary, type NavItem } from './lib/navigation';
  import { link, match, mayLeave, route } from './lib/router.svelte';
  import { checkSession, heartbeat, session, signedOut } from './lib/session.svelte';
  import { liveBadge } from './lib/shell';
  import { applyTheme, storedTheme, type Theme } from './lib/theme';
  // Pages load as their own chunks, on the navigation that needs them: the shell (and the
  // first paint of Home) no longer carries every page's code. The loaders below key by page
  // name; `pageName` picks the key for the current address, exactly as the old static map did.
  type PageModule = { default: Component<any> };
  const loaders: Record<string, () => Promise<PageModule>> = {
    Overview: () => import('./pages/Overview.svelte'),
    Library: () => import('./pages/Library.svelte'),
    LibraryImport: () => import('./pages/LibraryImport.svelte'),
    Stream: () => import('./pages/Stream.svelte'),
    Devices: () => import('./pages/Devices.svelte'),
    Workstations: () => import('./pages/Workstations.svelte'),
    Settings: () => import('./pages/Settings.svelte'),
    SettingsHome: () => import('./pages/SettingsHome.svelte'),
    Logs: () => import('./pages/Logs.svelte'),
    Sessions: () => import('./pages/Sessions.svelte'),
    Clips: () => import('./pages/Clips.svelte'),
    Help: () => import('./pages/Help.svelte'),
    Troubleshoot: () => import('./pages/Troubleshoot.svelte'),
    Tokens: () => import('./pages/Tokens.svelte'),
    Webhooks: () => import('./pages/Webhooks.svelte'),
    Login: () => import('./pages/Login.svelte'),
    Setup: () => import('./pages/Setup.svelte'),
    NotFound: () => import('./pages/NotFound.svelte'),
  };

  // The sidebar: the everyday pages, Help last; everything else in Advanced, folded (lib/navigation.ts).
  let theme = $state<Theme>(storedTheme());
  let menuOpen = $state(false);
  let signingOut = $state(false);
  let menuButton = $state<HTMLButtonElement>();
  let rail = $state<HTMLElement>();
  let content = $state<HTMLElement>();
  let lastPath = route.path + route.search;
  /** The quick switcher (Ctrl+K or ⌘K). */
  let switcherOpen = $state(false);
  /** Bumped to draw the page again after the switcher synced the games the Games page lists. */
  let pageKey = $state(0);
  const mac = typeof navigator !== 'undefined' && /Mac|iPhone|iPad|iPod/.test(navigator.platform || navigator.userAgent);
  /** A phone or a narrow window: the rail becomes a top bar and takes Search and the theme into its menu. */
  const narrow = typeof matchMedia === 'function' ? matchMedia('(max-width: 860px)') : null;
  let compact = $state(narrow?.matches ?? false);
  const badge = $derived(liveBadge(session.live));

  const current = (item: NavItem) => isCurrent(item, route.path);
  const inAdvanced = $derived(advanced.some(current));
  let advancedOpen = $state(false);

  const pageName = $derived.by(() => {
    if (session.state === 'checking' || session.state === 'unavailable') return null;
    if (session.state === 'needs-setup' || route.path === '/setup') return 'Setup';
    if (session.state === 'signed-out' || route.path === '/login') return 'Login';
    if (route.path === '/') return 'Overview';
    if (route.path === '/library/import') return 'LibraryImport';
    if (match('/library') || match('/library/:uuid')) return 'Library';
    if (route.path === '/stream') return 'Stream';
    if (route.path === '/devices') return 'Devices';
    if (route.path === '/workstations') return 'Workstations';
    if (route.path === '/settings') return 'SettingsHome';
    if (match('/settings/:section')) return 'Settings';
    if (route.path === '/logs') return 'Logs';
    if (route.path === '/help') return 'Help';
    if (route.path === '/troubleshoot') return 'Troubleshoot';
    if (route.path === '/sessions') return 'Sessions';
    if (route.path === '/clips') return 'Clips';
    if (route.path === '/tokens') return 'Tokens';
    if (route.path === '/webhooks') return 'Webhooks';
    return 'NotFound';
  });
  let LoadedPage = $state<Component<any> | null>(null);
  // Switching between the console and an account form remounts the page snippet
  // before the chunk loader effect runs. Never mount the previous page there:
  // its initial requests can outlive sign-out or redirect first run to login.
  let loadedFor = $state<string | null>(null);
  const activePage = $derived(loadedFor === pageName ? LoadedPage : null);
  /** Why the page chunk could not load (a host self-update can 404 the hashed chunk this shell references). */
  let loadError = $state('');
  $effect(() => {
    const name = pageName;
    const load = name && loaders[name];
    let stale = false;
    loadedFor = name;
    LoadedPage = null;
    loadError = '';
    if (!load) return;
    void load()
      .then((module) => {
        if (!stale) LoadedPage = module.default;
      })
      .catch((error: unknown) => {
        if (stale) return;
        LoadedPage = null;
        loadError = error instanceof Error ? error.message : String(error);
      });
    return () => {
      stale = true;
    };
  });
  const bare = $derived(route.path === '/login' || route.path === '/setup' || session.state !== 'signed-in');

  function setTheme(next: Theme) {
    theme = next;
    applyTheme(theme);
  }
  async function signOut() {
    if (signingOut) return;
    signingOut = true;
    try {
      if (!(await mayLeave('/login'))) return;
      await api.auth.logout();
      signedOut();
    } catch (error) {
      failed('Signing out failed', error);
    } finally {
      signingOut = false;
    }
  }

  function closeMenu(event: KeyboardEvent) {
    if (event.key !== 'Escape' || !menuOpen || event.defaultPrevented || document.querySelector('dialog[open]')) return;
    menuOpen = false;
    menuButton?.focus();
  }

  // The router does nothing for the exact current address. That link must
  // still leave the compact menu and return the user to the page.
  function returnToPage(event: MouseEvent) {
    if (!menuOpen || event.button || event.altKey || event.metaKey || event.ctrlKey || event.shiftKey) return;
    if ((event.currentTarget as HTMLAnchorElement).href !== location.href) return;
    menuOpen = false;
    void tick().then(() => content?.focus({ preventScroll: true }));
  }

  // Keep the page in view when the user tabs or clicks out of the phone's
  // navigation. A confirmation may still need to return focus to Sign out.
  function outsideMenu(event: Event) {
    if (!menuOpen || !(event.target instanceof Element) || rail?.contains(event.target)) return;
    if (!event.target.closest('dialog') && !document.querySelector('dialog[open]')) menuOpen = false;
  }

  /** Ctrl+K, or ⌘K on a Mac, opens the quick switcher anywhere in the console and closes it again. */
  function shortcut(event: KeyboardEvent) {
    if (event.defaultPrevented || event.altKey || event.shiftKey || !(event.ctrlKey || event.metaKey)) return;
    if (event.code !== 'KeyK' && event.key.toLowerCase() !== 'k') return;
    // A confirmation keeps the keyboard until it is answered.
    if (!switcherOpen && document.querySelector('dialog[open]')) return;
    event.preventDefault();
    if (!switcherOpen) menuOpen = false;
    switcherOpen = !switcherOpen;
  }

  function openSwitcher() {
    menuOpen = false;
    switcherOpen = true;
  }

  onMount(() => {
    applyTheme(theme);
    setSignedOutHandler(signedOut);
    void checkSession();
    return poll(heartbeat, 3000);
  });
  onMount(() => {
    const resized = () => {
      compact = narrow?.matches ?? false;
      menuOpen = false;
    };
    narrow?.addEventListener('change', resized);
    return () => narrow?.removeEventListener('change', resized);
  });
  $effect(() => {
    const path = route.path + route.search;
    if (path === lastPath) return;
    lastPath = path;
    menuOpen = false;
    // Navigation must not leave keyboard focus on a now-hidden mobile link. A control
    // inside the page that is still there (a settings category) keeps it, though.
    void tick().then(() => {
      const active = document.activeElement;
      if (active && active !== content && content?.contains(active)) return;
      content?.focus({ preventScroll: true });
    });
  });
  // Initial auth mounts the target page after the browser's first-load hash lookup ran;
  // scroll to #hash once the signed-in page is in the DOM.
  $effect(() => {
    if (session.state !== 'signed-in' || bare || !activePage) return;
    void route.path;
    const raw = typeof location === 'undefined' ? '' : location.hash.slice(1);
    if (!raw) return;
    void tick().then(() => {
      let id = raw;
      try {
        id = decodeURIComponent(raw);
      } catch {
        // Keep the raw fragment when percent-decoding fails.
      }
      document.getElementById(id)?.scrollIntoView();
    });
  });
</script>

<svelte:window
  onfocusin={outsideMenu}
  onpointerdown={outsideMenu}
  onkeydown={(event) => {
    closeMenu(event);
    if (!bare && session.state === 'signed-in' && !session.reconnecting) shortcut(event);
  }}
/>

{#snippet page()}
  {#if activePage}
    {@const Page = activePage}
    <Page />
  {:else if loadedFor === pageName && loadError}
    <div class="load-failure">
      <p class="notice danger" role="alert">This page could not be loaded: {loadError}. Rubylight may have updated — reload to get the new version.</p>
      <Button variant="primary" onclick={() => location.reload()}>Reload</Button>
    </div>
  {:else}
    <p class="loading-page" role="status">Loading page…</p>
  {/if}
{/snippet}

{#snippet cannotConnect()}
  <AuthLayout>
    <h1>Cannot connect to Rubylight</h1>
    <p>The console retries automatically. Check that Rubylight is running on the host.</p>
    <p class="notice danger" role="alert">{session.error}</p>
    <Button variant="primary" onclick={checkSession}>Retry now</Button>
  </AuthLayout>
{/snippet}

{#snippet search()}
  <button
    type="button"
    class="find"
    aria-label="Search"
    aria-haspopup="dialog"
    aria-keyshortcuts="Control+K Meta+K"
    title="Search ({mac ? '⌘K' : 'Ctrl+K'})"
    onclick={openSwitcher}
  >
    <Icon name="search" size={compact ? 20 : 17} />
    <span class="find-label">Search games, devices and settings</span>
    <kbd aria-hidden="true">{mac ? '⌘K' : 'Ctrl K'}</kbd>
  </button>
{/snippet}

{#if session.state === 'checking'}
  <div class="loading" aria-busy="true"><p role="status">Loading Rubylight…</p></div>
{:else if session.state === 'unavailable'}
  {@render cannotConnect()}
{:else if bare}
  {@render page()}
{:else}
  <!-- The host stopped answering: the notice covers the page, which keeps its unsaved edits until the host is back. -->
  {#if session.reconnecting}<div class="reconnecting">{@render cannotConnect()}</div>{/if}
  <div class="shell" inert={session.reconnecting} aria-hidden={session.reconnecting || undefined}>
    <a class="skip-link" href="#main-content" onclick={(event) => { event.preventDefault(); content?.focus(); }}>Skip to content</a>
    <aside class:open={menuOpen} bind:this={rail}>
      <div class="side">
        <div class="brand-row">
          <a class="brand" href="/" use:link onclick={returnToPage}>
            <BrandMark size={30} />
            <span>Rubylight</span>
          </a>
          {#if compact}{@render search()}{/if}
          <button bind:this={menuButton} class="menu" aria-label="Menu" aria-controls="main-navigation" aria-expanded={menuOpen} onclick={() => (menuOpen = !menuOpen)}>
            <Icon name={menuOpen ? 'x' : 'menu'} />
          </button>
        </div>
        <nav id="main-navigation" aria-label="Main">
          {#snippet links(items: NavItem[])}
            {#each items as item (item.path)}
              <a href={item.path} use:link onclick={returnToPage} aria-current={current(item) ? 'page' : undefined}>
                <Icon name={item.icon} />
                {item.label}
                {#if item.path === '/' && compact && badge?.streaming}<LiveBadge {badge} dot />{/if}
              </a>
            {/each}
          {/snippet}
          <div class="nav-group">{@render links(primary)}</div>
          <details class="nav-group advanced" open={advancedOpen || inAdvanced} ontoggle={(event) => (advancedOpen = event.currentTarget.open)}>
            <summary><Icon name="chevron" size={16} />Advanced</summary>
            <div class="nav-group">{@render links(advanced)}</div>
          </details>
        </nav>
        <div class="foot">
          {#if session.metadata}
            <div class="host">
              <span class="name"><Icon name="monitor" size={16} />{session.metadata.host_name}</span>
              <span class="address">
                <span class="num" title={session.metadata.pc_address}>{session.metadata.pc_address}</span>
                <CopyButton value={session.metadata.pc_address} label="Copy address" what="the address" />
              </span>
              <span class="version">Version <span class="num">{session.metadata.version}</span></span>
            </div>
          {/if}
          {#if compact}<ThemeSwitch {theme} onchange={setTheme} />{/if}
          <button class="foot-button" disabled={signingOut} aria-busy={signingOut} onclick={signOut}>
            <Icon name="signout" size={16} />
            {signingOut ? 'Signing out…' : 'Sign out'}
          </button>
        </div>
      </div>
    </aside>
    <div class="stage"
      class:everyday={primary.some(current) && route.path !== '/settings'}
      class:overview={route.path === '/'}
      class:settings={route.path === '/settings' || route.path.startsWith('/settings/')}
    >
      {#if !compact}
        <!-- The command bar: find anything, see what plays now, pick the theme. -->
        <div class="bar" role="toolbar" aria-label="Console">
          {@render search()}
          <span class="bar-end">
            {#if badge}<LiveBadge {badge} />{/if}
            <ThemeSwitch {theme} onchange={setTheme} />
          </span>
        </div>
      {/if}
      <main id="main-content" tabindex="-1" bind:this={content}>
        {#if session.pending.length && route.path !== '/devices' && route.path !== '/'}
          <PairingBanner requests={session.pending} />
        {/if}
        {#if session.guestStatus?.waiting.length && route.path !== '/'}
          <GuestJoinBanner status={session.guestStatus} />
        {/if}
        {#key pageKey}{@render page()}{/key}
      </main>
    </div>
  </div>
  <QuickSwitcher bind:open={switcherOpen} {theme} ontheme={setTheme} onlibrarychanged={() => route.path === '/library' && pageKey++} />
{/if}

<ConfirmHost />
<Toaster />

<style>
  .skip-link {
    position: fixed;
    z-index: var(--z-skip);
    inset-block-start: var(--space-2);
    inset-inline-start: var(--space-2);
    padding: calc(var(--space-3) - 2px) var(--space-4);
    background: var(--panel);
    border: 2px solid var(--focus);
    border-radius: var(--radius);
    transform: translateY(-150%);
  }
  .skip-link:focus {
    transform: translateY(0);
  }
  main:focus {
    outline: none;
  }
  .loading {
    min-height: 100vh;
    display: grid;
    place-items: center;
    color: var(--muted);
    font-size: var(--text-sm);
  }
  .loading-page {
    padding: var(--space-6) 0;
    color: var(--muted);
    font-size: var(--text-sm);
  }
  .load-failure {
    display: grid;
    gap: var(--space-3);
    justify-items: start;
    padding: var(--space-6) 0;
  }
  .reconnecting {
    position: fixed;
    inset: 0;
    z-index: var(--z-overlay);
    overflow-y: auto;
    background: var(--bg);
  }
  .shell {
    display: grid;
    grid-template-columns: var(--nav-width) minmax(0, 1fr);
    min-height: 100vh;
    min-height: 100dvh;
  }
  /* The rail's background runs the full page height; its content stays in view.
     Only the links scroll on a short window: the brand and the footer (host,
     sign out) stay reachable. */
  aside {
    border-inline-end: 1px solid var(--line);
    background: var(--panel);
  }
  .side {
    position: sticky;
    top: 0;
    height: 100vh;
    height: 100dvh;
    display: flex;
    flex-direction: column;
    gap: var(--space-3);
    padding: 0 var(--space-3) var(--space-2);
  }
  .brand-row {
    display: flex;
    justify-content: space-between;
    align-items: center;
    gap: var(--space-1);
    min-height: var(--bar-height);
    padding-inline: var(--space-2) 0;
  }
  .brand {
    display: inline-flex;
    align-items: center;
    gap: var(--space-3);
    min-height: var(--control-height);
    margin-inline-end: auto;
    border-radius: var(--radius);
    font-family: var(--font-display);
    font-weight: var(--weight-bold);
    /* A larger text scale should still fit the name beside the fixed ruby. */
    font-size: min(var(--text-lg), var(--nav-width) / 8);
    line-height: var(--leading-tight);
    text-decoration: none;
    letter-spacing: var(--tracking-display);
  }
  /* Search: a field-like button at the head of the command bar. It opens the quick switcher. */
  .find {
    flex: 0 1 460px;
    display: flex;
    align-items: center;
    gap: var(--space-3);
    min-width: 0;
    padding-inline: var(--space-4) var(--space-2);
    border: 1px solid var(--line);
    border-radius: var(--radius);
    background: var(--field);
    color: var(--muted);
    font-size: var(--text-sm);
    text-align: start;
    cursor: pointer;
    transition:
      background var(--duration-fast),
      color var(--duration-fast),
      border-color var(--duration-fast);
  }
  .find:hover {
    border-color: var(--line-strong);
    color: var(--ink);
  }
  .find-label {
    flex: 1 1 auto;
    overflow: hidden;
    white-space: nowrap;
    text-overflow: ellipsis;
  }
  .find kbd {
    flex: none;
    padding: 2px var(--space-2);
    border: 1px solid var(--line);
    border-radius: var(--radius-xs);
    background: var(--sunken);
    color: var(--ink-2);
    font-size: var(--text-xs);
    line-height: var(--leading-snug);
  }
  .menu {
    display: none;
    place-items: center;
    border: 0;
    border-radius: var(--radius);
    background: none;
    padding: 0;
    color: var(--ink-2);
    cursor: pointer;
  }
  .menu:hover {
    background: var(--sunken);
    color: var(--ink);
  }
  nav {
    display: flex;
    flex: 1 1 auto;
    min-height: 0;
    flex-direction: column;
    gap: var(--space-3);
    margin-inline: calc(var(--space-1) * -1);
    padding-inline: var(--space-1);
    overflow-y: auto;
    overscroll-behavior: contain;
  }
  .nav-group {
    display: grid;
    gap: 2px;
  }
  .advanced {
    padding-top: var(--space-2);
    border-top: 1px solid var(--line);
  }
  .advanced summary {
    display: flex;
    align-items: center;
    gap: var(--space-3);
    padding: 0 var(--space-3);
    border-radius: var(--radius);
    color: var(--muted);
    font-size: var(--text-sm);
    font-weight: var(--weight-medium);
    transition:
      background var(--duration-fast),
      color var(--duration-fast);
  }
  .advanced summary:hover {
    background: var(--sunken);
    color: var(--ink);
  }
  .advanced summary :global(svg) {
    transition: transform var(--duration-fast) var(--ease-standard);
  }
  .advanced[open] summary :global(svg) {
    transform: rotate(90deg);
  }
  .advanced .nav-group {
    padding-top: 2px;
  }
  nav a {
    position: relative;
    display: flex;
    align-items: center;
    gap: var(--space-3);
    padding: 0 var(--space-3);
    min-height: var(--control-height);
    border-radius: var(--radius);
    color: var(--ink-2);
    text-decoration: none;
    font-weight: var(--weight-medium);
    transition:
      background var(--duration-fast),
      color var(--duration-fast),
      translate var(--duration-fast) var(--ease-standard);
  }
  nav a :global(svg) {
    flex: none;
    color: var(--muted);
    transition: color var(--duration-fast);
  }
  nav a:hover {
    background: var(--sunken);
    color: var(--ink);
  }
  nav a:hover :global(svg) {
    color: var(--ink-2);
  }
  /* The page shown: a tinted row with a ruby marker at its leading edge. */
  nav a[aria-current='page'] {
    background: var(--accent-soft);
    color: var(--ink);
    font-weight: var(--weight-semibold);
  }
  nav a::before {
    content: '';
    position: absolute;
    inset-inline-start: 0;
    inset-block: var(--space-3);
    width: 3px;
    border-radius: var(--radius-pill);
    background: var(--accent);
    opacity: 0;
    transform: scaleY(0.35);
    transition: opacity var(--duration-fast), transform var(--duration-base) var(--ease-standard);
  }
  nav a[aria-current='page']::before {
    opacity: 1;
    transform: scaleY(1);
  }
  nav a[aria-current='page'] :global(svg) {
    color: var(--accent-text);
  }
  .foot {
    flex: none;
    display: grid;
    gap: var(--space-2);
  }
  /* This PC: its name, the address a device connects to, and the version. */
  .host {
    display: grid;
    min-width: 0;
    padding: var(--space-3) var(--space-3) 0;
    font-size: var(--text-sm);
    border-top: 1px solid var(--line);
  }
  .host .name {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    font-weight: var(--weight-semibold);
    overflow-wrap: anywhere;
  }
  .host .name :global(svg) {
    flex: none;
    color: var(--muted);
  }
  /* The copy button keeps its 44 px target without colliding with the lines around it. */
  .address {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 2px;
    min-width: 0;
    font-size: var(--text-xs);
    color: var(--ink-2);
  }
  /* One address, never broken across lines; the tooltip has it in full. */
  .address .num {
    min-width: 0;
    overflow: hidden;
    white-space: nowrap;
    text-overflow: ellipsis;
  }
  .version {
    font-size: var(--text-xs);
    color: var(--muted);
  }
  .foot-button {
    display: flex;
    align-items: center;
    gap: var(--space-3);
    border: 0;
    border-radius: var(--radius);
    background: none;
    padding: 0 var(--space-3);
    font-size: var(--text-sm);
    font-weight: var(--weight-medium);
    color: var(--ink-2);
    cursor: pointer;
    transition:
      background var(--duration-fast),
      color var(--duration-fast);
  }
  .foot-button :global(svg) {
    color: var(--muted);
  }
  .foot-button:hover:not(:disabled) {
    background: var(--sunken);
    color: var(--ink);
  }
  .foot-button:disabled {
    cursor: default;
    color: var(--muted);
  }
  /* The page column: the command bar, then the page. */
  .stage {
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    grid-template-rows: auto 1fr;
    align-content: start;
    min-width: 0;
    width: 100%;
    max-width: 1500px;
    margin-inline: auto;
    padding-inline: var(--space-5);
  }
  /* Match the host defaults sheet without moving the command bar between routes. */
  .everyday main {
    width: min(100%, 1060px);
    margin-inline: auto;
  }
  .overview main {
    gap: var(--space-5);
  }
  .bar {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-4);
    min-height: var(--bar-height);
    padding-block: var(--space-1);
    border-bottom: 1px solid var(--line);
  }
  .bar-end {
    display: flex;
    align-items: center;
    gap: var(--space-3);
    min-width: calc(3 * var(--control-height) + 2px);
  }
  .bar-end:has(:global(.live-badge)) { min-width: calc(5 * var(--control-height)); }
  .settings { container: settings-page / inline-size; }
  main {
    padding-block: var(--space-5) var(--space-6);
    min-width: 0;
    display: grid;
    align-content: start;
    gap: var(--space-4);
    isolation: isolate;
  }
  /* Page changes (lib/router.svelte.ts starts them; none under reduced motion): the rail
     switches at once and stays on top, the window behind it fades up, and a game's cover morphs
     into its page and back. Only elements no taller than the window carry a name: Firefox
     snapshots a taller one (the page, the full-height rail) as a cut-off slice that shrinks
     and then jumps back to full size. */
  aside {
    isolation: isolate;
  }
  .side {
    view-transition-name: shell;
  }
  :global(::view-transition-old(shell)) {
    display: none;
  }
  :global(::view-transition-new(shell)),
  :global(::view-transition-group(root)) {
    animation: none;
  }
  :global(::view-transition-group(shell)) {
    z-index: var(--z-base);
  }
  :global(::view-transition-old(root)) {
    animation: var(--duration-fast) var(--ease-exit) both rubylight-page-out;
    mix-blend-mode: normal;
  }
  :global(::view-transition-new(root)) {
    animation: var(--duration-fast) var(--ease-enter) both rubylight-page-in;
    mix-blend-mode: normal;
  }
  :global(::view-transition-group(game-cover)) {
    animation-duration: var(--duration-slow);
    animation-timing-function: var(--ease-standard);
  }
  @keyframes -global-rubylight-page-out {
    to {
      opacity: 0;
    }
  }
  @keyframes -global-rubylight-page-in {
    from {
      opacity: 0;
    }
  }
  @media (max-width: 860px) {
    .shell {
      grid-template-columns: minmax(0, 1fr);
      grid-template-rows: auto 1fr;
    }
    /* The phone's top bar is no taller than the window, so it carries the name itself. */
    aside {
      background: var(--bg);
      position: sticky;
      top: 0;
      z-index: var(--z-sticky);
      border-inline-end: 0;
      border-bottom: 1px solid var(--line);
      view-transition-name: shell;
    }
    .side {
      view-transition-name: none;
      position: static;
      height: auto;
      max-height: 100vh;
      max-height: 100dvh;
      overflow-y: auto;
      overscroll-behavior: contain;
      scroll-padding-block-start: var(--bar-height);
      padding: var(--space-2) var(--space-3);
      gap: var(--space-3);
    }
    .brand-row {
      min-height: var(--control-height);
    }
    .brand { font-size: min(var(--text-lg), 10vw); }
    aside.open .brand-row {
      flex: none;
      position: sticky;
      top: calc(-1 * var(--space-2));
      z-index: var(--z-raised);
      margin-block: calc(-1 * var(--space-2));
      padding-block: var(--space-2);
      background: var(--bg);
      border-bottom: 1px solid var(--line);
    }
    .menu[aria-expanded='true'] {
      background: var(--accent-soft);
      color: var(--accent-text);
    }
    .overview main { gap: var(--space-4); }
    /* In the phone's top bar Search is an icon beside the menu, always in reach. */
    .find {
      flex: none;
      justify-content: center;
      min-width: var(--control-height);
      padding: 0;
      border-color: transparent;
      border-radius: var(--radius);
      background: none;
      box-shadow: none;
      color: var(--ink-2);
    }
    .find:hover {
      border-color: transparent;
      background: var(--sunken);
    }
    .find-label,
    .find kbd {
      display: none;
    }
    .menu {
      display: grid;
    }
    nav,
    .foot {
      display: none;
    }
    aside.open nav {
      animation: console-enter var(--duration-base) var(--ease-enter);
      display: flex;
      flex: none;
      overflow: visible;
    }
    aside.open .foot {
      animation: console-enter var(--duration-base) var(--ease-enter);
      display: grid;
      padding-bottom: var(--space-2);
    }
    .stage {
      padding-inline: var(--space-4);
    }
    main {
      padding-block: var(--space-4) var(--space-6);
    }
  }
</style>
