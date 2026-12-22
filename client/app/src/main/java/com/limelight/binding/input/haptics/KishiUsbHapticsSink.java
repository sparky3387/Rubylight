package com.limelight.binding.input.haptics;

import android.annotation.TargetApi;
import android.hardware.usb.UsbConstants;
import android.hardware.usb.UsbDevice;
import android.hardware.usb.UsbDeviceConnection;
import android.hardware.usb.UsbEndpoint;
import android.hardware.usb.UsbInterface;
import android.hardware.usb.UsbManager;
import android.hardware.usb.UsbRequest;
import android.os.Build;

import com.limelight.LimeLog;

import java.nio.ByteBuffer;
import java.util.ArrayDeque;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.TimeoutException;
import java.util.concurrent.locks.LockSupport;
import java.util.function.Consumer;

/**
 * Output-only USB HID-PCM waveform haptics sink for Razer Kishi V2 / Ultra Sensa HD controllers.
 *
 * <p>Claims ONLY the dedicated haptics interface (interface 3, alt 0, HID, 1x 64-byte OUT
 * interrupt endpoint) with {@code force = false} so Android's kernel input driver retains normal
 * gamepad ownership and no second gamepad slot is ever created. Initializes {@link UsbRequest} and
 * verifies control-pipe motor-off state synchronously inside {@link #open} before returning ready,
 * paces 3 ms packets against a monotonic deadline, and notifies failure/test listeners cleanly.
 *
 * <p>Wire-format constants originate from {@code Geocld/PeaSyo} (AGPL-3.0, wire-format facts only);
 * output-only companion architecture follows {@code qiin2333/moonlight-vplus}
 * ({@code KishiUsbHapticsSink.kt}, GPL-3.0).
 */
@TargetApi(26)
public final class KishiUsbHapticsSink implements WaveformHapticsSink {
    private static final int MAX_QUEUED_PACKETS = 10; // ~30 ms at 3 ms/packet
    private static final int MAX_QUEUED_CHUNKS = 10;
    private static final int MAX_PCM_BYTES = 960;
    private static final long STALE_PACKET_NS = 30_000_000L;
    private static final long IDLE_DISABLE_NS = 30_000_000L;
    private static final long USB_WAIT_TIMEOUT_MS = 100L;
    private static final long PACKET_PERIOD_NS = 3_000_000L;
    private static final int CONTROL_TIMEOUT_MS = 100;

    private static final int TEST_TONE_HZ = 150;
    private static final int TEST_CHANNEL_MS = 350;
    private static final int TEST_GAP_MS = 100;

    private static final class QueuedPacket {
        final byte[] data = new byte[KishiPcmEncoder.PACKET_BYTES];
        long queuedAtNs;
    }

    private static final class PcmChunk {
        final byte[] pcm = new byte[MAX_PCM_BYTES];
        int length;
        long queuedAtNs;
    }

    private final UsbDeviceConnection connection;
    private final UsbInterface hapticsInterface;
    private final UsbRequest usbRequest;
    private final KishiPcmEncoder encoder = new KishiPcmEncoder();
    private final Object queueLock = new Object();
    private final ArrayDeque<QueuedPacket> queue = new ArrayDeque<>();
    private final ArrayDeque<QueuedPacket> freePackets = new ArrayDeque<>(MAX_QUEUED_PACKETS + 2);
    private final ArrayDeque<PcmChunk> pcmQueue = new ArrayDeque<>();
    private final ArrayDeque<PcmChunk> freePcmChunks = new ArrayDeque<>(MAX_QUEUED_CHUNKS + 2);
    private final byte[] silence = KishiPcmEncoder.silencePacket();

    private boolean haveSequence;
    private int lastSequence;
    private long queueEpoch;
    private volatile boolean operational = true;
    private volatile boolean stopped;
    private volatile boolean playbackActive;
    private volatile boolean testing;
    private volatile boolean testCancelRequested;
    private volatile Consumer<Boolean> playbackListener;
    private volatile Consumer<Boolean> testStateListener;
    private volatile Runnable failureListener;

    private final Thread worker;
    private final CountDownLatch shutdownLatch = new CountDownLatch(1);
    private final Object testLock = new Object();
    private Thread testThread;
    private volatile Thread stoppingTestThread;

    private KishiUsbHapticsSink(
            UsbDeviceConnection connection,
            UsbInterface hapticsInterface,
            UsbRequest usbRequest) {
        this.connection = connection;
        this.hapticsInterface = hapticsInterface;
        this.usbRequest = usbRequest;
        for (int i = 0; i < MAX_QUEUED_PACKETS + 2; i++) {
            freePackets.add(new QueuedPacket());
        }
        for (int i = 0; i < MAX_QUEUED_CHUNKS + 2; i++) {
            freePcmChunks.add(new PcmChunk());
        }
        this.worker = new Thread(this::runOutput, "Kishi waveform output");
        this.worker.setDaemon(true);
        this.worker.start();
    }

    /**
     * Opens an output-only Kishi HID-PCM sink without detaching any kernel input driver.
     * Synchronously verifies {@link UsbRequest#initialize} and the initial motor-off control
     * transfer before returning non-null so callers never advertise a dead sink as READY.
     */
    public static KishiUsbHapticsSink open(UsbManager usbManager, UsbDevice device) {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.O || usbManager == null || device == null) {
            return null;
        }
        if (!usbManager.hasPermission(device)) {
            return null;
        }
        UsbInterface target = findHapticsInterface(device);
        if (target == null) {
            return null;
        }
        UsbEndpoint endpoint = target.getEndpoint(0);
        UsbDeviceConnection conn = usbManager.openDevice(device);
        if (conn == null) {
            LimeLog.warning("Kishi USB haptics: openDevice returned null");
            return null;
        }
        // CRITICAL: force=false ensures we NEVER detach the kernel gamepad input driver.
        if (!conn.claimInterface(target, false)) {
            LimeLog.warning("Kishi USB haptics: non-forced claimInterface(3) declined");
            conn.close();
            return null;
        }
        UsbRequest request = new UsbRequest();
        if (!request.initialize(conn, endpoint)) {
            LimeLog.warning("Kishi USB haptics: UsbRequest.initialize failed");
            request.close();
            releaseQuietly(conn, target);
            return null;
        }
        if (!setMotorsEnabled(conn, target.getId(), false)) {
            LimeLog.warning("Kishi USB haptics: initial motor-off feature report failed");
            request.close();
            releaseQuietly(conn, target);
            return null;
        }
        LimeLog.info("Kishi USB waveform companion ready on interface " + target.getId());
        return new KishiUsbHapticsSink(conn, target, request);
    }

    static UsbInterface findHapticsInterface(UsbDevice device) {
        for (int i = 0; i < device.getInterfaceCount(); i++) {
            UsbInterface iface = device.getInterface(i);
            if (iface.getId() != WaveformBackendRegistry.KishiUsbHapticProfile.HAPTICS_INTERFACE_ID
                    || iface.getAlternateSetting() != 0
                    || iface.getInterfaceClass() != UsbConstants.USB_CLASS_HID
                    || iface.getEndpointCount() != 1) {
                continue;
            }
            UsbEndpoint ep = iface.getEndpoint(0);
            if (ep.getDirection() == UsbConstants.USB_DIR_OUT
                    && ep.getType() == UsbConstants.USB_ENDPOINT_XFER_INT
                    && ep.getMaxPacketSize() == WaveformBackendRegistry.KishiUsbHapticProfile.HAPTICS_MAX_PACKET_SIZE) {
                return iface;
            }
        }
        return null;
    }

    @Override
    public boolean isOperational() {
        return operational && !stopped;
    }

    @Override
    public boolean isPlaybackActive() {
        return playbackActive;
    }

    @Override
    public void setOnPlaybackChanged(Consumer<Boolean> listener) {
        this.playbackListener = listener;
    }

    /** Registers a callback invoked when the local L -> R test pulse starts or finishes. */
    public void setOnTestStateChanged(Consumer<Boolean> listener) {
        this.testStateListener = listener;
    }

    /** Registers a callback invoked if USB output fails unexpectedly while running. */
    public void setOnFailure(Runnable listener) {
        this.failureListener = listener;
        if (!operational && !stopped && listener != null) {
            listener.run();
        }
    }

    @Override
    public void offer(int sequence, byte[] pcm) {
        if (!isOperational() || pcm == null || pcm.length == 0 || pcm.length > MAX_PCM_BYTES || (pcm.length & 3) != 0) {
            return;
        }
        long nowNs = System.nanoTime();
        synchronized (queueLock) {
            if (stopped || !operational) {
                return;
            }
            if (haveSequence && (sequence - lastSequence) <= 0) {
                return;
            }
            if (haveSequence && sequence != lastSequence + 1) {
                clearQueuesLocked();
                queueEpoch++;
            }
            haveSequence = true;
            lastSequence = sequence;

            PcmChunk chunk;
            if (pcmQueue.size() >= MAX_QUEUED_CHUNKS) {
                chunk = pcmQueue.pollFirst();
            } else {
                chunk = freePcmChunks.pollFirst();
                if (chunk == null) {
                    chunk = new PcmChunk();
                }
            }
            System.arraycopy(pcm, 0, chunk.pcm, 0, pcm.length);
            chunk.length = pcm.length;
            chunk.queuedAtNs = nowNs;
            pcmQueue.addLast(chunk);
            queueLock.notifyAll();
        }
    }

    private void clearQueuesLocked() {
        while (!queue.isEmpty()) {
            freePackets.addLast(queue.pollFirst());
        }
        while (!pcmQueue.isEmpty()) {
            freePcmChunks.addLast(pcmQueue.pollFirst());
        }
    }

    private void enqueuePacketLocked(byte[] pkt, long queuedAtNs) {
        QueuedPacket slot;
        if (queue.size() >= MAX_QUEUED_PACKETS) {
            slot = queue.pollFirst();
        } else {
            slot = freePackets.pollFirst();
            if (slot == null) {
                slot = new QueuedPacket();
            }
        }
        System.arraycopy(pkt, 0, slot.data, 0, KishiPcmEncoder.PACKET_BYTES);
        slot.queuedAtNs = queuedAtNs;
        queue.addLast(slot);
    }

    @Override
    public boolean canTest() {
        return isOperational();
    }

    @Override
    public boolean isTesting() {
        return testing;
    }

    @Override
    public void testChannels() {
        if (!isOperational()) {
            return;
        }
        cancelTest();
        synchronized (testLock) {
            if (!isOperational()) {
                return;
            }
            testCancelRequested = false;
            updateTesting(true);
            Thread t = new Thread(this::runChannelTest, "Kishi waveform test");
            t.setDaemon(true);
            testThread = t;
            t.start();
        }
    }

    /** Signals any running channel test to stop without blocking the caller thread. */
    public void cancelTestAsync() {
        Thread t;
        synchronized (testLock) {
            testCancelRequested = true;
            t = testThread;
            testThread = null;
            if (t != null && t != Thread.currentThread()) {
                stoppingTestThread = t;
            }
        }
        if (t != null && t != Thread.currentThread()) {
            t.interrupt();
        }
        updateTesting(false);
    }

    @Override
    public void cancelTest() {
        Thread t;
        synchronized (testLock) {
            testCancelRequested = true;
            t = testThread;
            testThread = null;
            if (t == null) {
                t = stoppingTestThread;
            }
        }
        if (t != null && t != Thread.currentThread()) {
            t.interrupt();
            try {
                t.join(150);
            } catch (InterruptedException e) {
                Thread.currentThread().interrupt();
            }
            if (!t.isAlive() && stoppingTestThread == t) {
                stoppingTestThread = null;
            }
        }
        updateTesting(false);
    }

    private void runChannelTest() {
        try {
            KishiPcmEncoder testEncoder = new KishiPcmEncoder();
            int chunkMs = 5;
            int framesPerChunk = (KishiPcmEncoder.INPUT_SAMPLE_RATE_HZ * chunkMs) / 1000;
            byte[] buf = new byte[framesPerChunk * 4];
            int sampleIndex = 0;

            // Left channel pulse -> silent gap -> Right channel pulse.
            sampleIndex = streamTestSegment(testEncoder, buf, framesPerChunk, TEST_CHANNEL_MS / chunkMs, true, false, sampleIndex);
            sampleIndex = streamTestSegment(testEncoder, buf, framesPerChunk, TEST_GAP_MS / chunkMs, false, false, sampleIndex);
            streamTestSegment(testEncoder, buf, framesPerChunk, TEST_CHANNEL_MS / chunkMs, false, true, sampleIndex);
        } catch (InterruptedException ignored) {
            Thread.currentThread().interrupt();
        } finally {
            updateTesting(false);
        }
    }

    private int streamTestSegment(
            KishiPcmEncoder testEncoder,
            byte[] buf,
            int framesPerChunk,
            int chunks,
            boolean leftOn,
            boolean rightOn,
            int sampleIndex) throws InterruptedException {
        for (int c = 0; c < chunks && !testCancelRequested && isOperational(); c++) {
            for (int f = 0; f < framesPerChunk; f++) {
                double theta = (2.0 * Math.PI * TEST_TONE_HZ * sampleIndex++) / KishiPcmEncoder.INPUT_SAMPLE_RATE_HZ;
                short sample = (short) Math.round(Math.sin(theta) * 24_000.0);
                short l = leftOn ? sample : 0;
                short r = rightOn ? sample : 0;
                int off = f * 4;
                buf[off] = (byte) (l & 0xFF);
                buf[off + 1] = (byte) ((l >>> 8) & 0xFF);
                buf[off + 2] = (byte) (r & 0xFF);
                buf[off + 3] = (byte) ((r >>> 8) & 0xFF);
            }
            long nowNs = System.nanoTime();
            synchronized (queueLock) {
                int produced = testEncoder.encodeInto(buf, 0, buf.length, pkt -> enqueuePacketLocked(pkt, nowNs));
                if (produced > 0) {
                    queueLock.notifyAll();
                }
            }
            Thread.sleep(5);
        }
        return sampleIndex;
    }

    private void runOutput() {
        ByteBuffer txBuf = ByteBuffer.allocateDirect(KishiPcmEncoder.PACKET_BYTES);
        byte[] encodeScratch = new byte[MAX_PCM_BYTES];
        byte[] outScratch = new byte[KishiPcmEncoder.PACKET_BYTES];
        ArrayDeque<QueuedPacket> writerPackets = new ArrayDeque<>(MAX_QUEUED_PACKETS);
        ArrayDeque<QueuedPacket> writerFree = new ArrayDeque<>(MAX_QUEUED_PACKETS);
        for (int i = 0; i < MAX_QUEUED_PACKETS; i++) {
            writerFree.add(new QueuedPacket());
        }
        long writerEpoch = 0L;
        boolean motorsEnabled = false;
        boolean failed = false;
        long lastPacketSentNs = 0L;
        long nextDeadlineNs = 0L;
        try {
            while (!stopped) {
                boolean haveOutPacket = false;
                int chunkLength = 0;
                long chunkQueuedAtNs = 0L;
                synchronized (queueLock) {
                    while (!stopped && queue.isEmpty() && pcmQueue.isEmpty() && writerPackets.isEmpty()) {
                        if (motorsEnabled) {
                            long elapsedNs = System.nanoTime() - lastPacketSentNs;
                            long remainingMs = (IDLE_DISABLE_NS - elapsedNs + 999_999L) / 1_000_000L;
                            if (remainingMs <= 0) {
                                break;
                            }
                            try {
                                queueLock.wait(remainingMs);
                            } catch (InterruptedException e) {
                                break;
                            }
                        } else {
                            try {
                                queueLock.wait();
                            } catch (InterruptedException e) {
                                break;
                            }
                        }
                    }
                    if (stopped) {
                        break;
                    }
                    if (writerEpoch != queueEpoch) {
                        writerEpoch = queueEpoch;
                        while (!writerPackets.isEmpty()) {
                            writerFree.addLast(writerPackets.pollFirst());
                        }
                        encoder.reset();
                    }
                    long nowNs = System.nanoTime();
                    while (!queue.isEmpty()) {
                        QueuedPacket candidate = queue.pollFirst();
                        if (nowNs - candidate.queuedAtNs <= STALE_PACKET_NS) {
                            System.arraycopy(candidate.data, 0, outScratch, 0, KishiPcmEncoder.PACKET_BYTES);
                            freePackets.addLast(candidate);
                            haveOutPacket = true;
                            break;
                        }
                        freePackets.addLast(candidate);
                    }
                    if (!haveOutPacket) {
                        while (!writerPackets.isEmpty()) {
                            QueuedPacket candidate = writerPackets.pollFirst();
                            if (nowNs - candidate.queuedAtNs <= STALE_PACKET_NS) {
                                System.arraycopy(candidate.data, 0, outScratch, 0, KishiPcmEncoder.PACKET_BYTES);
                                writerFree.addLast(candidate);
                                haveOutPacket = true;
                                break;
                            }
                            writerFree.addLast(candidate);
                        }
                    }
                    if (!haveOutPacket) {
                        while (!pcmQueue.isEmpty()) {
                            PcmChunk candidate = pcmQueue.pollFirst();
                            if (nowNs - candidate.queuedAtNs <= STALE_PACKET_NS) {
                                chunkLength = candidate.length;
                                chunkQueuedAtNs = candidate.queuedAtNs;
                                System.arraycopy(candidate.pcm, 0, encodeScratch, 0, chunkLength);
                                freePcmChunks.addLast(candidate);
                                break;
                            }
                            freePcmChunks.addLast(candidate);
                        }
                    }
                }

                if (!haveOutPacket && chunkLength > 0) {
                    final long ts = chunkQueuedAtNs;
                    encoder.encodeInto(encodeScratch, 0, chunkLength, pkt -> {
                        QueuedPacket slot = writerPackets.size() >= MAX_QUEUED_PACKETS
                                ? writerPackets.pollFirst()
                                : writerFree.pollFirst();
                        if (slot == null) {
                            slot = new QueuedPacket();
                        }
                        System.arraycopy(pkt, 0, slot.data, 0, KishiPcmEncoder.PACKET_BYTES);
                        slot.queuedAtNs = ts;
                        writerPackets.addLast(slot);
                    });
                    if (!writerPackets.isEmpty()) {
                        QueuedPacket next = writerPackets.pollFirst();
                        System.arraycopy(next.data, 0, outScratch, 0, KishiPcmEncoder.PACKET_BYTES);
                        writerFree.addLast(next);
                        haveOutPacket = true;
                    }
                }

                if (!haveOutPacket) {
                    nextDeadlineNs = 0L;
                    if (motorsEnabled && (System.nanoTime() - lastPacketSentNs) >= IDLE_DISABLE_NS) {
                        if (!sendPacket(usbRequest, txBuf, silence)
                                || !setMotorsEnabled(connection, hapticsInterface.getId(), false)) {
                            operational = false;
                            failed = true;
                            break;
                        }
                        motorsEnabled = false;
                        updatePlaybackActive(false);
                    }
                    continue;
                }

                if (!motorsEnabled) {
                    if (!setMotorsEnabled(connection, hapticsInterface.getId(), true)) {
                        operational = false;
                        failed = true;
                        break;
                    }
                    motorsEnabled = true;
                    nextDeadlineNs = 0L;
                    updatePlaybackActive(true);
                }

                // Pace 12-frame 4 kHz packets to their exact 3 ms period, resetting on underrun.
                long nowNs = System.nanoTime();
                if (nextDeadlineNs == 0L || (nowNs - nextDeadlineNs) > PACKET_PERIOD_NS * 2) {
                    nextDeadlineNs = nowNs;
                }
                long remainingNs = nextDeadlineNs - nowNs;
                if (remainingNs > 0L) {
                    LockSupport.parkNanos(remainingNs);
                }
                if (stopped) {
                    break;
                }

                if (!sendPacket(usbRequest, txBuf, outScratch)) {
                    operational = false;
                    failed = true;
                    break;
                }
                lastPacketSentNs = System.nanoTime();
                nextDeadlineNs += PACKET_PERIOD_NS;
            }
        } finally {
            // Clear interrupt status from stop()/stopAsync() so clean motor-off transfers run reliably.
            Thread.interrupted();
            if (shouldDisableMotorsOnShutdown(motorsEnabled, failed)) {
                sendPacket(usbRequest, txBuf, silence);
                setMotorsEnabled(connection, hapticsInterface.getId(), false);
            }
            updatePlaybackActive(false);
            updateTesting(false);
            usbRequest.close();
            releaseQuietly(connection, hapticsInterface);
            shutdownLatch.countDown();
            if (failed && !stopped) {
                Runnable onFail = failureListener;
                if (onFail != null) {
                    onFail.run();
                }
            }
        }
    }

    /**
     * Returns whether the output worker's {@code finally} block should send a silence packet and
     * disable Kishi motors. True whenever motors were armed and the USB transport did not fail,
     * including during a clean {@link #stop()} where {@code operational} has already been cleared.
     */
    static boolean shouldDisableMotorsOnShutdown(boolean motorsEnabled, boolean failed) {
        return motorsEnabled && !failed;
    }

    private boolean sendPacket(UsbRequest request, ByteBuffer txBuf, byte[] packet) {
        txBuf.clear();
        txBuf.put(packet, 0, KishiPcmEncoder.PACKET_BYTES);
        txBuf.flip();
        if (!request.queue(txBuf)) {
            LimeLog.warning("Kishi USB haptics: UsbRequest.queue failed");
            return false;
        }
        try {
            UsbRequest completed = connection.requestWait(USB_WAIT_TIMEOUT_MS);
            if (completed != request) {
                request.cancel();
                return false;
            }
            return true;
        } catch (TimeoutException e) {
            request.cancel();
            LimeLog.warning("Kishi USB haptics: UsbRequest timed out");
            return false;
        }
    }

    private static boolean setMotorsEnabled(UsbDeviceConnection conn, int ifaceId, boolean enabled) {
        if (enabled) {
            boolean ok = true;
            for (byte channel = 1; channel <= 2; channel++) {
                ok &= sendMotorControl(conn, ifaceId, channel, (byte) 0x01);
                ok &= sendMotorControl(conn, ifaceId, channel, (byte) 0x21);
            }
            return ok;
        }
        boolean ok = true;
        for (byte channel = 1; channel <= 2; channel++) {
            ok &= sendMotorControl(conn, ifaceId, channel, (byte) 0x00);
        }
        return ok;
    }

    private static boolean sendMotorControl(UsbDeviceConnection conn, int ifaceId, byte channel, byte level) {
        byte[] report = new byte[]{0x00, channel, level};
        int sent = conn.controlTransfer(
                0x21, 0x09, 0x0300, ifaceId, report, report.length, CONTROL_TIMEOUT_MS);
        return sent == report.length;
    }

    private void updatePlaybackActive(boolean active) {
        if (playbackActive == active) {
            return;
        }
        playbackActive = active;
        Consumer<Boolean> listener = playbackListener;
        if (listener != null) {
            listener.accept(active);
        }
    }

    private void updateTesting(boolean active) {
        if (testing == active) {
            return;
        }
        testing = active;
        Consumer<Boolean> listener = testStateListener;
        if (listener != null) {
            listener.accept(active);
        }
    }

    private static void releaseQuietly(UsbDeviceConnection conn, UsbInterface iface) {
        try {
            conn.releaseInterface(iface);
        } catch (RuntimeException ignored) {
        }
        try {
            conn.close();
        } catch (RuntimeException ignored) {
        }
    }

    /** Signals the output worker to shut down and release interface 3 without blocking the caller. */
    public void stopAsync() {
        cancelTestAsync();
        synchronized (queueLock) {
            if (stopped) {
                return;
            }
            stopped = true;
            operational = false;
            clearQueuesLocked();
            queueEpoch++;
            queueLock.notifyAll();
        }
        worker.interrupt();
        LockSupport.unpark(worker);
    }

    /** Waits boundedly off the worker thread for interface 3 release and connection close. */
    public boolean awaitShutdown(long timeoutMs) {
        if (Thread.currentThread() == worker) {
            return shutdownLatch.getCount() == 0;
        }
        long deadlineNs = System.nanoTime() + TimeUnit.MILLISECONDS.toNanos(Math.max(0L, timeoutMs));
        try {
            Thread test = stoppingTestThread;
            if (test != null && test != Thread.currentThread()) {
                long remainingMs = TimeUnit.NANOSECONDS.toMillis(Math.max(0L, deadlineNs - System.nanoTime()));
                if (remainingMs > 0L) {
                    test.join(remainingMs);
                }
                if (!test.isAlive()) {
                    stoppingTestThread = null;
                }
            }
            long remainingMs = TimeUnit.NANOSECONDS.toMillis(Math.max(0L, deadlineNs - System.nanoTime()));
            return shutdownLatch.await(remainingMs, TimeUnit.MILLISECONDS);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
            return shutdownLatch.getCount() == 0;
        }
    }

    @Override
    public void stop() {
        stopAsync();
        awaitShutdown(300L);
    }
}
