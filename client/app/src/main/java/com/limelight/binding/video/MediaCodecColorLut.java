/**
 * Stream-time coordinator for Android client-side 3D color LUTs ({@code nightjar#356}).
 *
 * <p>Serializes every display, HDR, swapchain-domain, presenter-lifecycle, and session A/B change
 * onto a single background coordinator thread (never taking {@code codecRecoveryMonitor} on the UI
 * thread). Deduplicates unchanged resolutions so the disabled path performs zero GPU waits or
 * redundant clears, immediately bypasses prior display calibrations on switch, and requires
 * revision-tagged GPU upload confirmation before advertising an active toggle in Control Center.
 */
package com.limelight.binding.video;

import android.content.Context;
import android.media.MediaFormat;
import android.view.Display;
import android.widget.Toast;

import com.limelight.LimeLog;
import com.limelight.R;
import com.limelight.nvstream.jni.MoonBridge;
import com.limelight.ui.StreamMessages;
import com.limelight.utils.ColorLutStore;

import java.util.Objects;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.RejectedExecutionException;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.atomic.AtomicLong;
import java.util.concurrent.atomic.AtomicReference;

final class MediaCodecColorLut {
    private static final int GPU_UPLOAD_CONFIRM_TIMEOUT_MS = 500;
    private static final int GPU_UPLOAD_POLL_INTERVAL_MS = 5;

    private enum UploadOutcome {
        ACCEPTED,
        NOT_SUBMITTED,
        FAILED_OR_ABORTED
    }

    private interface PackedStatusReader {
        long read();
    }

    private static final class PresenterSnapshot {
        final VulkanRendererBridge vulkan;
        final PyroWaveDecoderRenderer pyroWave;
        final GlesUpscaler gles;

        PresenterSnapshot(VulkanRendererBridge vulkan, PyroWaveDecoderRenderer pyroWave, GlesUpscaler gles) {
            this.vulkan = vulkan;
            this.pyroWave = pyroWave;
            this.gles = gles;
        }

        Object identity() {
            if (vulkan != null) return vulkan;
            if (pyroWave != null) return pyroWave;
            return gles;
        }

        boolean isPresent() {
            return identity() != null;
        }
    }

    private static final class ResidentLut {
        final Object presenter;
        final long opRevision;

        ResidentLut(Object presenter, long opRevision) {
            this.presenter = presenter;
            this.opRevision = opRevision;
        }
    }

    private static final class AppliedState {
        final Object presenter;
        final String displayId;
        final boolean outputHdr;
        final ColorLutStore.Transfer transfer;
        final ColorLutStore.Decision decision;
        final String fileId;

        AppliedState(Object presenter, String displayId, boolean outputHdr,
                     ColorLutStore.Transfer transfer, ColorLutStore.Decision decision, String fileId) {
            this.presenter = presenter;
            this.displayId = displayId;
            this.outputHdr = outputHdr;
            this.transfer = transfer;
            this.decision = decision;
            this.fileId = fileId;
        }

        boolean matches(Object presenter, String displayId, boolean outputHdr,
                        ColorLutStore.Transfer transfer, ColorLutStore.Decision decision, String fileId) {
            return this.presenter == presenter
                    && Objects.equals(this.displayId, displayId)
                    && this.outputHdr == outputHdr
                    && this.transfer == transfer
                    && this.decision == decision
                    && Objects.equals(this.fileId, fileId);
        }
    }

    private final MediaCodecDecoderRenderer r;
    private final Object submitLock = new Object();
    private final ExecutorService worker = Executors.newSingleThreadExecutor(runnable -> {
        Thread t = new Thread(runnable, "Nightjar-ColorLut");
        t.setDaemon(true);
        return t;
    });
    private boolean closed;
    // Separates coordinator request supersession from GPU command revisions so a clear and a
    // following replacement upload never share the same native status revision.
    private final AtomicLong requestRevision = new AtomicLong(0);
    private final AtomicLong gpuOpRevision = new AtomicLong(0);

    private volatile Display activeDisplay;
    private volatile boolean sessionEnabled = true;
    // Immutable residency snapshot (presenter + GPU op revision) updated atomically so stale
    // failure polls can never clear a newer replacement upload.
    private final AtomicReference<ResidentLut> resident = new AtomicReference<>(null);
    private volatile long lastObservedDomainEpoch;

    // Coordinator-worker-only state (accessed strictly on `worker`).
    private AppliedState lastApplied;
    private Object presenterWithUploadedLut;

    private final AtomicBoolean bypassNoticeShown = new AtomicBoolean(false);
    private final AtomicBoolean missingNoticeShown = new AtomicBoolean(false);
    private final AtomicBoolean unsupportedHdrNoticeShown = new AtomicBoolean(false);
    private final AtomicBoolean reconnectNoticeShown = new AtomicBoolean(false);
    private final AtomicBoolean gpuFailureNoticeShown = new AtomicBoolean(false);
    private final AtomicBoolean directFallbackNoticeShown = new AtomicBoolean(false);

    MediaCodecColorLut(MediaCodecDecoderRenderer renderer) {
        this.r = renderer;
    }

    /**
     * Used during HDR negotiation ({@link MediaCodecCodecSelector#pickHdrFormat}) only when
     * direct output would pick HDR10 PQ (preserving Dolby Vision and HLG unchanged).
     */
    static boolean hasEnabledHdr10Lut(Context context, Display display) {
        ColorLutStore.Resolution res = ColorLutStore.resolveActive(
                context, display, true, ColorLutStore.Transfer.PQ);
        return res.decision == ColorLutStore.Decision.APPLY_HDR
                && res.slot != null
                && ColorLutStore.assetExists(context, res.slot);
    }

    /**
     * Resolves whether an enabled LUT applies to the negotiated stream and current video display
     * before renderer selection ({@link VideoRendererChoice}).
     */
    boolean wantsLutForStream() {
        boolean outputHdr = effectiveOutputHdr(snapshotPresenter());
        ColorLutStore.Transfer transfer = effectiveTransfer(outputHdr);
        ColorLutStore.Resolution res = ColorLutStore.resolveActive(r.context, currentDisplay(), outputHdr, transfer);
        if (res.decision == ColorLutStore.Decision.BYPASS_DOLBY_VISION) {
            notifyBypassOnce(R.string.color_lut_bypass_dolby_vision);
            return false;
        }
        if (res.decision == ColorLutStore.Decision.BYPASS_HLG) {
            notifyBypassOnce(R.string.color_lut_bypass_hlg);
            return false;
        }
        if (res.slot == null) {
            return false;
        }
        if (!ColorLutStore.assetExists(r.context, res.slot)) {
            notifyMissingOnce();
            return false;
        }
        return true;
    }

    void notifyUnsupportedHdr() {
        if (unsupportedHdrNoticeShown.compareAndSet(false, true)) {
            showNotice(r.context.getString(R.string.color_lut_unavailable_hdr));
        }
    }

    /**
     * Schedules serialized LUT resolution and GPU upload/clear on the background coordinator.
     * Safe to call from any thread (including UI display callbacks) without blocking on codec recovery.
     */
    void applyToActivePresenter() {
        if (r.stopping) return;
        final long reqRev = requestRevision.incrementAndGet();
        postWork(() -> reconcileOnWorker(reqRev));
    }

    /** Handles fold/unfold or external display switch mid-stream without blocking the UI thread. */
    void onOutputDisplayChanged(Display display) {
        if (display != null) {
            activeDisplay = display;
        }
        applyToActivePresenter();
    }

    /**
     * Polls Vulkan's confirmed swapchain output-domain epoch and async pipeline status so a
     * PQ-to-SDR fallback re-resolves to the SDR LUT slot and first-frame pipeline failures surface.
     */
    void pollVulkanDomainAndStatus(VulkanRendererBridge vulkan) {
        if (vulkan == null || r.stopping) return;
        long epoch = vulkan.getOutputDomainEpoch();
        if (epoch > 0 && epoch != lastObservedDomainEpoch) {
            lastObservedDomainEpoch = epoch;
            applyToActivePresenter();
        }
        checkPresenterFailure(new PresenterSnapshot(vulkan, null, null));
    }

    /** Polls PyroWave's async LUT pipeline status so first-frame failures surface promptly. */
    void pollPyroWaveStatus(PyroWaveDecoderRenderer pyroWave) {
        if (pyroWave == null || r.stopping) return;
        checkPresenterFailure(new PresenterSnapshot(null, pyroWave, null));
    }

    /** Called when Vulkan or GLES falls back to direct SurfaceView output mid-stream. */
    void onPresenterHandedBackToDirect() {
        final long reqRev = requestRevision.incrementAndGet();
        boolean hadResident = resident.getAndSet(null) != null;
        postWork(() -> {
            if (r.stopping || requestRevision.get() != reqRev) return;
            lastApplied = null;
            presenterWithUploadedLut = null;
            boolean outputHdr = effectiveOutputHdr(snapshotPresenter());
            ColorLutStore.Transfer transfer = effectiveTransfer(outputHdr);
            ColorLutStore.Resolution res = ColorLutStore.resolveActive(
                    r.context, currentDisplay(), outputHdr, transfer);
            if ((hadResident || (res.slot != null && ColorLutStore.assetExists(r.context, res.slot)))
                    && directFallbackNoticeShown.compareAndSet(false, true)) {
                showNotice(r.context.getString(R.string.color_lut_direct_fallback_notice));
            }
        });
    }

    private Display currentDisplay() {
        Display d = activeDisplay;
        return d != null ? d : r.outputDisplay;
    }

    private PresenterSnapshot snapshotPresenter() {
        VulkanRendererBridge vulkan = r.vulkanRenderer;
        PyroWaveDecoderRenderer pyro = (r.videoFormat & MoonBridge.VIDEO_FORMAT_MASK_PYROWAVE) != 0
                ? r.pyroWaveRenderer : null;
        GlesUpscaler gles = r.upscaler;
        return new PresenterSnapshot(vulkan, pyro, gles);
    }

    private boolean checkPresenterFailure(PresenterSnapshot snap) {
        return checkPresenterFailure(snap, resident.get());
    }

    private boolean checkPresenterFailure(PresenterSnapshot snap, ResidentLut cur) {
        if (cur == null || snap.identity() != cur.presenter) return false;
        final long packed;
        final int failedState;
        if (snap.vulkan != null) {
            packed = snap.vulkan.getColorLutStatusPacked();
            failedState = VulkanRendererBridge.LUT_STATUS_FAILED;
        } else if (snap.pyroWave != null) {
            packed = snap.pyroWave.getColorLutStatusPacked();
            failedState = PyroWaveDecoderRenderer.LUT_STATUS_FAILED;
        } else {
            return false;
        }
        if (packed < 0L) {
            return false;
        }
        final long statusRev = packed >>> 2;
        final int statusState = (int) (packed & 3L);
        if (statusRev == cur.opRevision && statusState == failedState) {
            if (resident.compareAndSet(cur, null)) {
                notifyGpuFailureOnce();
                return true;
            }
            // Another thread already cleared or replaced `cur`.
            return resident.get() == null;
        }
        return false;
    }

    /** Whether the in-stream Control Center Picture tab should offer the session-only A/B toggle. */
    boolean canToggleInStream() {
        final ResidentLut cur = resident.get();
        if (cur == null) return false;
        final PresenterSnapshot snap = snapshotPresenter();
        if (snap.identity() != cur.presenter) return false;
        if (checkPresenterFailure(snap, cur)) return false;
        final ResidentLut latest = resident.get();
        if (latest == null || latest.presenter != snap.identity()) return false;
        return snap.vulkan != null || snap.pyroWave != null || snap.gles != null;
    }

    boolean isSessionEnabled() {
        return sessionEnabled;
    }

    /**
     * Instant session-only A/B toggle retaining the presenter and uploaded GPU LUT texture.
     * Never blocks the UI thread on {@code codecRecoveryMonitor}.
     */
    boolean toggleSessionEnabled() {
        if (!canToggleInStream()) return false;
        final boolean next = !sessionEnabled;
        sessionEnabled = next;
        postWork(() -> applySessionEnabledOnWorker(next));
        return next;
    }

    void shutdown() {
        synchronized (submitLock) {
            if (closed) return;
            closed = true;
            requestRevision.incrementAndGet();
            resident.set(null);
            worker.shutdownNow();
        }
    }

    private void postWork(Runnable task) {
        synchronized (submitLock) {
            if (closed || r.stopping) return;
            try {
                worker.execute(task);
            } catch (RejectedExecutionException ignored) {
                // Concurrent shutdown.
            }
        }
    }

    private void applySessionEnabledOnWorker(boolean enabled) {
        final ResidentLut cur = resident.get();
        if (r.stopping || cur == null) return;
        PresenterSnapshot snap = snapshotPresenter();
        if (snap.identity() != cur.presenter) return;
        if (snap.vulkan != null) {
            snap.vulkan.setColorLutEnabled(enabled);
        } else if (snap.pyroWave != null) {
            snap.pyroWave.setColorLutEnabled(enabled);
        } else if (snap.gles != null) {
            snap.gles.setColorLutEnabled(enabled);
        }
    }

    private void reconcileOnWorker(long reqRev) {
        if (r.stopping || requestRevision.get() != reqRev) return;
        final PresenterSnapshot snap = snapshotPresenter();
        final Object presenterId = snap.identity();
        if (snap.vulkan != null) {
            long epoch = snap.vulkan.getOutputDomainEpoch();
            if (epoch > 0) lastObservedDomainEpoch = epoch;
        }

        final boolean outputHdr = effectiveOutputHdr(snap);
        final ColorLutStore.Transfer transfer = effectiveTransfer(outputHdr);
        final ColorLutStore.Resolution res = ColorLutStore.resolveActive(
                r.context, currentDisplay(), outputHdr, transfer);
        if (r.stopping || requestRevision.get() != reqRev) return;

        final String fileId = res.slot != null ? res.slot.fileId : null;
        final ResidentLut curResident = resident.get();
        if (lastApplied != null
                && lastApplied.matches(presenterId, res.displayId, outputHdr, transfer, res.decision, fileId)
                && (res.slot == null
                        ? (presenterWithUploadedLut != presenterId && curResident == null)
                        : (curResident != null && curResident.presenter == presenterId))) {
            // Exact same (presenter, display, domain, decision, asset) already applied: zero work.
            return;
        }

        if (res.decision == ColorLutStore.Decision.BYPASS_DOLBY_VISION) {
            clearIfLoadedOnWorker(snap);
            lastApplied = new AppliedState(presenterId, res.displayId, outputHdr, transfer, res.decision, null);
            notifyBypassOnce(R.string.color_lut_bypass_dolby_vision);
            return;
        }
        if (res.decision == ColorLutStore.Decision.BYPASS_HLG) {
            clearIfLoadedOnWorker(snap);
            lastApplied = new AppliedState(presenterId, res.displayId, outputHdr, transfer, res.decision, null);
            notifyBypassOnce(R.string.color_lut_bypass_hlg);
            return;
        }
        if (res.slot == null) {
            // Disabled/unassigned path: only clear if this presenter actually had a LUT uploaded or submitted.
            clearIfLoadedOnWorker(snap);
            lastApplied = new AppliedState(presenterId, res.displayId, outputHdr, transfer, res.decision, null);
            return;
        }
        if (!snap.isPresent()) {
            resident.set(null);
            lastApplied = new AppliedState(null, res.displayId, outputHdr, transfer, res.decision, fileId);
            if (ColorLutStore.assetExists(r.context, res.slot)
                    && reconnectNoticeShown.compareAndSet(false, true)) {
                showNotice(r.context.getString(R.string.color_lut_reconnect_required));
            }
            return;
        }

        // Switching displays or asset identities: immediately bypass any previous calibration before
        // async disk load so another display's LUT never remains active during load or on failure.
        if (presenterWithUploadedLut == presenterId
                && (lastApplied == null
                || !Objects.equals(lastApplied.displayId, res.displayId)
                || !Objects.equals(lastApplied.fileId, fileId)
                || lastApplied.outputHdr != outputHdr)) {
            clearIfLoadedOnWorker(snap);
        }

        final ColorLutStore.Slot slot = res.slot;
        final boolean forHdr = res.decision == ColorLutStore.Decision.APPLY_HDR;
        final Context appContext = r.context.getApplicationContext();
        final ColorLutStore.LoadResult loaded = ColorLutStore.loadAsset(appContext, slot);
        if (r.stopping || requestRevision.get() != reqRev) return;

        if (loaded.status == ColorLutStore.AssetStatus.MISSING_FILE) {
            clearIfLoadedOnWorker(snap);
            lastApplied = new AppliedState(presenterId, res.displayId, outputHdr, transfer, res.decision, null);
            notifyMissingOnce();
            return;
        }
        if (loaded.status != ColorLutStore.AssetStatus.OK || loaded.lut == null) {
            clearIfLoadedOnWorker(snap);
            lastApplied = new AppliedState(presenterId, res.displayId, outputHdr, transfer, res.decision, null);
            showNotice(appContext.getString(R.string.color_lut_corrupt_notice));
            return;
        }

        // Re-snapshot presenter and latest session toggle right before GPU upload so concurrent
        // presenter handovers or A/B toggles are never overwritten.
        final PresenterSnapshot liveSnap = snapshotPresenter();
        final Object liveId = liveSnap.identity();
        if (r.stopping || requestRevision.get() != reqRev || liveId == null || liveId != presenterId) {
            return;
        }

        final ColorLutStore.DecodedLut lut = loaded.lut;
        final boolean initialEnabled = sessionEnabled;
        final long uploadOpRev = gpuOpRevision.incrementAndGet();
        // Clear residency and lastApplied before mutating GPU state so stale polls cannot match an
        // outdated revision and a superseded A -> B -> A switch cannot skip clearing this upload.
        resident.set(null);
        lastApplied = null;
        final UploadOutcome outcome = uploadAndConfirmOnWorker(
                liveSnap, lut, forHdr, initialEnabled, reqRev, uploadOpRev);
        if (outcome == UploadOutcome.ACCEPTED) {
            if (r.stopping) {
                return;
            }
            if (snapshotPresenter().identity() != liveId) {
                clearIfLoadedOnWorker(liveSnap);
                return;
            }
            if (requestRevision.get() != reqRev) {
                // Superseded while awaiting confirmation: keep presenterWithUploadedLut set so the
                // queued superseding reconcileOnWorker clears or replaces it cleanly.
                return;
            }
            // Reconcile any A/B toggle that arrived while the GPU upload was in flight.
            final boolean currentEnabled = sessionEnabled;
            if (currentEnabled != initialEnabled) {
                if (liveSnap.vulkan != null) {
                    liveSnap.vulkan.setColorLutEnabled(currentEnabled);
                } else if (liveSnap.pyroWave != null) {
                    liveSnap.pyroWave.setColorLutEnabled(currentEnabled);
                } else if (liveSnap.gles != null) {
                    liveSnap.gles.setColorLutEnabled(currentEnabled);
                }
            }

            resident.set(new ResidentLut(liveId, uploadOpRev));
            lastApplied = new AppliedState(liveId, res.displayId, outputHdr, transfer, res.decision, fileId);
            LimeLog.info("Applied " + (forHdr ? "HDR10" : "SDR") + " 3D LUT \"" + slot.label + "\" ("
                    + slot.gridSummary() + ") for display " + res.displayId);
            return;
        }

        if (r.stopping) {
            return;
        }
        if (snapshotPresenter().identity() != liveId) {
            clearIfLoadedOnWorker(liveSnap);
            return;
        }
        if (requestRevision.get() != reqRev) {
            // Superseded while waiting: leave presenterWithUploadedLut intact (if submitted) so the
            // superseding request on this single-threaded worker always clears or replaces it.
            return;
        }
        // Not superseded: explicitly clear any timed-out or partially queued GPU upload so it
        // cannot complete asynchronously and remain active after we reported failure.
        clearIfLoadedOnWorker(liveSnap);
        lastApplied = new AppliedState(liveId, res.displayId, outputHdr, transfer, res.decision, null);
        notifyGpuFailureOnce();
    }

    private UploadOutcome uploadAndConfirmOnWorker(PresenterSnapshot snap, ColorLutStore.DecodedLut lut,
                                                   boolean forHdr, boolean enabled, long reqRev, long opRev) {
        if (snap.vulkan != null) {
            if (!snap.vulkan.setColorLut(lut.size, lut.domainMin, lut.domainMax, lut.rgba16f,
                    forHdr, enabled, opRev)) {
                return UploadOutcome.NOT_SUBMITTED;
            }
            presenterWithUploadedLut = snap.vulkan;
            boolean ok = pollPackedStatus(snap.vulkan::getColorLutStatusPacked,
                    VulkanRendererBridge.LUT_STATUS_UPLOADED,
                    VulkanRendererBridge.LUT_STATUS_ACTIVE,
                    reqRev, opRev);
            return ok ? UploadOutcome.ACCEPTED : UploadOutcome.FAILED_OR_ABORTED;
        }
        if (snap.pyroWave != null) {
            if (!snap.pyroWave.setColorLut(lut.size, lut.domainMin, lut.domainMax, lut.rgba16f,
                    forHdr, enabled, opRev)) {
                return UploadOutcome.NOT_SUBMITTED;
            }
            presenterWithUploadedLut = snap.pyroWave;
            boolean ok = pollPackedStatus(snap.pyroWave::getColorLutStatusPacked,
                    PyroWaveDecoderRenderer.LUT_STATUS_UPLOADED,
                    PyroWaveDecoderRenderer.LUT_STATUS_ACTIVE,
                    reqRev, opRev);
            return ok ? UploadOutcome.ACCEPTED : UploadOutcome.FAILED_OR_ABORTED;
        }
        if (snap.gles != null) {
            presenterWithUploadedLut = snap.gles;
            final CountDownLatch latch = new CountDownLatch(1);
            final AtomicBoolean accepted = new AtomicBoolean(false);
            snap.gles.setColorLut(lut.size, lut.domainMin, lut.domainMax, lut.rgba16f,
                    forHdr, enabled, opRev, (completedRev, ok) -> {
                        if (completedRev == opRev) {
                            accepted.set(ok);
                        }
                        latch.countDown();
                    });
            final long deadlineNs = System.nanoTime() + TimeUnit.MILLISECONDS.toNanos(GPU_UPLOAD_CONFIRM_TIMEOUT_MS);
            while (true) {
                if (r.stopping || requestRevision.get() != reqRev) {
                    return UploadOutcome.FAILED_OR_ABORTED;
                }
                long remainingNs = deadlineNs - System.nanoTime();
                if (remainingNs <= 0L) {
                    return UploadOutcome.FAILED_OR_ABORTED;
                }
                long sliceNs = Math.min(TimeUnit.MILLISECONDS.toNanos(10), remainingNs);
                try {
                    if (latch.await(sliceNs, TimeUnit.NANOSECONDS)) {
                        return accepted.get() ? UploadOutcome.ACCEPTED : UploadOutcome.FAILED_OR_ABORTED;
                    }
                } catch (InterruptedException e) {
                    Thread.currentThread().interrupt();
                    return UploadOutcome.FAILED_OR_ABORTED;
                }
            }
        }
        return UploadOutcome.NOT_SUBMITTED;
    }

    private boolean pollPackedStatus(PackedStatusReader reader, int uploadedState, int activeState,
                                     long reqRev, long opRev) {
        final long deadlineNs = System.nanoTime() + TimeUnit.MILLISECONDS.toNanos(GPU_UPLOAD_CONFIRM_TIMEOUT_MS);
        while (true) {
            if (r.stopping || requestRevision.get() != reqRev) {
                return false;
            }
            final long packed = reader.read();
            if (packed < 0L) {
                // Presenter handle closed/unavailable.
                return false;
            }
            final long statusRev = packed >>> 2;
            final int statusState = (int) (packed & 3L);
            if (statusRev >= opRev) {
                return statusState == uploadedState || statusState == activeState;
            }
            final long remainingNs = deadlineNs - System.nanoTime();
            if (remainingNs <= 0L) {
                return false;
            }
            final long sleepMs = Math.min(GPU_UPLOAD_POLL_INTERVAL_MS,
                    Math.max(1L, TimeUnit.NANOSECONDS.toMillis(remainingNs)));
            try {
                Thread.sleep(sleepMs);
            } catch (InterruptedException e) {
                Thread.currentThread().interrupt();
                return false;
            }
        }
    }

    private void clearIfLoadedOnWorker(PresenterSnapshot snap) {
        resident.set(null);
        Object liveId = snap.identity();
        if (liveId == null || presenterWithUploadedLut != liveId) {
            presenterWithUploadedLut = null;
            return;
        }
        presenterWithUploadedLut = null;
        final long clearOpRev = gpuOpRevision.incrementAndGet();
        if (snap.vulkan != null) {
            snap.vulkan.clearColorLut(clearOpRev);
        } else if (snap.pyroWave != null) {
            snap.pyroWave.clearColorLut(clearOpRev);
        } else if (snap.gles != null) {
            snap.gles.clearColorLut(clearOpRev, null);
        }
    }

    private boolean effectiveOutputHdr(PresenterSnapshot snap) {
        if (snap.vulkan != null) {
            if (snap.vulkan.getOutputDomainEpoch() > 0) {
                return snap.vulkan.isOutputHdr();
            }
            if (snap.vulkan.isHdrToneMapped()) {
                return false;
            }
        }
        return r.currentHdrMode != null ? r.currentHdrMode : r.codecSelector.assumesHdr();
    }

    private ColorLutStore.Transfer effectiveTransfer(boolean outputHdr) {
        if (!outputHdr) {
            return ColorLutStore.Transfer.SDR;
        }
        if (r.dolbyVisionActive || HdrFormatPolicy.dolbyVision(r.announcedHdrFormat)) {
            return ColorLutStore.Transfer.DOLBY_VISION;
        }
        if (r.getStreamTransfer() == MediaFormat.COLOR_TRANSFER_HLG) {
            return ColorLutStore.Transfer.HLG;
        }
        return ColorLutStore.Transfer.PQ;
    }

    private void notifyBypassOnce(int resId) {
        if (bypassNoticeShown.compareAndSet(false, true)) {
            showNotice(r.context.getString(resId));
        }
    }

    private void notifyMissingOnce() {
        if (missingNoticeShown.compareAndSet(false, true)) {
            showNotice(r.context.getString(R.string.color_lut_missing_file_notice));
        }
    }

    private void notifyGpuFailureOnce() {
        if (gpuFailureNoticeShown.compareAndSet(false, true)) {
            showNotice(r.context.getString(R.string.color_lut_gpu_failed_notice));
        }
    }

    private void showNotice(String message) {
        LimeLog.info("3D LUT: " + message);
        r.activity.runOnUiThread(() -> {
            if (r.stopping) return;
            StreamMessages messages = StreamMessages.activeFor(r.activity);
            if (messages != null) {
                if (r.prefs != null && r.prefs.disableWarnings) messages.note(message);
                else messages.alert(message, Toast.LENGTH_LONG);
            } else {
                Toast.makeText(r.context, message, Toast.LENGTH_LONG).show();
            }
        });
    }
}
