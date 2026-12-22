/**
 * Opt-in direct USB HID driver for the GameSir G7 Pro 8K in its yellow HID mode
 * ({@code 3537:10b8}). Claims only Interface 0 (Interrupt IN {@code 0x82} / OUT {@code 0x02}),
 * parses its 10-byte {@code 0x01} gamepad input report, and drives the 37-byte {@code 0xA2}
 * rumble output report with a coalescing keepalive worker and race-safe async teardown.
 */
package com.limelight.binding.input.driver;

import android.hardware.usb.UsbConstants;
import android.hardware.usb.UsbDevice;
import android.hardware.usb.UsbDeviceConnection;
import android.hardware.usb.UsbEndpoint;
import android.hardware.usb.UsbInterface;
import android.os.SystemClock;

import com.limelight.LimeLog;
import com.limelight.nvstream.input.ControllerPacket;
import com.limelight.nvstream.jni.MoonBridge;

import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicBoolean;

/**
 * Userspace USB HID driver for the GameSir G7 Pro 8K yellow HID mode ({@code 3537:10b8}).
 *
 * <p>Only Interface 0 is ever claimed; Interface 1 (keyboard/mouse/vendor collections) is left
 * untouched for Android. No mode-switching commands are sent: the device is already in its HID
 * gamepad mode. Input report {@code 0x01} carries 15 buttons, a 4-bit hat switch, four 8-bit
 * sticks ({@code X}, {@code Y}, {@code Z}, {@code Rz}), and two 8-bit analog triggers
 * ({@code Brake}/left, {@code Accelerator}/right). Rumble is the 37-byte HID output report
 * {@code A2 03 <low>>8> <high>>8> 00...}.
 */
public class GameSirHidController extends AbstractController {
    public static final int VENDOR_ID = 0x3537;
    public static final int PRODUCT_ID = 0x10B8;

    static final int INPUT_REPORT_ID = 0x01;
    static final int INPUT_REPORT_SIZE = 10;
    static final int RUMBLE_REPORT_SIZE = 37;
    static final int IN_ENDPOINT_ADDRESS = 0x82;
    static final int OUT_ENDPOINT_ADDRESS = 0x02;

    private static final int HID_INTERFACE_ID = 0;
    private static final int READ_TIMEOUT_MS = 3000;
    private static final long FAST_FAIL_THRESHOLD_MS = 1000L;
    private static final int RUMBLE_TRANSFER_TIMEOUT_MS = 200;
    private static final long DEFAULT_RUMBLE_KEEPALIVE_MS = 1000L;
    private static final long DEFAULT_ZERO_RETRY_BACKOFF_MS = 50L;
    private static final long DEFAULT_STOP_JOIN_TIMEOUT_MS = READ_TIMEOUT_MS + 500L;

    // Raw 15-bit Linux BTN_GAMEPAD / Android Generic.kl button layout in bytes 1..2.
    private static final int RAW_BTN_A = 0x0001;
    private static final int RAW_BTN_B = 0x0002;
    // Bit 2 (C) and bit 5 (Z) have no Moonlight button flag and are intentionally ignored.
    private static final int RAW_BTN_X = 0x0008;
    private static final int RAW_BTN_Y = 0x0010;
    private static final int RAW_BTN_LB = 0x0040;
    private static final int RAW_BTN_RB = 0x0080;
    // Bits 8/9 are digital L2/R2; analog Brake/Accelerator bytes preserve full trigger precision.
    private static final int RAW_BTN_BACK = 0x0400;
    private static final int RAW_BTN_PLAY = 0x0800;
    private static final int RAW_BTN_SPECIAL = 0x1000;
    private static final int RAW_BTN_LS = 0x2000;
    private static final int RAW_BTN_RS = 0x4000;

    private static final int[] HATS = {
            ControllerPacket.UP_FLAG,
            ControllerPacket.UP_FLAG | ControllerPacket.RIGHT_FLAG,
            ControllerPacket.RIGHT_FLAG,
            ControllerPacket.DOWN_FLAG | ControllerPacket.RIGHT_FLAG,
            ControllerPacket.DOWN_FLAG,
            ControllerPacket.DOWN_FLAG | ControllerPacket.LEFT_FLAG,
            ControllerPacket.LEFT_FLAG,
            ControllerPacket.UP_FLAG | ControllerPacket.LEFT_FLAG
    };

    private final UsbDevice device;
    private final UsbDeviceConnection connection;
    private final Object stateLock = new Object();
    private final Object usbWriteLock = new Object();
    private final Object outputLock = new Object();
    private final AtomicBoolean stopQueued = new AtomicBoolean(false);
    private final CountDownLatch closeLatch = new CountDownLatch(1);

    private UsbInterface hidInterface;
    private UsbEndpoint inEndpt;
    private UsbEndpoint outEndpt;
    private Thread inputThread;
    private Thread outputThread;
    private volatile boolean stopped;
    private boolean started;
    private boolean added;
    private boolean closed;
    private boolean closeStarted;
    private boolean readLoopActive;
    private boolean outputLoopActive;
    private boolean closeOnReadExit;

    private int desiredLeft;
    private int desiredRight;
    private boolean hasDesired;
    private boolean desiredDirty;
    private boolean writeInFlight;
    private int inFlightLeft;
    private int inFlightRight;
    private boolean outputStopped;
    private boolean needsZeroStop;
    private long lastSendNs;
    private long zeroRetryAtNs;

    // Package-private tuning hooks for fast deterministic tests.
    volatile long inputAnnounceDelayMs = 1000L;
    volatile long rumbleKeepaliveIntervalMs = DEFAULT_RUMBLE_KEEPALIVE_MS;
    volatile long zeroRetryBackoffMs = DEFAULT_ZERO_RETRY_BACKOFF_MS;
    volatile long stopJoinTimeoutMs = DEFAULT_STOP_JOIN_TIMEOUT_MS;

    public GameSirHidController(UsbDevice device, UsbDeviceConnection connection,
                                int deviceId, UsbDriverListener listener) {
        super(deviceId, listener, device.getVendorId(), device.getProductId(), device.getDeviceName());
        this.device = device;
        this.connection = connection;
        this.type = MoonBridge.LI_CTYPE_XBOX;
        this.capabilities = (short) (MoonBridge.LI_CCAP_ANALOG_TRIGGERS | MoonBridge.LI_CCAP_RUMBLE);
        this.supportedButtonFlags =
                ControllerPacket.A_FLAG | ControllerPacket.B_FLAG |
                        ControllerPacket.X_FLAG | ControllerPacket.Y_FLAG |
                        ControllerPacket.UP_FLAG | ControllerPacket.DOWN_FLAG |
                        ControllerPacket.LEFT_FLAG | ControllerPacket.RIGHT_FLAG |
                        ControllerPacket.LB_FLAG | ControllerPacket.RB_FLAG |
                        ControllerPacket.LS_CLK_FLAG | ControllerPacket.RS_CLK_FLAG |
                        ControllerPacket.BACK_FLAG | ControllerPacket.PLAY_FLAG |
                        ControllerPacket.SPECIAL_BUTTON_FLAG;
    }

    public int getUsbDeviceId() {
        return device.getDeviceId();
    }

    public static boolean canClaimDevice(UsbDevice device) {
        return device != null
                && device.getVendorId() == VENDOR_ID
                && device.getProductId() == PRODUCT_ID
                && findHidInterface(device) != null;
    }

    private static UsbInterface findHidInterface(UsbDevice device) {
        if (device == null) {
            return null;
        }
        for (int i = 0; i < device.getInterfaceCount(); i++) {
            UsbInterface iface = device.getInterface(i);
            if (iface == null) {
                continue;
            }
            if (iface.getId() != HID_INTERFACE_ID
                    || iface.getAlternateSetting() != 0
                    || iface.getInterfaceClass() != UsbConstants.USB_CLASS_HID) {
                continue;
            }
            UsbEndpoint in = findEndpoint(iface, IN_ENDPOINT_ADDRESS, UsbConstants.USB_DIR_IN);
            UsbEndpoint out = findEndpoint(iface, OUT_ENDPOINT_ADDRESS, UsbConstants.USB_DIR_OUT);
            if (in != null && out != null) {
                return iface;
            }
        }
        return null;
    }

    private static UsbEndpoint findEndpoint(UsbInterface iface, int address, int direction) {
        if (iface == null) {
            return null;
        }
        for (int i = 0; i < iface.getEndpointCount(); i++) {
            UsbEndpoint ep = iface.getEndpoint(i);
            if (ep != null
                    && ep.getAddress() == address
                    && ep.getType() == UsbConstants.USB_ENDPOINT_XFER_INT
                    && ep.getDirection() == direction) {
                return ep;
            }
        }
        return null;
    }

    @Override
    public boolean start() {
        if (stopped) {
            performFinalCleanup();
            return false;
        }
        synchronized (stateLock) {
            if (started || closeStarted) {
                return false;
            }
        }

        UsbInterface iface = findHidInterface(device);
        if (iface == null) {
            LimeLog.warning("GameSir HID: no matching Interface 0 on " + device.getDeviceName());
            performFinalCleanup();
            return false;
        }
        boolean claimed;
        try {
            claimed = connection.claimInterface(iface, true);
        } catch (RuntimeException e) {
            LimeLog.warning("GameSir HID: claimInterface threw: " + e.getMessage());
            claimed = false;
        }
        if (!claimed) {
            LimeLog.warning("GameSir HID: failed to claim Interface 0 on " + device.getDeviceName());
            performFinalCleanup();
            return false;
        }
        registerPendingRelease(device.getDeviceName(), closeLatch);
        synchronized (usbWriteLock) {
            hidInterface = iface;
        }

        UsbEndpoint foundIn = findEndpoint(iface, IN_ENDPOINT_ADDRESS, UsbConstants.USB_DIR_IN);
        UsbEndpoint foundOut = findEndpoint(iface, OUT_ENDPOINT_ADDRESS, UsbConstants.USB_DIR_OUT);
        if (foundIn == null || foundOut == null) {
            LimeLog.warning("GameSir HID: missing required interrupt endpoints");
            performFinalCleanup();
            return false;
        }
        if (stopped) {
            performFinalCleanup();
            return false;
        }

        synchronized (stateLock) {
            if (stopped || closeStarted) {
                // Fall through to cleanup outside the lock.
            } else {
                synchronized (usbWriteLock) {
                    inEndpt = foundIn;
                    outEndpt = foundOut;
                }
                started = true;
                readLoopActive = true;
                outputLoopActive = true;
                outputThread = new Thread(this::outputLoop, "GameSir HID OUT-" + getControllerId());
                inputThread = new Thread(this::readLoop, "GameSir HID IN-" + getControllerId());
                outputThread.start();
                inputThread.start();
                return true;
            }
        }
        performFinalCleanup();
        return false;
    }

    @Override
    public void stop() {
        stopped = true;
        if (!stopQueued.compareAndSet(false, true)) {
            return;
        }
        Thread reader;
        Thread writer;
        synchronized (stateLock) {
            reader = inputThread;
            writer = outputThread;
            inputThread = null;
            outputThread = null;
        }
        synchronized (outputLock) {
            outputStopped = true;
            desiredDirty = false;
            desiredLeft = 0;
            desiredRight = 0;
            zeroRetryAtNs = 0L;
            outputLock.notifyAll();
        }
        if (reader != null) {
            reader.interrupt();
        }
        if (writer != null) {
            writer.interrupt();
        }
        runOnUsbWorker(() -> finishStop(reader, writer));
    }

    private void finishStop(Thread reader, Thread writer) {
        long timeoutMs = stopJoinTimeoutMs;
        joinQuietly(writer, timeoutMs);
        joinQuietly(reader, timeoutMs);
        boolean closeNow;
        synchronized (stateLock) {
            if (closeStarted) {
                return;
            }
            if (readLoopActive || outputLoopActive) {
                closeOnReadExit = true;
                closeNow = false;
            } else {
                closeNow = true;
            }
        }
        if (closeNow) {
            performFinalCleanup();
        }
    }

    private static void joinQuietly(Thread thread, long timeoutMs) {
        if (thread == null || thread == Thread.currentThread()) {
            return;
        }
        try {
            thread.join(Math.max(1L, timeoutMs));
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
        }
    }

    private void performFinalCleanup() {
        boolean wasAdded;
        synchronized (stateLock) {
            if (closeStarted || readLoopActive || outputLoopActive) {
                return;
            }
            closeStarted = true;
            wasAdded = added;
            added = false;
        }

        boolean sendZeroRumble;
        synchronized (outputLock) {
            sendZeroRumble = needsZeroStop;
        }

        synchronized (usbWriteLock) {
            if (!closed) {
                if (sendZeroRumble && outEndpt != null
                        && writeRumbleReportLocked((short) 0, (short) 0)) {
                    synchronized (outputLock) {
                        needsZeroStop = false;
                    }
                }
                UsbInterface iface = hidInterface;
                int ifaceId = iface != null ? iface.getId() : HID_INTERFACE_ID;
                if (iface != null) {
                    try {
                        if (!connection.releaseInterface(iface)) {
                            LimeLog.warning("Failed to release GameSir HID Interface 0");
                        }
                    } catch (RuntimeException e) {
                        LimeLog.warning("GameSir HID releaseInterface threw: " + e.getMessage());
                    }
                    hidInterface = null;
                }
                int fd = -1;
                try {
                    fd = connection.getFileDescriptor();
                } catch (RuntimeException | UnsatisfiedLinkError ignored) {
                }
                if (fd >= 0) {
                    try {
                        MoonBridge.restoreUsbAudio(fd, ifaceId);
                    } catch (UnsatisfiedLinkError | RuntimeException ignored) {
                    }
                }
                try {
                    connection.close();
                } catch (RuntimeException e) {
                    LimeLog.warning("GameSir HID connection close threw: " + e.getMessage());
                }
                closed = true;
            }
        }

        closeLatch.countDown();
        clearPendingRelease(device.getDeviceName(), closeLatch);
        if (wasAdded) {
            notifyDeviceRemoved();
        }
    }

    private void readLoop() {
        try {
            long delayMs = inputAnnounceDelayMs;
            if (delayMs > 0) {
                try {
                    Thread.sleep(delayMs);
                } catch (InterruptedException e) {
                    Thread.currentThread().interrupt();
                    return;
                }
            }
            synchronized (stateLock) {
                if (stopped) {
                    return;
                }
                added = true;
                notifyDeviceAdded();
            }

            UsbEndpoint in = inEndpt;
            if (in == null) {
                return;
            }
            byte[] buffer = new byte[Math.max(64, in.getMaxPacketSize())];
            while (!stopped && !Thread.currentThread().isInterrupted()) {
                int res;
                int consecutiveZlps = 0;
                do {
                    long lastMillis = SystemClock.uptimeMillis();
                    res = connection.bulkTransfer(in, buffer, buffer.length, READ_TIMEOUT_MS);
                    if (res == 0) {
                        consecutiveZlps++;
                        if (consecutiveZlps >= 16) {
                            SystemClock.sleep(1);
                        }
                        continue;
                    }
                    consecutiveZlps = 0;
                    if (res == -1 && SystemClock.uptimeMillis() - lastMillis < FAST_FAIL_THRESHOLD_MS) {
                        LimeLog.warning("GameSir G7 Pro 8K HID I/O error");
                        stop();
                        break;
                    }
                } while ((res == -1 || res == 0)
                        && !stopped && !Thread.currentThread().isInterrupted());

                if (res <= 0 || stopped || Thread.currentThread().isInterrupted()) {
                    break;
                }
                if (parseInputReport(buffer, res) && !stopped && !Thread.currentThread().isInterrupted()) {
                    reportInput();
                }
            }
        } catch (RuntimeException e) {
            LimeLog.warning("GameSir G7 Pro 8K HID read threw: " + e.getMessage());
        } finally {
            boolean closeNow = false;
            synchronized (stateLock) {
                readLoopActive = false;
                if (closeOnReadExit && !outputLoopActive && !closeStarted) {
                    closeNow = true;
                }
            }
            if (closeNow) {
                performFinalCleanup();
            } else if (!stopped) {
                stop();
            }
        }
    }

    private void outputLoop() {
        try {
            while (!stopped && !Thread.currentThread().isInterrupted()) {
                int sendLeft;
                int sendRight;
                synchronized (outputLock) {
                    while (!stopped && !outputStopped) {
                        long nowNs = System.nanoTime();
                        boolean desiredNonZero = desiredLeft != 0 || desiredRight != 0;
                        if (desiredDirty) {
                            if (!desiredNonZero && zeroRetryAtNs > nowNs) {
                                long waitMs = Math.max(1L,
                                        (zeroRetryAtNs - nowNs + 999_999L) / 1_000_000L);
                                try {
                                    outputLock.wait(waitMs);
                                } catch (InterruptedException e) {
                                    Thread.currentThread().interrupt();
                                    return;
                                }
                                continue;
                            }
                            break;
                        }
                        if (desiredNonZero) {
                            long intervalNs = TimeUnit.MILLISECONDS.toNanos(
                                    Math.max(1L, rumbleKeepaliveIntervalMs));
                            long remainingNs = intervalNs - (nowNs - lastSendNs);
                            if (remainingNs <= 0L) {
                                break;
                            }
                            long waitMs = Math.max(1L, (remainingNs + 999_999L) / 1_000_000L);
                            try {
                                outputLock.wait(waitMs);
                            } catch (InterruptedException e) {
                                Thread.currentThread().interrupt();
                                return;
                            }
                        } else {
                            try {
                                outputLock.wait();
                            } catch (InterruptedException e) {
                                Thread.currentThread().interrupt();
                                return;
                            }
                        }
                    }
                    if (stopped || outputStopped) {
                        return;
                    }
                    long nowNs = System.nanoTime();
                    boolean desiredNonZero = desiredLeft != 0 || desiredRight != 0;
                    if (desiredDirty && (desiredNonZero || zeroRetryAtNs <= nowNs)) {
                        sendLeft = desiredLeft;
                        sendRight = desiredRight;
                        desiredDirty = false;
                        zeroRetryAtNs = 0L;
                    } else if (desiredNonZero
                            && nowNs - lastSendNs >= TimeUnit.MILLISECONDS.toNanos(
                                    Math.max(1L, rumbleKeepaliveIntervalMs))) {
                        sendLeft = desiredLeft;
                        sendRight = desiredRight;
                    } else {
                        continue;
                    }
                    writeInFlight = true;
                    inFlightLeft = sendLeft;
                    inFlightRight = sendRight;
                    if (sendLeft != 0 || sendRight != 0) {
                        needsZeroStop = true;
                    }
                }

                short sendLow = (short) (sendLeft << 8);
                short sendHigh = (short) (sendRight << 8);
                boolean ok = writeRumbleReport(sendLow, sendHigh);
                boolean sentNonZero = sendLeft != 0 || sendRight != 0;
                synchronized (outputLock) {
                    writeInFlight = false;
                    inFlightLeft = 0;
                    inFlightRight = 0;
                    lastSendNs = System.nanoTime();
                    if (!sentNonZero) {
                        if (ok) {
                            needsZeroStop = false;
                            zeroRetryAtNs = 0L;
                        } else {
                            needsZeroStop = true;
                            if (!stopped && !outputStopped && desiredLeft == 0 && desiredRight == 0) {
                                desiredDirty = true;
                                zeroRetryAtNs = lastSendNs + TimeUnit.MILLISECONDS.toNanos(
                                        Math.max(1L, zeroRetryBackoffMs));
                            }
                        }
                    }
                }
            }
        } finally {
            boolean closeNow = false;
            synchronized (stateLock) {
                outputLoopActive = false;
                if (closeOnReadExit && !readLoopActive && !closeStarted) {
                    closeNow = true;
                }
            }
            if (closeNow) {
                performFinalCleanup();
            } else if (!stopped) {
                stop();
            }
        }
    }

    private boolean writeRumbleReport(short lowFreqMotor, short highFreqMotor) {
        synchronized (usbWriteLock) {
            return writeRumbleReportLocked(lowFreqMotor, highFreqMotor);
        }
    }

    private final byte[] rumbleReportBuf = new byte[RUMBLE_REPORT_SIZE];

    private boolean writeRumbleReportLocked(short lowFreqMotor, short highFreqMotor) {
        if (closed || outEndpt == null) {
            return false;
        }
        fillRumbleReport(rumbleReportBuf, lowFreqMotor, highFreqMotor);
        try {
            int res = connection.bulkTransfer(outEndpt, rumbleReportBuf, rumbleReportBuf.length, RUMBLE_TRANSFER_TIMEOUT_MS);
            if (res != rumbleReportBuf.length) {
                LimeLog.warning("GameSir HID rumble transfer failed: " + res);
                return false;
            }
            return true;
        } catch (RuntimeException e) {
            LimeLog.warning("GameSir HID rumble transfer threw: " + e.getMessage());
            return false;
        }
    }

    static void fillRumbleReport(byte[] report, short lowFreqMotor, short highFreqMotor) {
        report[0] = (byte) 0xA2;
        report[1] = 0x03;
        report[2] = (byte) ((lowFreqMotor >>> 8) & 0xFF);
        report[3] = (byte) ((highFreqMotor >>> 8) & 0xFF);
    }

    static byte[] buildRumbleReport(short lowFreqMotor, short highFreqMotor) {
        byte[] report = new byte[RUMBLE_REPORT_SIZE];
        fillRumbleReport(report, lowFreqMotor, highFreqMotor);
        return report;
    }

    @Override
    public void rumble(short lowFreqMotor, short highFreqMotor) {
        int left = (lowFreqMotor >>> 8) & 0xFF;
        int right = (highFreqMotor >>> 8) & 0xFF;
        synchronized (outputLock) {
            if (stopped || outputStopped) {
                return;
            }
            boolean isZero = left == 0 && right == 0;
            boolean inFlightNonZero = writeInFlight && (inFlightLeft != 0 || inFlightRight != 0);
            if (!hasDesired && isZero && !needsZeroStop && !inFlightNonZero) {
                return;
            }
            if (hasDesired && desiredLeft == left && desiredRight == right) {
                if (isZero && (needsZeroStop || inFlightNonZero)) {
                    desiredDirty = true;
                    // Preserve any active retry backoff for duplicate stops; only clear the
                    // backoff when a non-zero write is currently in flight.
                    if (inFlightNonZero) {
                        zeroRetryAtNs = 0L;
                    }
                    outputLock.notifyAll();
                }
                return;
            }
            hasDesired = true;
            desiredLeft = left;
            desiredRight = right;
            desiredDirty = true;
            zeroRetryAtNs = 0L;
            outputLock.notifyAll();
        }
    }

    @Override
    public void rumbleTriggers(short leftTrigger, short rightTrigger) {
        // The G7 Pro 8K exposes only its two grip rumble motors over this HID report.
    }

    boolean parseInputReport(byte[] data, int length) {
        if (data == null
                || length < INPUT_REPORT_SIZE
                || length > data.length
                || data.length < INPUT_REPORT_SIZE
                || data[0] != INPUT_REPORT_ID) {
            return false;
        }

        int rawButtons = (data[1] & 0xFF) | ((data[2] & 0xFF) << 8);
        int buttons = 0;
        if ((rawButtons & RAW_BTN_A) != 0) buttons |= ControllerPacket.A_FLAG;
        if ((rawButtons & RAW_BTN_B) != 0) buttons |= ControllerPacket.B_FLAG;
        if ((rawButtons & RAW_BTN_X) != 0) buttons |= ControllerPacket.X_FLAG;
        if ((rawButtons & RAW_BTN_Y) != 0) buttons |= ControllerPacket.Y_FLAG;
        if ((rawButtons & RAW_BTN_LB) != 0) buttons |= ControllerPacket.LB_FLAG;
        if ((rawButtons & RAW_BTN_RB) != 0) buttons |= ControllerPacket.RB_FLAG;
        if ((rawButtons & RAW_BTN_BACK) != 0) buttons |= ControllerPacket.BACK_FLAG;
        if ((rawButtons & RAW_BTN_PLAY) != 0) buttons |= ControllerPacket.PLAY_FLAG;
        if ((rawButtons & RAW_BTN_SPECIAL) != 0) buttons |= ControllerPacket.SPECIAL_BUTTON_FLAG;
        if ((rawButtons & RAW_BTN_LS) != 0) buttons |= ControllerPacket.LS_CLK_FLAG;
        if ((rawButtons & RAW_BTN_RS) != 0) buttons |= ControllerPacket.RS_CLK_FLAG;

        int hat = data[3] & 0x0F;
        if (hat < HATS.length) {
            buttons |= HATS[hat];
        }
        buttonFlags = buttons;

        leftStickX = stick(data[4]);
        leftStickY = stick(data[5]);
        rightStickX = stick(data[6]);
        rightStickY = stick(data[7]);
        leftTrigger = (data[8] & 0xFF) / 255.0f;
        rightTrigger = (data[9] & 0xFF) / 255.0f;
        return true;
    }

    private static float stick(byte value) {
        int centered = (value & 0xFF) - 128;
        return centered / (centered < 0 ? 128.0f : 127.0f);
    }
}
