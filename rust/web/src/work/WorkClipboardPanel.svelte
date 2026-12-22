<script lang="ts">
  import Badge from '../components/Badge.svelte';
  import Icon from '../components/Icon.svelte';
  import {
    ALLOWED_CLIPBOARD_IMAGE_MIMES,
    formatTransferBytes,
    transcodeClipboardImageToPng,
    type EffectiveWorkCapabilities,
    type WorkBrowserCapabilities,
    type WorkClipboardImage,
  } from '../lib/webrtc/work';

  let {
    capabilities,
    browserCaps,
    attachmentToken = 0,
    attachmentSignal = null,
    receivedText = '',
    receivedImage = null,
    statusMessage = '',
    onsendtext,
    onsendimage,
    onrequesttext,
    onrequestimage,
    onclose,
  }: {
    capabilities: EffectiveWorkCapabilities;
    browserCaps: WorkBrowserCapabilities;
    attachmentToken?: number;
    attachmentSignal?: AbortSignal | null;
    receivedText?: string;
    receivedImage?: WorkClipboardImage | null;
    statusMessage?: string;
    onsendtext: (text: string) => Promise<void> | void;
    onsendimage: (mime: string, bytes: Uint8Array) => Promise<void> | void;
    onrequesttext: () => Promise<void> | void;
    onrequestimage: () => Promise<void> | void;
    onclose: () => void;
  } = $props();

  const uid = $props.id();

  let draftText = $state('');
  let localFeedback = $state('');
  let localError = $state('');
  let busy = $state(false);
  let imageInput = $state<HTMLInputElement>();
  let syncedToken = -1;

  $effect(() => {
    if (attachmentToken !== syncedToken) {
      syncedToken = attachmentToken;
      draftText = '';
      localFeedback = '';
      localError = '';
      busy = false;
    }
  });

  function isTokenActive(token: number, signal: AbortSignal | null): boolean {
    return token === attachmentToken && !signal?.aborted;
  }

  const canWrite = $derived(capabilities.clipboardWrite);
  const canRead = $derived(capabilities.clipboardRead);
  const canImage = $derived(capabilities.clipboardImage === true);
  const receivedImageUrl = $derived(
    receivedImage && receivedImage.mime === 'image/png' && receivedImage.dataBase64
      ? `data:image/png;base64,${receivedImage.dataBase64}`
      : '',
  );

  async function handleSendDraftText() {
    localError = '';
    localFeedback = '';
    if (!canWrite || !draftText) return;
    const token = attachmentToken;
    const signal = attachmentSignal;
    const text = draftText;
    busy = true;
    try {
      await onsendtext(text);
      if (!isTokenActive(token, signal)) return;
      localFeedback = `Sent ${text.length} characters to workstation clipboard.`;
    } catch (error) {
      if (!isTokenActive(token, signal)) return;
      localError = error instanceof Error ? error.message : String(error);
    } finally {
      if (isTokenActive(token, signal)) busy = false;
    }
  }

  async function handlePasteBrowserText() {
    localError = '';
    localFeedback = '';
    if (!canWrite) return;
    if (typeof navigator === 'undefined' || !navigator.clipboard?.readText) {
      localError = 'This browser requires pasting into the box below with Ctrl+V.';
      return;
    }
    const token = attachmentToken;
    const signal = attachmentSignal;
    busy = true;
    try {
      let text: string;
      try {
        text = await navigator.clipboard.readText();
      } catch {
        if (!isTokenActive(token, signal)) return;
        localError = 'Browser blocked clipboard read. Paste directly into the text box below instead.';
        return;
      }
      if (!isTokenActive(token, signal)) return;
      draftText = text;
      await onsendtext(text);
      if (!isTokenActive(token, signal)) return;
      localFeedback = 'Sent browser clipboard text to workstation.';
    } catch (error) {
      if (!isTokenActive(token, signal)) return;
      localError = error instanceof Error ? error.message : String(error);
    } finally {
      if (isTokenActive(token, signal)) busy = false;
    }
  }

  async function sendImageBlob(blob: Blob, token = attachmentToken, signal = attachmentSignal) {
    localError = '';
    localFeedback = '';
    if (!canWrite || !canImage || !isTokenActive(token, signal)) return;
    busy = true;
    try {
      const { bytes } = await transcodeClipboardImageToPng(blob);
      if (!isTokenActive(token, signal)) return;
      await onsendimage('image/png', bytes);
      if (!isTokenActive(token, signal)) return;
      localFeedback = `Sent PNG image (${formatTransferBytes(bytes.byteLength)}) to workstation.`;
    } catch (error) {
      if (!isTokenActive(token, signal)) return;
      localError = error instanceof Error ? error.message : String(error);
    } finally {
      if (isTokenActive(token, signal)) busy = false;
    }
  }

  async function handlePasteBrowserImage() {
    localError = '';
    localFeedback = '';
    if (!canWrite || !canImage) return;
    if (typeof navigator === 'undefined' || typeof navigator.clipboard?.read !== 'function') {
      localError = 'This browser does not allow direct image clipboard reads. Paste with Ctrl+V in the box or choose an image file.';
      return;
    }
    const token = attachmentToken;
    const signal = attachmentSignal;
    busy = true;
    try {
      let items: ClipboardItems;
      try {
        items = await navigator.clipboard.read();
      } catch {
        if (!isTokenActive(token, signal)) return;
        localError = 'Browser blocked image clipboard read. Use Ctrl+V inside the paste box or choose an image file.';
        return;
      }
      if (!isTokenActive(token, signal)) return;
      for (const item of items) {
        const mime = item.types.find((type) => ALLOWED_CLIPBOARD_IMAGE_MIMES.has(type.toLowerCase()));
        if (mime) {
          const blob = await item.getType(mime);
          if (!isTokenActive(token, signal)) return;
          await sendImageBlob(blob, token, signal);
          return;
        }
      }
      if (!isTokenActive(token, signal)) return;
      localError = 'No PNG, JPEG or WebP image was found on your local clipboard.';
    } catch (error) {
      if (!isTokenActive(token, signal)) return;
      localError = error instanceof Error ? error.message : String(error);
    } finally {
      if (isTokenActive(token, signal)) busy = false;
    }
  }

  function handleDraftPaste(event: ClipboardEvent) {
    if (!canWrite || !canImage) return;
    const items = event.clipboardData?.items;
    if (!items) return;
    const token = attachmentToken;
    const signal = attachmentSignal;
    for (const item of items) {
      if (item.kind === 'file' && ALLOWED_CLIPBOARD_IMAGE_MIMES.has(item.type.toLowerCase())) {
        const file = item.getAsFile();
        if (file) {
          event.preventDefault();
          void sendImageBlob(file, token, signal);
          return;
        }
      }
    }
  }

  async function handleImagePicked(event: Event & { currentTarget: HTMLInputElement }) {
    const input = event.currentTarget;
    const file = input.files?.[0];
    input.value = '';
    if (!file) return;
    await sendImageBlob(file, attachmentToken, attachmentSignal);
  }

  async function handleRequestText() {
    localError = '';
    localFeedback = '';
    if (!canRead) return;
    const token = attachmentToken;
    const signal = attachmentSignal;
    busy = true;
    try {
      await onrequesttext();
    } catch (error) {
      if (!isTokenActive(token, signal)) return;
      localError = error instanceof Error ? error.message : String(error);
    } finally {
      if (isTokenActive(token, signal)) busy = false;
    }
  }

  async function handleRequestImage() {
    localError = '';
    localFeedback = '';
    if (!canRead || !canImage) return;
    const token = attachmentToken;
    const signal = attachmentSignal;
    busy = true;
    try {
      await onrequestimage();
    } catch (error) {
      if (!isTokenActive(token, signal)) return;
      localError = error instanceof Error ? error.message : String(error);
    } finally {
      if (isTokenActive(token, signal)) busy = false;
    }
  }

  async function handleCopyReceivedText() {
    localError = '';
    localFeedback = '';
    if (!receivedText) return;
    if (typeof navigator === 'undefined' || !navigator.clipboard?.writeText) {
      localError = 'Select and copy the text box manually in this browser.';
      return;
    }
    const token = attachmentToken;
    const signal = attachmentSignal;
    try {
      await navigator.clipboard.writeText(receivedText);
      if (!isTokenActive(token, signal)) return;
      localFeedback = 'Copied workstation text to local clipboard.';
    } catch {
      if (!isTokenActive(token, signal)) return;
      localError = 'Browser blocked clipboard write. Copy directly from the preview box.';
    }
  }

  async function handleCopyReceivedImage() {
    localError = '';
    localFeedback = '';
    if (!receivedImage || receivedImage.bytes.byteLength === 0) return;
    if (
      typeof navigator === 'undefined' ||
      typeof navigator.clipboard?.write !== 'function' ||
      typeof ClipboardItem === 'undefined'
    ) {
      localError = 'Direct image copy is unavailable in this browser. Use Save image instead.';
      return;
    }
    const token = attachmentToken;
    const signal = attachmentSignal;
    try {
      // Construct Blob directly from already-decoded bytes — never call fetch(data:...),
      // which violates production CSP (`connect-src 'self'`).
      const copy = new Uint8Array(receivedImage.bytes.byteLength);
      copy.set(receivedImage.bytes);
      const blob = new Blob([copy.buffer], { type: 'image/png' });
      await navigator.clipboard.write([new ClipboardItem({ 'image/png': blob })]);
      if (!isTokenActive(token, signal)) return;
      localFeedback = 'Copied workstation image to local clipboard.';
    } catch {
      if (!isTokenActive(token, signal)) return;
      localError = 'Browser blocked image clipboard write. Use Save image instead.';
    }
  }

  function handleSaveReceivedImage() {
    if (!receivedImage || !receivedImageUrl) return;
    const anchor = document.createElement('a');
    anchor.href = receivedImageUrl;
    anchor.download = 'workstation-clipboard.png';
    anchor.click();
    localFeedback = 'Saved workstation-clipboard.png.';
  }
</script>

<aside class="clip-panel" aria-labelledby="{uid}-title">
  <header class="panel-head">
    <div class="head-copy">
      <div class="head-row">
        <h2 id="{uid}-title">Clipboard</h2>
        {#if canWrite && canRead}
          <Badge tone="accent">Two-way</Badge>
        {:else if canWrite}
          <Badge tone="neutral">Send only</Badge>
        {:else if canRead}
          <Badge tone="neutral">Receive only</Badge>
        {/if}
      </div>
      <p class="sub">Explicit gesture only — Rubylight never reads your browser clipboard in the background.</p>
    </div>
    <button type="button" class="close-btn" aria-label="Close clipboard panel" onclick={onclose}>
      <Icon name="x" size={16} />
    </button>
  </header>

  {#if localError}
    <div class="notice danger" role="alert">
      <Icon name="alert" size={16} />
      <span>{localError}</span>
    </div>
  {:else if localFeedback || statusMessage}
    <div class="notice" role="status">
      <span>{localFeedback || statusMessage}</span>
    </div>
  {/if}

  {#if canWrite}
    <section class="section" aria-labelledby="{uid}-send">
      <h3 id="{uid}-send">Send to workstation</h3>
      <label class="visually-hidden" for="{uid}-draft">Text or image to send to workstation</label>
      <textarea
        id="{uid}-draft"
        class="textarea"
        rows="3"
        bind:value={draftText}
        onpaste={handleDraftPaste}
        placeholder={canImage
          ? 'Type or press Ctrl+V to paste text or an image…'
          : 'Type or press Ctrl+V to paste text…'}
      ></textarea>
      <div class="btn-row">
        <button type="button" class="action-btn primary" disabled={busy || !draftText} onclick={() => void handleSendDraftText()}>
          <Icon name="copy" size={15} />
          <span>Send text</span>
        </button>
        {#if browserCaps.clipboardRead}
          <button type="button" class="action-btn" disabled={busy} onclick={() => void handlePasteBrowserText()}>
            <span>Paste browser text</span>
          </button>
        {/if}
      </div>

      {#if canImage}
        <div class="btn-row">
          {#if browserCaps.clipboardImageRead}
            <button type="button" class="action-btn" disabled={busy} onclick={() => void handlePasteBrowserImage()}>
              <Icon name="image" size={15} />
              <span>Paste image</span>
            </button>
          {/if}
          <button type="button" class="action-btn" disabled={busy} onclick={() => imageInput?.click()}>
            <Icon name="upload" size={15} />
            <span>Choose image…</span>
          </button>
          <input
            bind:this={imageInput}
            class="visually-hidden"
            type="file"
            accept="image/png,image/jpeg,image/webp"
            aria-label="Choose image for workstation clipboard"
            onchange={handleImagePicked}
          />
        </div>
      {/if}
    </section>
  {/if}

  {#if canRead}
    <section class="section" aria-labelledby="{uid}-recv">
      <h3 id="{uid}-recv">Receive from workstation</h3>
      <div class="btn-row">
        <button type="button" class="action-btn" disabled={busy} onclick={() => void handleRequestText()}>
          <Icon name="copy" size={15} />
          <span>Get workstation text</span>
        </button>
        {#if canImage}
          <button type="button" class="action-btn" disabled={busy} onclick={() => void handleRequestImage()}>
            <Icon name="image" size={15} />
            <span>Get workstation image</span>
          </button>
        {/if}
      </div>

      {#if receivedText}
        <div class="received-box">
          <div class="received-head">
            <span>Latest text</span>
            <button type="button" class="action-btn" onclick={() => void handleCopyReceivedText()}>
              Copy text
            </button>
          </div>
          <pre class="received-text">{receivedText}</pre>
        </div>
      {/if}

      {#if receivedImage && receivedImageUrl}
        <div class="received-box">
          <div class="received-head">
            <span>Latest image ({formatTransferBytes(receivedImage.byteLength)})</span>
            <div class="btn-row">
              {#if browserCaps.clipboardImageWrite}
                <button type="button" class="action-btn" onclick={() => void handleCopyReceivedImage()}>
                  Copy image
                </button>
              {/if}
              <button type="button" class="action-btn" onclick={handleSaveReceivedImage}>
                <Icon name="download" size={15} />
                <span>Save</span>
              </button>
            </div>
          </div>
          <img class="preview-img" src={receivedImageUrl} alt="Workstation clipboard preview" />
        </div>
      {/if}

      {#if !receivedText && !receivedImage}
        <p class="empty">No clipboard content fetched yet. Click Get workstation text{canImage ? ' or Get workstation image' : ''} when needed.</p>
      {/if}
    </section>
  {/if}
</aside>

<style>
  /* Opaque neutral panel with fine divider; strictly no stream-time blur. */
  .clip-panel {
    display: grid;
    gap: var(--space-4);
    align-content: start;
    width: min(27rem, 100%);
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
  h3 {
    font-size: var(--text-xs);
    text-transform: uppercase;
    letter-spacing: var(--tracking-label);
    color: var(--muted);
  }
  .btn-row {
    display: flex;
    flex-wrap: wrap;
    gap: var(--space-2);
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
    cursor: pointer;
  }
  .action-btn:hover:not(:disabled) {
    background: var(--sunken);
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
  .action-btn:disabled {
    background: var(--sunken);
    border-color: var(--line);
    color: var(--muted);
    cursor: not-allowed;
  }
  .received-box {
    display: grid;
    gap: var(--space-2);
    padding: var(--space-3);
    border: 1px solid var(--line);
    border-radius: var(--radius);
    background: var(--sunken);
  }
  .received-head {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    font-size: var(--text-xs);
    font-weight: var(--weight-semibold);
    color: var(--ink-2);
  }
  .received-text {
    margin: 0;
    max-height: 140px;
    overflow: auto;
    padding: var(--space-2);
    border: 1px solid var(--line);
    border-radius: var(--radius-sm);
    background: var(--panel);
    font-family: var(--mono);
    font-size: var(--text-xs);
    white-space: pre-wrap;
    overflow-wrap: anywhere;
  }
  .preview-img {
    display: block;
    max-width: 100%;
    max-height: 180px;
    object-fit: contain;
    border: 1px solid var(--line);
    border-radius: var(--radius-sm);
    background: var(--panel);
  }
  .empty {
    font-size: var(--text-xs);
    color: var(--muted);
    line-height: var(--leading-snug);
  }
</style>
