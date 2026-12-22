<script lang="ts">
  import { onMount, tick } from 'svelte';
  import Icon from '../components/Icon.svelte';
  import { refreshMetadata, session } from '../lib/session.svelte';
  import Badge from '../components/Badge.svelte';
  import StatusPill from '../components/StatusPill.svelte';
  import Button from '../components/Button.svelte';
  import EmptyState from '../components/EmptyState.svelte';
  import Panel from '../components/Panel.svelte';
  import ClientAgent from '../components/devices/ClientAgent.svelte';
  import DeviceEditor from '../components/devices/DeviceEditor.svelte';
  import PairPanel from '../components/devices/PairPanel.svelte';
  import UsbDevices from '../components/devices/UsbDevices.svelte';
  import { showUsb } from '../components/devices/usb';
  import { grantedLabels } from '../components/devices/device';
  import { accessLabel, accessOf, accessSummary } from '../components/devices/access';
  import { api, type Client, type UsbAttachment } from '../lib/api';
  import { confirm, failed } from '../lib/feedback.svelte';
  import { poll } from '../lib/format';
  import { guardNavigation, link, query } from '../lib/router.svelte';

  // Recovery links open the paired list, so reviewing permissions doesn't
  // generate a new QR code. Keep the panel through a real PIN handshake.
  const reviewing = $derived(query('view') === 'paired' && !query('pair'));
  let pairing = $state(false);
  const reviewOnly = $derived(reviewing && !pairing && !session.pending.length);
  $effect(() => {
    if (!reviewing) pairing = false;
    else if (session.pending.length) pairing = true;
  });

  async function showPairing() {
    pairing = true;
    await tick();
    const pin = session.metadata?.enable_pairing && session.metadata.qr_pairing === false;
    document.getElementById(pin ? 'pair-pin' : 'pair-qr')?.focus();
  }

  let clients = $state<Client[] | null>(null);
  let loadError = $state('');
  /** Why this PC offers no Sleep PC; null when it does. */
  let sleepUnavailable = $state<string | null>(null);
  /** Why this PC offers no Hibernate PC; null when it does. */
  let hibernateUnavailable = $state<string | null>(null);
  let editing = $state<string | null>(null);
  let editorDirty = $state(false);
  let editorSaving = $state(false);
  /** `action:uuid` of the request in flight. */
  let busy = $state('');
  const acting = $derived(busy !== '' || editorSaving);
  const editedRemoved = $derived(!!editing && !!clients && !clients.some((client) => client.uuid === editing));
  let latestLoad = 0;
  let knownDevices: Set<string> | null = null;
  let usbDevices = $state<UsbAttachment[]>([]);
  let usbError = $state('');
  /** The USB attachment being detached. */
  let usbBusy = $state<number | null>(null);
  let latestUsbLoad = 0;

  // Its own request and error, so a host without USB forwarding still lists its devices.
  async function loadUsb() {
    const id = ++latestUsbLoad;
    try {
      const result = await api.usb.list();
      if (id !== latestUsbLoad) return;
      usbDevices = result.devices;
      usbError = '';
    } catch (error) {
      if (id === latestUsbLoad) usbError = error instanceof Error ? error.message : String(error);
    }
  }

  async function detachUsb(device: UsbAttachment) {
    if (usbBusy !== null) return;
    usbBusy = device.id;
    try {
      await api.usb.detach(device.id);
    } catch (error) {
      failed(`Detaching ${device.name} failed`, error);
    } finally {
      try {
        await loadUsb();
      } finally {
        usbBusy = null;
      }
    }
  }

  async function load() {
    // A poll that started before a save must not put the old values back.
    const id = ++latestLoad;
    try {
      const result = await api.clients.list();
      const list = result.clients;
      if (id !== latestLoad) return;
      if (knownDevices) {
        for (const client of list) {
          if (!knownDevices.has(client.uuid)) {
            void refreshMetadata().catch(() => {});
          }
        }
      }
      knownDevices = new Set(list.map(client => client.uuid));
      clients = list;
      sleepUnavailable = result.sleep_unavailable ?? null;
      hibernateUnavailable = result.hibernate_unavailable ?? null;
      loadError = '';
      // A device removed elsewhere closes its editor, unless it holds unsaved changes.
      if (editing && !editorDirty && !list.some((client) => client.uuid === editing)) closeEditor();
    } catch (error) {
      if (id === latestLoad) loadError = error instanceof Error ? error.message : String(error);
    }
  }

  onMount(() => poll(() => Promise.all([load(), loadUsb()]), 5000));

  $effect(() => {
    if (!editorDirty) return;
    const warn = (event: BeforeUnloadEvent) => event.preventDefault();
    window.addEventListener('beforeunload', warn);
    const unguard = guardNavigation(() => confirm({
      title: 'Discard changes?',
      message: 'The changes you made to this device are not saved.',
      confirm: 'Discard',
    }));
    return () => {
      window.removeEventListener('beforeunload', warn);
      unguard();
    };
  });

  function closeEditor() {
    editing = null;
    editorDirty = false;
  }

  async function toggleEditor(uuid: string) {
    if (acting) return;
    if (
      editorDirty &&
      !(await confirm({
        title: 'Discard changes?',
        message: 'The changes you made to this device are not saved.',
        confirm: 'Discard',
      }))
    )
      return;
    const open = editing !== uuid;
    closeEditor();
    if (open) editing = uuid;
  }

  /** A confirmed menu action closes its menu; focus goes to the menu's summary. The
   *  confirm dialog may still be handing focus back to the now hidden item, so wait. */
  function closeMenus() {
    for (const node of document.querySelectorAll<HTMLDetailsElement>('details.more[open]')) {
      node.open = false;
      setTimeout(() => {
        const active = document.activeElement;
        if (!active || active === document.body || node.contains(active)) node.querySelector('summary')?.focus();
      });
    }
  }

  async function run(key: string, action: () => Promise<unknown>, failure: string) {
    if (acting) return;
    closeMenus();
    busy = key;
    try {
      await action();
    } catch (error) {
      failed(failure, error);
    } finally {
      // The list catches up before the actions unlock; the request timeout
      // bounds that wait, so a host that stops answering cannot keep them locked.
      try {
        await load();
      } finally {
        busy = '';
      }
    }
  }

  async function disconnect(client: Client) {
    if (acting) return;
    const ok = await confirm({
      title: `Disconnect ${client.name}?`,
      message: 'Its stream ends now. The device stays paired and can connect again.',
      confirm: 'Disconnect',
    });
    if (ok) {
      await run(`disconnect:${client.uuid}`, () => api.clients.disconnect(client.uuid), 'Disconnecting failed');
    }
  }

  async function unpair(client: Client) {
    if (acting) return;
    const ok = await confirm({
      title: `Unpair ${client.name}?`,
      message: 'It is disconnected and removed. The device must pair again before it can stream.',
      confirm: 'Unpair',
      danger: true,
    });
    if (ok) {
      if (editing === client.uuid) closeEditor();
      await run(`unpair:${client.uuid}`, () => api.clients.unpair(client.uuid), 'Unpairing failed');
    }
  }

  async function unpairAll() {
    if (acting) return;
    const count = clients?.length ?? 0;
    const ok = await confirm({
      title: 'Unpair all devices?',
      message: `${count === 1 ? 'The paired device is' : `All ${count} paired devices are`} disconnected and removed. Each must pair again before it can stream.`,
      confirm: 'Unpair all',
      danger: true,
    });
    if (ok) {
      closeEditor();
      await run('unpair-all', () => api.clients.unpairAll(), 'Unpairing failed');
    }
  }

  /** The device's initial: its name says more than a guessed device kind. */
  const initial = (name: string) => [...name.trim()][0]?.toLocaleUpperCase() ?? '?';

  /** A row menu closes on a click outside it and on Escape, like other menus. */
  function menu(node: HTMLDetailsElement) {
    const outside = (event: MouseEvent) => {
      const target = event.target as Element;
      if (!node.open || node.contains(target)) return;
      // A confirm dialog a menu item opened is not "outside": its Cancel gives focus
      // back to that item, which must still be there. Checked in the capture phase,
      // before the Cancel handler closes the dialog.
      if (target.closest?.('dialog[open]')) return;
      const focused = node.contains(document.activeElement);
      node.open = false;
      if (focused) node.querySelector('summary')?.focus();
    };
    const escape = (event: KeyboardEvent) => {
      if (event.key !== 'Escape' || !node.open) return;
      node.open = false;
      node.querySelector('summary')?.focus();
    };
    document.addEventListener('click', outside, true);
    node.addEventListener('keydown', escape);
    return {
      destroy() {
        document.removeEventListener('click', outside, true);
        node.removeEventListener('keydown', escape);
      },
    };
  }

  async function resetNetworkHistory(client: Client) {
    await run(
      `network-reset:${client.uuid}`,
      () => api.clients.resetNetworkHistory(client.uuid),
      'Resetting network history failed',
    );
  }
</script>

{#snippet unpairAllAction()}
<details class="more" use:menu><summary>Manage<Icon name="chevron" size={14} /></summary><div class="menu-list"><Button variant="danger" size="sm" disabled={acting} busy={busy === 'unpair-all'} onclick={unpairAll}>Unpair all</Button></div></details>
{/snippet}

{#snippet addDevice()}
  {#if reviewOnly}
    <Button variant="primary" icon="link" onclick={showPairing}>Pair a device</Button>
  {:else if clients?.length}
    <a class="jump" href="#paired-devices">{clients.length} paired {clients.length === 1 ? 'device' : 'devices'} <Icon name="chevron" size={16} /></a>
  {/if}
{/snippet}

<header class="page-header devices-heading">
  <h1>Devices</h1>
  {@render addDevice()}
</header>

<!-- The list polled below tells the pairing panel when a device pairs. -->
{#if !reviewOnly}
  <PairPanel {clients} onrefresh={load} />
{/if}

<Panel
  id="paired-devices"
  title="Paired devices"
  actions={clients?.length ? unpairAllAction : undefined}
  flush
>

  {#if loadError}
    <div class="load-error notice danger" role="alert">
      <span>{clients ? 'Could not refresh the list' : 'Could not load devices'}: {loadError}</span>
      <Button size="sm" onclick={load}>Retry</Button>
    </div>
  {/if}

  {#if editedRemoved}
    <div class="notice warn load-error" role="alert">
      <span>This device is no longer paired, so your unsaved edits cannot be saved.</span>
      <Button size="sm" onclick={closeEditor}>Discard changes</Button>
    </div>
  {/if}
  {#if clients === null}
    {#if !loadError}<p class="placeholder muted">Loading devices…</p>{/if}
  {:else if clients.length === 0}
    <EmptyState icon="devices" title="No paired devices">
      <p>A device shows up here once it pairs.</p>
    </EmptyState>
  {:else}
    <ul class="devices">
      {#each clients as client (client.uuid)}
        {@const open = editing === client.uuid}
        <li class:open>
          <div class="device">
            <span class="avatar" class:connected={client.enabled && client.connected} aria-hidden="true">{initial(client.name)}</span>
            <div class="identity">
              <div class="title">
                <span class="name">{client.name}</span>
                {#if !client.enabled}<StatusPill status="idle" label="Disabled" />
                {:else if client.connected}<StatusPill status="ready" label="Connected" />
                {:else}<StatusPill status="offline" />{/if}
                {#if client.webrtc}<Badge>WebRTC</Badge>{/if}
              </div>
              <div class="meta muted">
                <div>
                  <span>Game access · {accessLabel(client.perm)}</span>
                  {#if client.enabled}
                    <p class="permission">{accessSummary(client.perm)}</p>
                  {/if}
                </div>
                {#if grantedLabels(client.perm)}
                  <details class="access-details"><summary>View permissions</summary><span>{grantedLabels(client.perm)}</span></details>
                {/if}
              </div>
              {#if client.network_loss_routes?.length}
                <p class="network-memory muted">
                  Recent video loss: future streams at {[...new Set(client.network_loss_routes.map((route) => route.address))].join(', ')} start with smaller packet bursts.
                  Expires within 24 hours; the normal rate is tested every second stream.
                </p>
              {/if}
              <ClientAgent {client} />
            </div>
            <div class="actions">
              <Button size="sm" disabled={acting} icon={open ? 'x' : accessOf(client.perm) === 'view' ? 'key' : 'settings'} onclick={() => toggleEditor(client.uuid)}>
                {open ? 'Close' : accessOf(client.perm) === 'view' ? 'Change access' : 'Settings'}<span class="visually-hidden"> {client.name}</span>
              </Button>
              <details class="more" use:menu><summary>More<span class="visually-hidden"> for {client.name}</span><Icon name="chevron" size={14} /></summary><div class="menu-list">
              {#if client.network_loss_routes?.length}
                <Button size="sm" disabled={acting} busy={busy === `network-reset:${client.uuid}`} onclick={() => resetNetworkHistory(client)}>
                  Reset network history<span class="visually-hidden"> for {client.name}</span>
                </Button>
              {/if}
              {#if client.connected}
                <Button size="sm" disabled={acting} busy={busy === `disconnect:${client.uuid}`} onclick={() => disconnect(client)}>
                  Disconnect<span class="visually-hidden"> {client.name}</span>
                </Button>
              {/if}

              <Button
                size="sm"
                variant="danger"
                disabled={acting}
                busy={busy === `unpair:${client.uuid}`}
                onclick={() => unpair(client)}
              >
                Unpair<span class="visually-hidden"> {client.name}</span>
              </Button>

              </div></details>
            </div>
          </div>
          {#if open}
            <DeviceEditor {client} {sleepUnavailable} {hibernateUnavailable} bind:dirty={editorDirty} bind:saving={editorSaving} disabled={busy !== ''} onsaved={load} />
          {/if}
        </li>
      {/each}
    </ul>
    <p class="work-link">
      <Icon name="lock" size={16} />
      <span>Work access is separate. <a href="/workstations#device-access" use:link>Review Device access in Workstations</a></span>
    </p>
  {/if}
</Panel>

{#if usbError || showUsb(clients, usbDevices)}
  <UsbDevices devices={usbDevices} error={usbError} busy={usbBusy} ondetach={detachUsb} />
{/if}

<style>
  .devices-heading {
    display: flex;
    align-items: center;
    justify-content: space-between;
    flex-wrap: wrap;
    gap: var(--space-2);
  }
  .jump {
    display: inline-flex;
    align-items: center;
    gap: var(--space-2);
    min-height: var(--control-height);
    color: var(--accent-text);
    font-weight: var(--weight-semibold);
    text-decoration: none;
  }
  .jump:hover { text-decoration: underline; }
  .jump :global(svg) { transform: rotate(90deg); }
  :global(#paired-devices) { --sticky-offset: calc(var(--bar-height) + var(--space-3)); }
  .permission { color: var(--ink-2); font-size: var(--text-sm); }
  /* Row menus: a quiet button that opens a small list over the page. */
  .more { position: relative; }
  .more > summary {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
    min-height: var(--control-height);
    padding: 0 var(--space-3);
    border-radius: var(--radius);
    color: var(--ink-2);
    font-size: var(--text-sm);
    font-weight: var(--weight-medium);
    list-style: none;
    transition: background var(--duration-fast);
  }
  .more > summary::-webkit-details-marker { display: none; }
  .more > summary::before,
  .more > summary::after { content: none; display: none; }
  .more > summary :global(svg) { transform: rotate(90deg); transition: transform var(--duration-fast) var(--ease-standard); }
  .more[open] > summary :global(svg) { transform: rotate(-90deg); }
  .more > summary:hover,
  .more[open] > summary { background: var(--sunken); color: var(--ink); }
  .menu-list {
    animation: console-enter var(--duration-fast) var(--ease-enter);
    position: absolute;
    right: 0;
    top: calc(100% + var(--space-1));
    z-index: var(--z-sticky);
    display: grid;
    gap: var(--space-2);
    min-width: 200px;
    padding: var(--space-2);
    background: var(--panel-raised);
    border: 1px solid var(--line);
    border-radius: var(--radius);
    box-shadow: var(--shadow-pop);
  }
  /* A menu reaches past the list's rounded clip while it is open. */
  .devices:has(.more[open]) { overflow: visible; }
  .avatar {
    flex: none;
    display: grid;
    place-items: center;
    width: 42px;
    height: 42px;
    border-radius: var(--radius);
    background: var(--sunken);
    border: 1px solid var(--line);
    color: var(--ink-2);
    font-family: var(--font-display);
    font-size: var(--text-md);
    font-weight: var(--weight-bold);
    transition:
      background-color var(--duration-fast) var(--ease-standard),
      border-color var(--duration-fast) var(--ease-standard),
      color var(--duration-fast) var(--ease-standard);
  }
  .avatar.connected {
    background: var(--ok-soft);
    border-color: var(--ok-line);
    color: var(--ok);
  }
  .open .avatar { background: var(--panel); }
  .network-memory {
    margin: var(--space-1) 0 0;
    font-size: var(--text-sm);
    max-width: 65ch;
  }
  .placeholder {
    padding: var(--space-5);
    font-size: var(--text-sm);
  }
  .load-error {
    align-items: center;
    justify-content: space-between;
    flex-wrap: wrap;
    margin: var(--space-3) var(--space-5);
  }
  .work-link {
    display: flex;
    align-items: baseline;
    gap: var(--space-2);
    color: var(--ink-2);
    padding: var(--space-4) var(--space-5);
    border-top: 1px solid var(--line);
    font-size: var(--text-sm);
  }
  .work-link :global(svg) { align-self: flex-start; margin-block-start: 2px; color: var(--muted); }
  .work-link a { color: var(--accent-text); font-weight: var(--weight-medium); }
  .devices {
    margin: 0;
    padding: 0;
    list-style: none;
    /* clip, not hidden, so the editor's sticky footer still sticks. */
    overflow: clip;
  }
  .devices > li + li {
    border-top: 1px solid var(--line);
  }
  .device {
    display: flex;
    align-items: flex-start;
    justify-content: space-between;
    gap: var(--space-3) var(--space-4);
    flex-wrap: wrap;
    padding: var(--space-4) var(--space-5);
    transition: background-color var(--duration-fast) var(--ease-standard);
  }
  .device:hover,
  .device:focus-within,
  .open .device {
    background: var(--sunken);
  }
  .identity {
    display: grid;
    gap: var(--space-1);
    flex: 1 1 260px;
    min-width: 0;
  }
  .title {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    flex-wrap: wrap;
  }
  .name {
    font-size: var(--text);
    font-weight: var(--weight-semibold);
    overflow-wrap: anywhere;
  }
  .meta {
    display: grid;
    gap: var(--space-1);
    font-size: var(--text-sm);
  }
  .access-details summary {
    display: inline-flex;
    align-items: center;
    min-height: var(--control-height);
    padding-block: 0;
    cursor: pointer;
    color: var(--accent-text);
    font-size: var(--text-xs);
    font-weight: var(--weight-semibold);
  }
  .access-details span {
    display: block;
    color: var(--ink-2);
    font-size: var(--text-xs);
    line-height: var(--leading-snug);
    padding-bottom: var(--space-1);
  }
  .actions {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    margin-left: auto;
    align-self: center;
  }
  @media (max-width: 520px) {
    .work-link { padding-inline: var(--space-4); }
    .device {
      padding: var(--space-4);
      align-items: flex-start;
    }
    /* Under the name, lined up with it rather than with the avatar. */
    .actions {
      flex: 1 0 100%;
      flex-wrap: wrap;
      padding-inline-start: calc(40px + var(--space-4));
      margin-left: 0;
    }
    .load-error {
      margin: var(--space-3) var(--space-4);
    }
  }
</style>
