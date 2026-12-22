<script lang="ts">
  // The Stream page's guests (docs/browser-guests.md): invite links, who watches, kick and
  // revoke. A link's token is shown once, right after it is made: the host keeps only its hash.
  import { onDestroy, onMount } from 'svelte';
  import Badge from '../Badge.svelte';
  import Button from '../Button.svelte';
  import CopyButton from '../CopyButton.svelte';
  import Dialog from '../Dialog.svelte';
  import Field from '../Field.svelte';
  import Input from '../Input.svelte';
  import InternetReach from './InternetReach.svelte';
  import Panel from '../Panel.svelte';
  import Select from '../Select.svelte';
  import {
    api,
    type CreatedInvite,
    type DisplayDevice,
    type GuestEntry,
    type GuestInvite,
    type GuestPermission,
    type GuestReach,
    type GuestsStatus,
  } from '../../lib/api';
  import { confirm, failed } from '../../lib/feedback.svelte';
  import { marked, poll } from '../../lib/format';
  import {
    CODECS,
    codecName,
    defaultChoice,
    fitChoice,
    optionFor,
    streamOptions,
    type Choice,
    type Codec,
    type StreamOption,
  } from '../../lib/webrtc/client';
  import {
    AUDIENCES,
    EXPIRIES,
    PERMISSIONS,
    UNITS,
    expiresIn,
    guestLink,
    guestPorts,
    suggestedAddress,
    lifetime,
    linkAddress,
    permissionLabel,
    addressProblem,
    withPort,
    type Audience,
    type Expiry,
  } from '../../lib/guests';

  let { localStreaming = false }: { localStreaming?: boolean } = $props();

  let status = $state.raw<GuestsStatus | null>(null);
  let loadError = $state('');
  let now = $state(Date.now() / 1000);

  let roomDialog = $state(false);
  let roomBusy = $state(false);
  let roomChoice = $state<Choice | null>(null);
  let roomOutput = $state('');
  let monitors = $state.raw<DisplayDevice[]>([]);

  const ROOM_CHOICE_KEY = 'butterpollo.guest-room';
  function savedRoomChoice(): Choice | null {
    try {
      const value = JSON.parse(localStorage.getItem(ROOM_CHOICE_KEY) ?? 'null') as Choice | null;
      return value && typeof value.codec === 'string' && [value.width, value.height, value.fps].every(Number.isInteger) ? value : null;
    } catch {
      return null;
    }
  }
  function saveRoomChoice(next: Choice | null) {
    if (!next) return;
    roomChoice = next;
    try {
      localStorage.setItem(ROOM_CHOICE_KEY, JSON.stringify(next));
    } catch {
      // Not remembered when site data is blocked.
    }
  }

  const roomOptions = $derived.by((): StreamOption[] => {
    const caps = status?.room_options?.capabilities;
    if (!status?.room_options?.enabled || !caps) return [];
    try {
      return streamOptions(caps, CODECS.map((c) => c.id));
    } catch {
      return [];
    }
  });
  const roomCodecOptions = $derived(
    CODECS.filter((c) => roomOptions.some((o) => o.codec === c.id)).map((c) => ({ value: c.id, label: c.name })),
  );
  const roomSizeOptions = $derived(
    roomOptions
      .filter((o) => o.codec === roomChoice?.codec)
      .sort((a, b) => a.width * a.height - b.width * b.height)
      .map((o) => ({ value: `${o.width}x${o.height}`, label: `${o.width}×${o.height}` })),
  );
  const roomRateOptions = $derived(
    (roomOptions.find((o) => o.codec === roomChoice?.codec && o.width === roomChoice?.width && o.height === roomChoice?.height)?.frameRates ?? []).map((f) => ({
      value: String(f),
      label: `${f} fps`,
    })),
  );
  const physicalMonitors = $derived(monitors.filter((m) => !m.virtual));
  const roomMonitorOptions = $derived([
    { value: '', label: 'Primary / configured monitor' },
    ...physicalMonitors.map((m) => ({
      value: m.display_name,
      label: `${m.friendly_name || m.display_name}${m.primary ? ' (Primary)' : ''}`,
    })),
  ]);
  const pickRoomCodec = (codec: string) =>
    roomChoice && saveRoomChoice(fitChoice(roomOptions, { ...roomChoice, codec: codec as Codec }));
  function pickRoomSize(size: string) {
    const [width, height] = size.split('x').map(Number);
    if (roomChoice) saveRoomChoice(fitChoice(roomOptions, { ...roomChoice, width: width!, height: height! }));
  }
  const pickRoomRate = (fps: string) => roomChoice && saveRoomChoice({ ...roomChoice, fps: Number(fps) });
  const activeRoom = $derived(status?.room ?? null);
  const canOpenRoom = $derived(!localStreaming && !activeRoom && !status?.streaming && roomOptions.length > 0);
  const roomMonitorLabel = (output: string | null | undefined) => {
    if (!output) return null;
    const found = physicalMonitors.find((m) => m.display_name === output || m.device_id === output);
    return found ? found.friendly_name || found.display_name : output;
  };

  let open = $state(false);
  // Strings, as the selects bind them.
  let permission = $state<string>('controller');
  let expiry = $state<string>('24h');
  let amount = $state<string | number | null>(2);
  let unit = $state('3600');
  let creating = $state(false);
  let created = $state.raw<CreatedInvite | null>(null);
  let address = $state('');
  /** The address the link starts with, so only one the owner typed is remembered. */
  let suggested = '';
  /** Where the guests are; "On the internet" maps the guest ports and finds the public address. */
  let audience = $state<string>('local');
  /** What the router did with the guest ports, for "On the internet". */
  let reach = $state.raw<GuestReach | null>(null);
  /** The owner typed over the address the host found: it stays. */
  let typed = $state(false);
  /** Counts audience changes, so an answer for an earlier choice is dropped. */
  let asked = 0;
  let alive = true;
  let reachTimer: ReturnType<typeof setTimeout> | undefined;
  let stopReachWait: (() => void) | null = null;

  function clearReachWait() {
    if (reachTimer !== undefined) {
      clearTimeout(reachTimer);
      reachTimer = undefined;
    }
    stopReachWait?.();
    stopReachWait = null;
  }

  function waitReach(ms: number): Promise<void> {
    clearReachWait();
    return new Promise((resolve) => {
      stopReachWait = resolve;
      reachTimer = setTimeout(() => {
        reachTimer = undefined;
        stopReachWait = null;
        resolve();
      }, ms);
    });
  }

  /** The address and port the link was made for. */
  let linked = $state('');

  const seconds = $derived(lifetime(expiry as Expiry, Number(amount), Number(unit)));
  const port = $derived(status?.port ?? null);
  const internet = $derived(audience === 'internet');
  /** Typed address, or the discovered internet address when cleared so the user can clear without snap-back. */
  const effectiveAddress = $derived(address.trim() || (internet ? (reach?.address ?? '') : ''));
  // "On the internet" with no address: the router's answer is pending, or nothing reaches this PC
  // (InternetReach says so); Create stays off until there is one.
  const addressError = $derived(
    port === null
      ? 'The guest port is unknown'
      : internet && !effectiveAddress
        ? reach && !reach.checking
          ? 'Type a public address or DNS name the guest ports are forwarded to'
          : undefined
        : addressProblem(effectiveAddress),
  );
  const addressMissing = $derived(!effectiveAddress);
  const link = $derived(created ? guestLink(linked, created.token) : '');
  const guests = $derived(status?.guests ?? []);
  const invites = $derived(status?.invites ?? []);
  const portNames = $derived(guestPorts(port, status?.media_ports ?? []));

  const ADDRESS_KEY = 'butterpollo.guest-address';
  /** An address typed for guests on the internet (such as a DNS name), kept apart from the local one. */
  const INTERNET_ADDRESS_KEY = 'butterpollo.guest-address.internet';
  const addressKey = (value: string) => (value === 'internet' ? INTERNET_ADDRESS_KEY : ADDRESS_KEY);
  // A browser that blocks site data throws on localStorage: the address then lasts for this visit.
  function savedAddress(value = 'local'): string | null {
    try {
      return localStorage.getItem(addressKey(value));
    } catch {
      return null;
    }
  }
  /** Remembers an address the owner typed over the one the dialog found, and forgets it when they
   * take the found one again. */
  function rememberAddress() {
    const found = audience === 'internet' ? (reach?.address ?? '') : suggested;
    const chosen = effectiveAddress;
    try {
      if (chosen && chosen !== found) localStorage.setItem(addressKey(audience), chosen);
      else localStorage.removeItem(addressKey(audience));
    } catch {
      // Not remembered; see savedAddress().
    }
  }

  let latestLoad = 0;

  async function load() {
    const id = ++latestLoad;
    try {
      const next = await api.guests.status();
      if (!alive || id !== latestLoad) return;
      status = next;
      now = Date.now() / 1000;
      loadError = '';
    } catch (cause) {
      if (!alive || id !== latestLoad) return;
      loadError = cause instanceof Error ? cause.message : String(cause);
    }
  }

  async function invite() {
    created = null;
    open = true;
    if (port === null) return;
    let lan: string[] = [];
    try {
      lan = (await api.guests.addresses()).addresses;
    } catch (cause) {
      if (alive) failed('Reading this PC\'s addresses failed', cause);
    }
    if (!alive || !open) return;
    suggested = linkAddress(location, lan, port);
    address = savedAddress() ?? suggested;
    if (audience === 'internet') void chooseAudience('internet');
  }

  /** "On the internet" asks the router for the guest ports and waits for its answer while the
   * dialog stays open, then puts the public address in the link, unless the owner typed one
   * there before (remembered) or since. */
  async function chooseAudience(value: string) {
    audience = value;
    const ask = ++asked;
    clearReachWait();
    typed = false;
    if (value !== 'internet') {
      reach = null;
      address = savedAddress() ?? suggested;
      return;
    }
    reach = null;
    const saved = savedAddress('internet');
    address = saved ?? '';
    typed = saved !== null;
    try {
      let answer = await api.guests.prepareInternet();
      // A round can take a while (no UPnP router, several IPv6 addresses): keep asking every
      // second, then every three.
      for (let tries = 0; answer.checking && alive && ask === asked && open; tries++) {
        await waitReach(tries < 20 ? 1000 : 3000);
        if (!alive || ask !== asked || !open) return;
        // Background reachability checks carry X-Rubylight-Poll so an open dialog doesn't prevent idle sleep.
        answer = await marked(() => api.guests.internet());
      }
      if (!alive || ask !== asked || !open) return;
      reach = answer;
      if (!typed) address = suggestedAddress(value as Audience, suggested, answer);
    } catch (cause) {
      if (alive && ask === asked) failed('Asking the router failed', cause);
    }
  }

  async function create() {
    if (seconds === null || creating || addressError || addressMissing || port === null) return;
    creating = true;
    try {
      const target = withPort(effectiveAddress, port);
      const made = await api.guests.invite(permission as GuestPermission, seconds, target, internet);
      linked = target;
      rememberAddress();
      created = made;
      void load();
    } catch (cause) {
      failed('Creating the link failed', cause);
    } finally {
      creating = false;
    }
  }

  function done() {
    open = false;
  }

  async function kick(guest: GuestEntry) {
    try {
      await api.guests.kick(guest.id);
    } catch (cause) {
      failed(`Removing ${guest.name} failed`, cause);
    }
    void load();
  }

  async function revoke(invite: GuestInvite) {
    const watching = joinedWith(invite);
    if (watching > 0) {
      const ok = await confirm({
        title: 'Revoke this link?',
        message: `${watching} ${watching === 1 ? 'guest is' : 'guests are'} watching through this link right now. Revoking it disconnects ${watching === 1 ? 'them' : 'them all'} from the stream.`,
        confirm: 'Revoke link',
        danger: true,
      });
      if (!ok) return;
    }
    try {
      await api.guests.revoke(invite.id);
    } catch (cause) {
      failed('Revoking the link failed', cause, 'danger');
    }
    void load();
  }

  async function openRoomDialog() {
    // Prefer H.264 by default so any guest browser can play without extra codec support.
    const next = defaultChoice(roomOptions, ['h264', 'av1', 'hevc'], roomChoice ?? savedRoomChoice());
    if (next) roomChoice = next;
    roomDialog = true;
    try {
      const list = await api.displays.devices();
      if (alive) monitors = list;
    } catch {
      if (alive) monitors = [];
    }
  }

  async function startRoom() {
    if (!roomChoice || roomBusy) return;
    const matched = optionFor(roomOptions, roomChoice);
    roomBusy = true;
    try {
      await api.guests.startRoom({
        codec: roomChoice.codec,
        width: roomChoice.width,
        height: roomChoice.height,
        fps: roomChoice.fps,
        bitrate_kbps: matched?.bitrateKbps,
        output: roomOutput || undefined,
      });
      roomDialog = false;
      await load();
    } catch (cause) {
      failed('Opening this PC to guests failed', cause, 'danger');
    } finally {
      roomBusy = false;
    }
  }

  async function stopRoom() {
    if (roomBusy) return;
    roomBusy = true;
    try {
      await api.guests.stopRoom();
      await load();
    } catch (cause) {
      failed('Closing guest access failed', cause, 'danger');
    } finally {
      roomBusy = false;
    }
  }

  const joinedWith = (invite: GuestInvite) => guests.filter((g) => g.invite === invite.id).length;

  $effect(() => {
    if (!open) clearReachWait();
  });

  onMount(() => poll(load, 3000));
  onDestroy(() => {
    alive = false;
    open = false;
    asked++;
    clearReachWait();
  });
</script>

<Panel title="Guests" flush>
  {#snippet actions()}
    {#if activeRoom}
      <Button variant="danger" size="sm" icon="stop" busy={roomBusy} onclick={stopRoom}>Stop</Button>
    {:else if canOpenRoom}
      <Button variant="secondary" size="sm" icon="monitor" onclick={openRoomDialog}>Open this PC</Button>
    {/if}
    <Button variant="primary" size="sm" icon="link" onclick={invite}>Invite</Button>
  {/snippet}
  {#if activeRoom}
    {@const monitor = roomMonitorLabel(activeRoom.output)}
    <div class="room-banner" role="status">
      <div class="room-summary">
        <Badge tone="live">Open to guests</Badge>
        <span class="name">{codecName(activeRoom.codec)} · {activeRoom.width}×{activeRoom.height} · {activeRoom.fps} fps{monitor ? ` · ${monitor}` : ''}</span>
      </div>
      <p class="muted when">Streaming this PC's screen straight to browser guests. Your monitor and speakers stay untouched, and starting a normal stream ends it.</p>
    </div>
  {/if}
  {#if loadError && !status}
    <p class="notice danger row" role="alert">{loadError}</p>
  {:else if !guests.length && !invites.length}
    <p class="muted row">{activeRoom ? 'No guests watching yet. Share an invite link to let them join.' : 'No guests'}</p>
  {:else}
    <ul class="list" aria-label="Guests and links">
      {#each guests as guest (guest.id)}
        <li>
          <span class="name">{guest.name}</span>
          <Badge tone="live">Watching</Badge>
          <Badge>{permissionLabel(guest.permission)}</Badge>
          <Button size="sm" variant="secondary" onclick={() => kick(guest)}>Kick<span class="visually-hidden"> {guest.name}</span></Button>
        </li>
      {/each}
      {#each invites as invite (invite.id)}
        {@const joined = joinedWith(invite)}
        <li>
          <span class="name">Link</span>
          {#if invite.internet}<Badge tone="accent">Internet</Badge>{/if}
          <Badge>{permissionLabel(invite.permission)}</Badge>
          <span class="muted when">{invite.expires <= now ? 'Expired' : `Expires ${expiresIn(invite.expires, now)}`}{joined ? ` · ${joined} watching` : ''}</span>
          <Button size="sm" variant="danger" onclick={() => revoke(invite)}>Revoke</Button>
        </li>
      {/each}
    </ul>
  {/if}
</Panel>

<Dialog bind:open title={created ? 'Invite link' : 'Invite a guest'} dismissible={!creating}>
  {#if created}
    <div class="form">
      <Field label="Link" id="guest-link">
        <div class="copy">
          <Input id="guest-link" value={link} mono readonly />
          <CopyButton value={link} label="Copy link" what="the invite link" showLabel />
        </div>
      </Field>
      <p class="muted when">{permissionLabel(created.invite.permission)} · expires {expiresIn(created.invite.expires)}</p>
    </div>
  {:else}
    <div class="form">
      <Field
        label="Guests can"
        id="guest-permission"
        hint={permission === 'controller-keyboard-mouse'
          ? 'Their keyboard and mouse control this PC, outside the game too. Anyone who gets the link, or reads it past a certificate warning, can use it.'
          : undefined}
      >
        <Select id="guest-permission" bind:value={permission} options={[...PERMISSIONS]} />
      </Field>
      <Field label="Link expires after" id="guest-expiry">
        <Select id="guest-expiry" bind:value={expiry} options={[...EXPIRIES]} />
      </Field>
      {#if expiry === 'custom'}
        <div class="custom">
          <Field label="Amount" id="guest-amount" error={seconds === null ? '5 minutes to 7 days' : undefined}>
            <Input id="guest-amount" type="number" min="1" step="1" bind:value={amount} invalid={seconds === null} />
          </Field>
          <Field label="Unit" id="guest-unit">
            <Select id="guest-unit" bind:value={unit} options={[...UNITS]} />
          </Field>
        </div>
      {/if}
      <Field label="Guests are" id="guest-audience">
        <Select id="guest-audience" value={audience} options={[...AUDIENCES]} onchange={chooseAudience} />
      </Field>
      {#if internet}
        <InternetReach {reach} ports={portNames} />
      {/if}
      <Field
        label="Address"
        id="guest-address"
        error={addressError}
        hint={internet && reach?.address
          ? typed && address.trim() && address.trim() !== reach.address
            ? `Your own address. Clear it and the link uses ${reach.address}, which Rubylight found.`
            : 'Found automatically. Type your own address or DNS name to use that instead.'
          : undefined}
      >
        <Input
          id="guest-address"
          bind:value={address}
          placeholder={internet && reach?.address ? reach.address : undefined}
          oninput={() => {
            typed = !!address.trim();
          }}
          mono
          invalid={!!addressError}
          spellcheck="false"
          autocomplete="off"
        />
      </Field>
    </div>
  {/if}
  {#snippet actions()}
    {#if created}
      <Button variant="primary" onclick={done}>Done</Button>
    {:else}
      <Button variant="secondary" disabled={creating} onclick={() => (open = false)}>Cancel</Button>
      <Button variant="primary" icon="link" busy={creating} disabled={seconds === null || !!addressError || addressMissing} onclick={create}>Create link</Button>
    {/if}
  {/snippet}
</Dialog>

<Dialog bind:open={roomDialog} title="Open this PC to guests" dismissible={!roomBusy}>
  <div class="form">
    <p class="muted when">Guests watch this PC's screen in their browser without starting a stream in this tab. Your display mode, layout, running apps and PC speakers stay untouched.</p>
    {#if roomChoice}
      <Field label="Codec" id="guest-room-codec" hint="H.264 works in every browser; AV1 gives better quality at lower bitrates.">
        <Select id="guest-room-codec" value={roomChoice.codec} options={roomCodecOptions} onchange={pickRoomCodec} />
      </Field>
      <Field label="Resolution" id="guest-room-size">
        <Select id="guest-room-size" value="{roomChoice.width}x{roomChoice.height}" options={roomSizeOptions} onchange={pickRoomSize} />
      </Field>
      <Field label="Frame rate" id="guest-room-fps">
        <Select id="guest-room-fps" value={String(roomChoice.fps)} options={roomRateOptions} onchange={pickRoomRate} />
      </Field>
    {/if}
    {#if physicalMonitors.length > 1}
      <Field label="Monitor" id="guest-room-monitor">
        <Select id="guest-room-monitor" bind:value={roomOutput} options={roomMonitorOptions} />
      </Field>
    {/if}
  </div>
  {#snippet actions()}
    <Button variant="secondary" disabled={roomBusy} onclick={() => (roomDialog = false)}>Cancel</Button>
    <Button variant="primary" icon="monitor" busy={roomBusy} disabled={!roomChoice} onclick={startRoom}>Open to guests</Button>
  {/snippet}
</Dialog>

<style>
  .room-banner {
    display: grid;
    gap: var(--space-1);
    padding: var(--space-3) var(--space-4);
    border-bottom: 1px solid var(--line);
  }
  .room-summary {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: var(--space-2);
  }
  .room-banner p {
    margin: 0;
  }
  .row {
    margin: 0;
    padding: var(--space-3) var(--space-4);
  }
  .list {
    list-style: none;
    margin: 0;
    padding: 0;
  }
  .list li {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: var(--space-3);
    padding: var(--space-3) var(--space-4);
    border-top: 1px solid var(--line);
  }
  .list li:first-child {
    border-top: 0;
  }
  .name {
    flex: 1;
    min-width: 0;
    font-weight: var(--weight-semibold);
    overflow-wrap: anywhere;
  }
  .when {
    font-size: var(--text-sm);
  }
  .form {
    display: grid;
    gap: var(--space-4);
  }
  .form p {
    margin: 0;
  }
  .custom {
    display: grid;
    grid-template-columns: 1fr 1fr;
    gap: var(--space-3);
  }
  .copy {
    display: flex;
    gap: var(--space-2);
    align-items: center;
  }
  .copy :global(input) {
    flex: 1;
    min-width: 0;
  }
</style>
