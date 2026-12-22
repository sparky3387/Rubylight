<script lang="ts">
  import Badge from '../components/Badge.svelte';
  import Icon from '../components/Icon.svelte';
  import {
    formatTransferBytes,
    resolveWorkUploadDestination,
    type EffectiveWorkCapabilities,
    type WorkFileOffer,
    type WorkFileTransferState,
    type WorkFolderEntry,
    type WorkFolderListing,
    type WorkSharedFolder,
  } from '../lib/webrtc/work';

  export interface WorkTransferRecord {
    transferId: string;
    direction: 'upload' | 'download';
    name: string;
    state: WorkFileTransferState;
    bytesTransferred: number;
    totalBytes: number;
    message?: string;
    downloadUrl?: string;
  }

  let {
    capabilities,
    sharedFolders = [],
    activeShareId = null,
    listing = null,
    loadingFolder = false,
    loadingMore = false,
    folderError = '',
    offers = [],
    transfers = [],
    onselectshare,
    onbrowse,
    onloadmore,
    onrefresh,
    ondownload,
    onacceptoffer,
    ondeclineoffer,
    onuploadfiles,
    oncanceltransfer,
    onclose,
  }: {
    capabilities: EffectiveWorkCapabilities;
    sharedFolders?: WorkSharedFolder[];
    activeShareId?: number | null;
    listing?: WorkFolderListing | null;
    loadingFolder?: boolean;
    loadingMore?: boolean;
    folderError?: string;
    offers?: WorkFileOffer[];
    transfers?: WorkTransferRecord[];
    onselectshare: (shareId: number) => void;
    onbrowse: (shareId: number, path: string) => void;
    onloadmore?: (shareId: number, path: string, cursor: string) => void;
    onrefresh: () => void;
    ondownload: (shareId: number, entry: WorkFolderEntry) => void;
    onacceptoffer: (offer: WorkFileOffer) => void;
    ondeclineoffer: (offer: WorkFileOffer) => void;
    onuploadfiles: (files: File[], shareId: number | null, path: string) => void;
    oncanceltransfer: (transferId: string) => void;
    onclose: () => void;
  } = $props();

  const uid = $props.id();
  let fileInput = $state<HTMLInputElement>();
  let dragActive = $state(false);

  const activeShare = $derived(
    sharedFolders.find((folder) => folder.id === activeShareId) ?? sharedFolders[0] ?? null,
  );
  const hasWritableShare = $derived(sharedFolders.some((folder) => !folder.readOnly));
  const currentPath = $derived(
    listing && activeShare && listing.shareId === activeShare.id ? listing.path : '',
  );
  const parentPath = $derived.by(() => {
    if (!currentPath) return null;
    const idx = currentPath.lastIndexOf('/');
    return idx < 0 ? '' : currentPath.slice(0, idx);
  });
  const uploadDestination = $derived(
    resolveWorkUploadDestination({
      filesWrite: capabilities.filesWrite,
      clipboardWrite: capabilities.clipboardWrite,
      activeShare,
      path: currentPath,
      hasWritableShare,
    }),
  );
  const canUploadHere = $derived(uploadDestination.allowed);

  function percentFor(record: WorkTransferRecord): number {
    if (record.state === 'completed') return 100;
    if (record.totalBytes <= 0) return 0;
    return Math.min(100, Math.round((record.bytesTransferred / record.totalBytes) * 100));
  }

  function isActiveState(state: WorkFileTransferState): boolean {
    return state === 'offered' || state === 'accepted' || state === 'in_progress' || state === 'verifying';
  }

  function stateTone(state: WorkFileTransferState): 'ok' | 'warn' | 'danger' | 'neutral' | 'accent' {
    switch (state) {
      case 'completed':
        return 'ok';
      case 'in_progress':
      case 'verifying':
      case 'accepted':
        return 'accent';
      case 'cancelled':
        return 'warn';
      case 'failed':
      case 'rejected':
        return 'danger';
      default:
        return 'neutral';
    }
  }

  function stateLabel(state: WorkFileTransferState): string {
    switch (state) {
      case 'offered':
        return 'Offered';
      case 'accepted':
        return 'Starting';
      case 'in_progress':
        return 'Transferring';
      case 'verifying':
        return 'Verifying';
      case 'completed':
        return 'Completed';
      case 'cancelled':
        return 'Cancelled';
      case 'rejected':
        return 'Rejected';
      case 'failed':
        return 'Failed';
    }
  }

  function handlePickedFiles(event: Event & { currentTarget: HTMLInputElement }) {
    const input = event.currentTarget;
    const files = input.files ? Array.from(input.files) : [];
    input.value = '';
    if (!files.length || !uploadDestination.allowed) return;
    onuploadfiles(files, uploadDestination.shareId, uploadDestination.path);
  }

  function handleDragOver(event: DragEvent) {
    if (!canUploadHere) return;
    event.preventDefault();
    dragActive = true;
  }

  function handleDragLeave() {
    dragActive = false;
  }

  function handleDrop(event: DragEvent) {
    event.preventDefault();
    dragActive = false;
    if (!uploadDestination.allowed) return;
    const files = event.dataTransfer?.files ? Array.from(event.dataTransfer.files) : [];
    if (files.length) {
      onuploadfiles(files, uploadDestination.shareId, uploadDestination.path);
    }
  }
</script>

<aside class="files-panel" aria-labelledby="{uid}-title">
  <header class="panel-head">
    <div class="head-copy">
      <div class="head-row">
        <h2 id="{uid}-title">Files &amp; shared folders</h2>
        {#if capabilities.filesRead && capabilities.filesWrite}
          <Badge tone="accent">Read &amp; write</Badge>
        {:else if capabilities.filesRead}
          <Badge tone="neutral">Download only</Badge>
        {:else if capabilities.filesWrite}
          <Badge tone="neutral">Upload only</Badge>
        {/if}
      </div>
      <p class="sub">Browse owner-approved shared folders, download files, or upload with live progress.</p>
    </div>
    <button type="button" class="close-btn" aria-label="Close files panel" onclick={onclose}>
      <Icon name="x" size={16} />
    </button>
  </header>

  <!-- Shared folders browser -->
  <section class="section" aria-labelledby="{uid}-shares">
    <div class="section-head">
      <h3 id="{uid}-shares">Shared folders</h3>
      <button type="button" class="action-btn" onclick={onrefresh}>
        <Icon name="refresh" size={14} />
        <span>Refresh</span>
      </button>
    </div>

    {#if sharedFolders.length === 0}
      <p class="empty">
        No shared folders reported yet. Add shared folders in Rubylight Workstations setup on the PC, then refresh.
      </p>
    {:else}
      <div class="share-tabs" role="tablist" aria-label="Approved shared folders">
        {#each sharedFolders as folder (folder.id)}
          <button
            type="button"
            role="tab"
            aria-selected={activeShare?.id === folder.id}
            class="share-tab"
            class:selected={activeShare?.id === folder.id}
            onclick={() => onselectshare(folder.id)}
          >
            <Icon name="folder" size={14} />
            <span>{folder.name}</span>
            {#if folder.readOnly}
              <Badge tone="neutral">Read-only</Badge>
            {/if}
          </button>
        {/each}
      </div>

      {#if folderError}
        <div class="notice danger" role="alert">
          <Icon name="alert" size={16} />
          <span>{folderError}</span>
        </div>
      {/if}

      {#if activeShare}
        {#if capabilities.filesRead}
          <div class="path-bar">
            <button
              type="button"
              class="action-btn"
              disabled={loadingFolder || parentPath === null}
              onclick={() => parentPath !== null && onbrowse(activeShare.id, parentPath)}
            >
              <Icon name="up" size={14} />
              <span>Up</span>
            </button>
            <span class="mono breadcrumb">
              {activeShare.name}{currentPath ? `/${currentPath}` : ''}
            </span>
          </div>

          {#if loadingFolder}
            <p class="empty" role="status">Loading folder contents…</p>
          {:else if !listing || listing.shareId !== activeShare.id || listing.entries.length === 0}
            <p class="empty">This folder is empty.</p>
          {:else}
            <ul class="entry-list" aria-label="Folder contents">
              {#each listing.entries as entry (entry.path)}
                <li class="entry-row">
                  {#if entry.kind === 'directory'}
                    <button
                      type="button"
                      class="folder-entry"
                      onclick={() => onbrowse(activeShare.id, entry.path)}
                    >
                      <Icon name="folder" size={16} />
                      <span class="entry-name">{entry.name}</span>
                      <Icon name="chevron" size={14} />
                    </button>
                  {:else}
                    <div class="file-entry">
                      <div class="file-meta">
                        <Icon name="file" size={16} />
                        <div class="file-copy">
                          <span class="entry-name">{entry.name}</span>
                          <span class="entry-size num">{formatTransferBytes(entry.size)}</span>
                        </div>
                      </div>
                      <button
                        type="button"
                        class="action-btn"
                        onclick={() => ondownload(activeShare.id, entry)}
                      >
                        <Icon name="download" size={14} />
                        <span>Download</span>
                      </button>
                    </div>
                  {/if}
                </li>
              {/each}
            </ul>

            {#if listing.nextCursor && onloadmore}
              <div class="load-more-row">
                <button
                  type="button"
                  class="action-btn"
                  disabled={loadingMore || loadingFolder}
                  onclick={() => listing.nextCursor && onloadmore(activeShare.id, listing.path, listing.nextCursor)}
                >
                  <Icon name="refresh" size={14} />
                  <span>{loadingMore ? 'Loading more…' : 'Load more'}</span>
                </button>
              </div>
            {/if}
          {/if}
        {:else}
          <p class="empty">
            Upload-only permission: select a writable shared folder above to upload files. Folder browsing and downloads are not granted.
          </p>
        {/if}
      {/if}
    {/if}
  </section>

  <!-- Upload picker + drag-and-drop -->
  {#if capabilities.filesWrite}
    <section class="section" aria-labelledby="{uid}-upload">
      <h3 id="{uid}-upload">Upload files</h3>
      {#if !uploadDestination.allowed}
        <p class="empty" role="status">
          {#if activeShare?.readOnly}
            <strong>{activeShare.name}</strong> is read-only.
            {hasWritableShare
              ? 'Select a writable shared folder to upload files.'
              : capabilities.clipboardWrite
                ? 'No writable shared folder is currently configured.'
                : 'No writable shared folder is available, and clipboard uploads require Write clipboard permission.'}
          {:else}
            {uploadDestination.reason}
          {/if}
        </p>
      {:else}
        <div
          class="dropzone"
          class:drag-active={dragActive}
          role="region"
          aria-label="Drop files to upload to workstation"
          ondragover={handleDragOver}
          ondragleave={handleDragLeave}
          ondrop={handleDrop}
        >
          <Icon name="upload" size={20} />
          <p class="drop-copy">
            {#if uploadDestination.target === 'share'}
              Drag and drop files here to upload to {uploadDestination.shareName}, or pick from your device.
            {:else}
              Drag and drop files here to upload to the workstation clipboard, or pick from your device.
            {/if}
          </p>
          <button type="button" class="action-btn primary" onclick={() => fileInput?.click()}>
            <Icon name="upload" size={15} />
            <span>Choose files…</span>
          </button>
          <input
            bind:this={fileInput}
            class="visually-hidden"
            type="file"
            multiple
            aria-label="Choose files for workstation upload"
            onchange={handlePickedFiles}
          />
        </div>
      {/if}
    </section>
  {/if}

  <!-- Host file offers -->
  {#if capabilities.filesRead && offers.length > 0}
    <section class="section" aria-labelledby="{uid}-offers">
      <h3 id="{uid}-offers">Offered by host ({offers.length})</h3>
      <ul class="transfer-list">
        {#each offers as offer (offer.transferId)}
          <li class="transfer-card">
            <div class="transfer-head">
              <strong>
                {offer.files.length === 1 && offer.files[0]
                  ? offer.files[0].name
                  : `${offer.files.length} files`}
              </strong>
              <span class="entry-size num">{formatTransferBytes(offer.totalBytes)}</span>
            </div>
            <div class="transfer-actions">
              <button type="button" class="action-btn primary" onclick={() => onacceptoffer(offer)}>
                <Icon name="download" size={14} />
                <span>Download</span>
              </button>
              <button type="button" class="action-btn" onclick={() => ondeclineoffer(offer)}>
                Dismiss
              </button>
            </div>
          </li>
        {/each}
      </ul>
    </section>
  {/if}

  <!-- Active & recent transfers -->
  {#if transfers.length > 0}
    <section class="section" aria-labelledby="{uid}-transfers">
      <h3 id="{uid}-transfers">Transfers ({transfers.length})</h3>
      <ul class="transfer-list">
        {#each transfers as item (item.transferId)}
          {@const pct = percentFor(item)}
          <li class="transfer-card">
            <div class="transfer-head">
              <div class="transfer-title">
                <Badge tone="neutral">{item.direction === 'upload' ? 'Upload' : 'Download'}</Badge>
                <span class="entry-name">{item.name}</span>
              </div>
              <Badge tone={stateTone(item.state)}>{stateLabel(item.state)}</Badge>
            </div>

            {#if isActiveState(item.state)}
              <div class="progress-track" role="progressbar" aria-valuenow={pct} aria-valuemin="0" aria-valuemax="100">
                <div class="progress-fill" style:width={`${pct}%`}></div>
              </div>
            {/if}

            <div class="transfer-meta">
              <span class="entry-size num">
                {formatTransferBytes(item.bytesTransferred)}
                {#if item.totalBytes > 0} / {formatTransferBytes(item.totalBytes)} ({pct}%){/if}
              </span>
              <div class="transfer-actions">
                {#if isActiveState(item.state)}
                  <button
                    type="button"
                    class="action-btn danger"
                    onclick={() => oncanceltransfer(item.transferId)}
                  >
                    Cancel
                  </button>
                {:else if item.state === 'completed' && item.downloadUrl}
                  <a class="action-btn primary" href={item.downloadUrl} download={item.name}>
                    <Icon name="download" size={14} />
                    <span>Save file</span>
                  </a>
                {/if}
              </div>
            </div>
            {#if item.message}
              <p class="transfer-msg">{item.message}</p>
            {/if}
          </li>
        {/each}
      </ul>
    </section>
  {/if}
</aside>

<style>
  /* Opaque neutral panel with fine divider; strictly no stream-time blur. */
  .files-panel {
    display: grid;
    gap: var(--space-4);
    align-content: start;
    width: min(30rem, 100%);
    max-height: calc(100dvh - var(--bar-height) - var(--space-6));
    overflow-y: auto;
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
  .head-copy {
    display: grid;
    gap: var(--space-1);
    min-width: 0;
  }
  .head-row {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-2);
  }
  h2 {
    font-size: var(--text-md);
  }
  .sub {
    font-size: var(--text-xs);
    line-height: var(--leading-snug);
    color: var(--muted);
  }
  .close-btn {
    display: grid;
    place-items: center;
    flex: none;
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
  .section + .section {
    padding-top: var(--space-3);
    border-top: 1px solid var(--line);
  }
  .section-head {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
  }
  h3 {
    font-size: var(--text-xs);
    text-transform: uppercase;
    letter-spacing: var(--tracking-label);
    color: var(--muted);
  }
  .share-tabs {
    display: flex;
    flex-wrap: wrap;
    gap: var(--space-1-5);
  }
  .share-tab {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1-5);
    min-height: var(--control-height);
    padding: var(--space-1-5) var(--space-3);
    border: 1px solid var(--line-strong);
    border-radius: var(--radius-sm);
    background: var(--sunken);
    color: var(--ink);
    font-size: var(--text-xs);
    font-weight: var(--weight-medium);
    cursor: pointer;
  }
  .share-tab.selected {
    border-color: var(--accent);
    background: var(--accent-soft);
    color: var(--accent-text);
  }
  .path-bar {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-2);
  }
  .breadcrumb {
    flex: 1 1 160px;
    min-width: 0;
    font-size: var(--text-xs);
    color: var(--ink-2);
    overflow-wrap: anywhere;
  }
  .entry-list,
  .transfer-list {
    list-style: none;
    margin: 0;
    padding: 0;
    display: grid;
    gap: var(--space-1-5);
  }
  .entry-list {
    max-height: 220px;
    overflow-y: auto;
    border: 1px solid var(--line);
    border-radius: var(--radius);
    background: var(--sunken);
    padding: var(--space-1-5);
  }
  .load-more-row {
    display: flex;
    justify-content: flex-start;
  }
  .folder-entry {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    width: 100%;
    min-height: var(--control-height);
    padding: var(--space-2) var(--space-3);
    border: 1px solid transparent;
    border-radius: var(--radius-sm);
    background: var(--panel);
    color: var(--ink);
    font-size: var(--text-sm);
    text-align: left;
    cursor: pointer;
  }
  .folder-entry:hover {
    border-color: var(--line-strong);
    background: var(--panel-raised);
  }
  .file-entry {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    padding: var(--space-2) var(--space-3);
    border: 1px solid var(--line);
    border-radius: var(--radius-sm);
    background: var(--panel);
  }
  .file-meta {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    min-width: 0;
    flex: 1 1 160px;
  }
  .file-copy {
    display: grid;
    gap: 2px;
    min-width: 0;
  }
  .entry-name {
    font-size: var(--text-sm);
    font-weight: var(--weight-medium);
    color: var(--ink);
    overflow-wrap: anywhere;
    flex: 1;
  }
  .entry-size {
    font-size: var(--text-xs);
    color: var(--muted);
  }
  .dropzone {
    display: grid;
    justify-items: center;
    gap: var(--space-2);
    padding: var(--space-4);
    border: 1px dashed var(--line-strong);
    border-radius: var(--radius);
    background: var(--sunken);
    text-align: center;
    transition:
      border-color var(--duration-fast) var(--ease-standard),
      background var(--duration-fast) var(--ease-standard);
  }
  .dropzone.drag-active {
    border-color: var(--accent);
    background: var(--accent-soft);
  }
  .drop-copy {
    font-size: var(--text-xs);
    color: var(--ink-2);
    line-height: var(--leading-snug);
  }
  .transfer-card {
    display: grid;
    gap: var(--space-2);
    padding: var(--space-3);
    border: 1px solid var(--line);
    border-radius: var(--radius);
    background: var(--sunken);
  }
  .transfer-head,
  .transfer-meta {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
  }
  .transfer-title {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-1-5);
    min-width: 0;
    flex: 1;
  }
  .transfer-actions {
    display: flex;
    flex-wrap: wrap;
    gap: var(--space-1-5);
  }
  .progress-track {
    width: 100%;
    height: var(--space-2);
    border-radius: var(--radius-pill);
    background: var(--panel);
    border: 1px solid var(--line);
    overflow: hidden;
  }
  .progress-fill {
    height: 100%;
    background: var(--accent);
    transition: width var(--duration-fast) var(--ease-standard);
  }
  .transfer-msg {
    font-size: var(--text-xs);
    color: var(--ink-2);
  }
  .action-btn {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    gap: var(--space-1-5);
    min-height: var(--control-height);
    padding: var(--space-1-5) var(--space-3);
    border: 1px solid var(--line-strong);
    border-radius: var(--radius-sm);
    background: var(--panel-raised);
    color: var(--ink);
    font-size: var(--text-xs);
    font-weight: var(--weight-medium);
    text-decoration: none;
    cursor: pointer;
  }
  .action-btn:hover:not(:disabled) {
    background: var(--panel);
  }
  .action-btn.primary {
    background: var(--accent);
    border-color: var(--accent);
    color: var(--accent-ink);
  }
  .action-btn.primary:hover:not(:disabled) {
    background: var(--accent-strong);
    border-color: var(--accent-strong);
  }
  .action-btn.danger {
    border-color: var(--danger-line);
    color: var(--danger);
  }
  .action-btn.danger:hover:not(:disabled) {
    background: var(--danger-soft);
    border-color: var(--danger);
  }
  .action-btn:disabled {
    background: var(--sunken);
    border-color: var(--line);
    color: var(--muted);
    cursor: not-allowed;
  }
  .empty {
    font-size: var(--text-xs);
    color: var(--muted);
    line-height: var(--leading-snug);
  }
</style>
