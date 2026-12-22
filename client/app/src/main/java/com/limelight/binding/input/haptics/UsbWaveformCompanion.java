package com.limelight.binding.input.haptics;

import android.app.PendingIntent;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.hardware.input.InputManager;
import android.hardware.usb.UsbDevice;
import android.hardware.usb.UsbManager;
import android.os.Build;
import android.os.Handler;
import android.os.Looper;

import com.limelight.LimeLog;
import com.limelight.binding.input.ControllerHandler;
import com.limelight.binding.input.driver.DualSenseController;
import com.limelight.binding.input.driver.UsbDriverService;

import java.util.ArrayList;
import java.util.Collections;
import java.util.HashMap;
import java.util.HashSet;
import java.util.List;
import java.util.Map;
import java.util.Set;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.CopyOnWriteArraySet;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.RejectedExecutionException;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.function.Predicate;

/**
 * Passive USB waveform haptics discovery and output-only Razer Kishi companion coordinator.
 *
 * <p>Discovers both Sony DualSense USB UAC routes (owned by {@link DualSenseController}) and
 * Razer Kishi V2 / Ultra Sensa HD routes (owned as output-only {@link KishiUsbHapticsSink}
 * companions without claiming input interfaces or allocating a second gamepad slot). Never
 * opens a USB device until permission is granted, never prompts unsolicited permission dialogs,
 * and yields immediately whenever a device is held by USB forwarding. All blocking USB opens,
 * control transfers, and teardown waits run off the caller/UI thread on {@link #ioExecutor}.
 */
public final class UsbWaveformCompanion {
    private static final String ACTION_WAVEFORM_USB_PERMISSION =
            "com.limelight.WAVEFORM_HAPTICS_USB_PERMISSION";

    private static final CopyOnWriteArraySet<UsbWaveformCompanion> activeInstances =
            new CopyOnWriteArraySet<>();

    private final Context appContext;
    private final UsbManager usbManager;
    private final InputManager inputManager;
    private final ControllerHandler controllerHandler;
    private final Predicate<UsbDevice> isForwarded;
    private final WaveformBackendRegistry registry = new WaveformBackendRegistry();
    private final WaveformBackendRegistry.RouteCatalog catalog = new WaveformBackendRegistry.RouteCatalog();
    private final Handler mainHandler = new Handler(Looper.getMainLooper());
    private final Runnable slotTopologyListener = this::refresh;
    private final ExecutorService ioExecutor = Executors.newSingleThreadExecutor(r -> {
        Thread t = new Thread(r, "UsbWaveformCompanion");
        t.setDaemon(true);
        return t;
    });
    private final AtomicBoolean refreshQueued = new AtomicBoolean(false);
    private final Object stateLock = new Object();

    private final Map<String, UsbDevice> discoveredDevices = new HashMap<>();
    private final Map<String, CompanionBinding> activeCompanions = new HashMap<>();
    private final Map<String, KishiUsbHapticsSink> stoppingCompanions = new ConcurrentHashMap<>();
    private final Map<String, CountDownLatch> inFlightOpens = new ConcurrentHashMap<>();
    private final Set<String> forwardedDeviceKeys = new HashSet<>();
    private final Map<String, Long> routeTokens = new HashMap<>();

    private long generation;
    private volatile Runnable onRoutesChanged;
    private boolean started;
    private volatile boolean stopped;

    private static final class CompanionBinding {
        final long token;
        final short playerSlot;
        final KishiUsbHapticsSink sink;

        CompanionBinding(long token, short playerSlot, KishiUsbHapticsSink sink) {
            this.token = token;
            this.playerSlot = playerSlot;
            this.sink = sink;
        }
    }

    private final BroadcastReceiver usbReceiver = new BroadcastReceiver() {
        @Override
        public void onReceive(Context context, Intent intent) {
            if (intent == null || stopped) {
                return;
            }
            String action = intent.getAction();
            if (ACTION_WAVEFORM_USB_PERMISSION.equals(action)) {
                UsbDevice dev = extractUsbDevice(intent);
                boolean granted = intent.getBooleanExtra(UsbManager.EXTRA_PERMISSION_GRANTED, false);
                if (granted && dev != null && DualSenseController.canClaimDevice(dev)) {
                    // Hand off newly permitted DualSense to UsbDriverService so it opens
                    // DualSenseController with waveform haptics instead of remaining INITIALIZING.
                    UsbDriverService.claimDualSenseForWaveform(dev);
                }
                refresh();
            } else if (UsbManager.ACTION_USB_DEVICE_ATTACHED.equals(action)
                    || UsbManager.ACTION_USB_DEVICE_DETACHED.equals(action)) {
                if (UsbManager.ACTION_USB_DEVICE_DETACHED.equals(action)) {
                    UsbDevice dev = extractUsbDevice(intent);
                    if (dev != null && dev.getDeviceName() != null) {
                        synchronized (stateLock) {
                            forwardedDeviceKeys.remove(dev.getDeviceName());
                        }
                    }
                }
                refresh();
            }
        }
    };

    private final InputManager.InputDeviceListener inputDeviceListener = new InputManager.InputDeviceListener() {
        @Override public void onInputDeviceAdded(int deviceId) { refresh(); }
        @Override public void onInputDeviceRemoved(int deviceId) { refresh(); }
        @Override public void onInputDeviceChanged(int deviceId) { refresh(); }
    };

    public UsbWaveformCompanion(
            Context context,
            ControllerHandler controllerHandler,
            Predicate<UsbDevice> isForwarded) {
        this.appContext = context.getApplicationContext();
        this.usbManager = (UsbManager) this.appContext.getSystemService(Context.USB_SERVICE);
        this.inputManager = (InputManager) this.appContext.getSystemService(Context.INPUT_SERVICE);
        this.controllerHandler = controllerHandler;
        this.isForwarded = isForwarded != null ? isForwarded : dev -> false;
    }

    /**
     * Pure passive scan used during stream preflight to detect whether an eligible Razer Kishi
     * Sensa HD USB device is attached (performs zero USB opens or interface claims).
     */
    public static boolean hasEligibleKishiAttached(Context context) {
        if (context == null || Build.VERSION.SDK_INT < Build.VERSION_CODES.O) {
            return false;
        }
        UsbManager manager = (UsbManager) context.getSystemService(Context.USB_SERVICE);
        if (manager == null) {
            return false;
        }
        Map<String, UsbDevice> list;
        try {
            list = manager.getDeviceList();
        } catch (RuntimeException e) {
            return false;
        }
        if (list == null || list.isEmpty()) {
            return false;
        }
        WaveformBackendRegistry reg = new WaveformBackendRegistry();
        for (UsbDevice dev : list.values()) {
            WaveformBackendRegistry.Candidate candidate =
                    reg.match(WaveformBackendRegistry.DeviceIdentity.fromUsbDevice(dev));
            if (candidate != null
                    && WaveformBackendRegistry.PROFILE_RAZER_KISHI_USB.equals(candidate.capability.profileId)
                    && candidate.capability.sinkSupported) {
                return true;
            }
        }
        return false;
    }

    public void setOnRoutesChanged(Runnable listener) {
        this.onRoutesChanged = listener;
    }

    public void start() {
        synchronized (stateLock) {
            if (started || stopped) {
                return;
            }
            started = true;
        }
        activeInstances.add(this);
        IntentFilter filter = new IntentFilter();
        filter.addAction(UsbManager.ACTION_USB_DEVICE_ATTACHED);
        filter.addAction(UsbManager.ACTION_USB_DEVICE_DETACHED);
        filter.addAction(ACTION_WAVEFORM_USB_PERMISSION);
        registerUsbReceiver(filter);
        if (inputManager != null) {
            inputManager.registerInputDeviceListener(inputDeviceListener, mainHandler);
        }
        if (controllerHandler != null) {
            controllerHandler.addSlotTopologyListener(slotTopologyListener);
        }
        if (stopped) {
            activeInstances.remove(this);
            if (controllerHandler != null) {
                controllerHandler.removeSlotTopologyListener(slotTopologyListener);
            }
            unregisterListeners();
            return;
        }
        refresh();
    }

    @android.annotation.SuppressLint("UnspecifiedRegisterReceiverFlag")
    private void registerUsbReceiver(IntentFilter filter) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            appContext.registerReceiver(usbReceiver, filter, Context.RECEIVER_NOT_EXPORTED);
        } else {
            appContext.registerReceiver(usbReceiver, filter);
        }
    }

    private void unregisterListeners() {
        try {
            appContext.unregisterReceiver(usbReceiver);
        } catch (RuntimeException ignored) {
        }
        if (inputManager != null) {
            try {
                inputManager.unregisterInputDeviceListener(inputDeviceListener);
            } catch (RuntimeException ignored) {
            }
        }
    }

    public void stop() {
        boolean wasStarted;
        List<CompanionBinding> toStop;
        synchronized (stateLock) {
            if (stopped) {
                return;
            }
            stopped = true;
            generation++;
            wasStarted = started;
            started = false;
            toStop = new ArrayList<>(activeCompanions.values());
            activeCompanions.clear();
            forwardedDeviceKeys.clear();
            discoveredDevices.clear();
            routeTokens.clear();
            catalog.clear();
        }
        activeInstances.remove(this);
        if (controllerHandler != null) {
            controllerHandler.removeSlotTopologyListener(slotTopologyListener);
        }
        if (wasStarted) {
            unregisterListeners();
        }
        for (CompanionBinding binding : toStop) {
            binding.sink.setOnFailure(null);
            binding.sink.setOnTestStateChanged(null);
            binding.sink.setOnPlaybackChanged(null);
            if (controllerHandler != null) {
                controllerHandler.unregisterCompanionWaveformSink(binding.playerSlot, binding.sink);
                controllerHandler.setHardwareWaveformActive(binding.playerSlot, false);
            }
            binding.sink.stopAsync();
        }
        if (controllerHandler != null) {
            Map<String, DualSenseController> activeDualSenses = new HashMap<>();
            Map<String, Short> slots = new HashMap<>();
            controllerHandler.collectActiveDualSenses(activeDualSenses, slots);
            for (DualSenseController ds : activeDualSenses.values()) {
                ds.setWaveformUiListener(null);
            }
        }
        try {
            ioExecutor.execute(() -> {
                for (CompanionBinding binding : toStop) {
                    binding.sink.awaitShutdown(300L);
                }
                for (KishiUsbHapticsSink stopping : stoppingCompanions.values()) {
                    stopping.awaitShutdown(300L);
                }
                stoppingCompanions.clear();
            });
        } catch (RejectedExecutionException ignored) {
            stoppingCompanions.clear();
        }
        ioExecutor.shutdown();
    }

    /**
     * Releases any active Kishi interface-3 companion for {@code device} across all active
     * in-process instances and holds it unclaimed while USB forwarding owns the device.
     */
    public static void releaseActiveDevice(UsbDevice device) {
        if (device == null) {
            return;
        }
        for (UsbWaveformCompanion companion : activeInstances) {
            companion.releaseDeviceForForwarding(device);
        }
    }

    /**
     * Waits boundedly off the main thread for any tearing-down Kishi interface-3 companion on
     * {@code device} to finish {@code releaseInterface} and {@code close} before usbfs attach.
     */
    public static boolean awaitDeviceRelease(UsbDevice device, long timeoutMs) {
        if (device == null) {
            return true;
        }
        boolean allReleased = true;
        for (UsbWaveformCompanion companion : activeInstances) {
            if (!companion.awaitDeviceReleaseLocal(device, timeoutMs)) {
                allReleased = false;
            }
        }
        return allReleased;
    }

    /** Clears forwarding holds for {@code device} and refreshes routes if still attached. */
    public static void onForwardingEnded(UsbDevice device) {
        if (device == null || device.getDeviceName() == null) {
            return;
        }
        String key = device.getDeviceName();
        for (UsbWaveformCompanion companion : activeInstances) {
            boolean removed;
            synchronized (companion.stateLock) {
                removed = companion.forwardedDeviceKeys.remove(key);
            }
            if (removed) {
                companion.refresh();
            }
        }
    }

    /** Clears all forwarding holds across active instances and refreshes attached devices. */
    public static void clearForwardingHolds() {
        for (UsbWaveformCompanion companion : activeInstances) {
            boolean cleared;
            synchronized (companion.stateLock) {
                cleared = !companion.forwardedDeviceKeys.isEmpty();
                companion.forwardedDeviceKeys.clear();
            }
            if (cleared) {
                companion.refresh();
            }
        }
    }

    void releaseDeviceForForwarding(UsbDevice device) {
        if (stopped || device == null || device.getDeviceName() == null) {
            return;
        }
        String key = device.getDeviceName();
        CompanionBinding binding;
        synchronized (stateLock) {
            if (stopped) {
                return;
            }
            generation++;
            forwardedDeviceKeys.add(key);
            binding = activeCompanions.remove(key);
            if (binding != null) {
                stoppingCompanions.put(key, binding.sink);
            }
        }
        if (binding != null) {
            binding.sink.setOnFailure(null);
            binding.sink.setOnTestStateChanged(null);
            binding.sink.setOnPlaybackChanged(null);
            if (controllerHandler != null) {
                controllerHandler.unregisterCompanionWaveformSink(binding.playerSlot, binding.sink);
                controllerHandler.setHardwareWaveformActive(binding.playerSlot, false);
            }
            binding.sink.stopAsync();
            catalog.updateAvailability(
                    key, binding.token, WaveformBackendRegistry.Availability.BUSY,
                    binding.playerSlot, false, false);
            catalog.updateActivity(key, binding.token, false, false);
            notifyChanged();
        }
    }

    boolean awaitDeviceReleaseLocal(UsbDevice device, long timeoutMs) {
        if (device == null || device.getDeviceName() == null) {
            return true;
        }
        String key = device.getDeviceName();
        long deadlineNs = System.nanoTime() + TimeUnit.MILLISECONDS.toNanos(Math.max(0L, timeoutMs));
        CountDownLatch openLatch = inFlightOpens.get(key);
        if (openLatch != null) {
            long remainingMs = TimeUnit.NANOSECONDS.toMillis(Math.max(0L, deadlineNs - System.nanoTime()));
            try {
                if (!openLatch.await(remainingMs, TimeUnit.MILLISECONDS)) {
                    return false;
                }
            } catch (InterruptedException e) {
                Thread.currentThread().interrupt();
                return false;
            }
        }
        KishiUsbHapticsSink stopping = stoppingCompanions.get(key);
        if (stopping == null) {
            return true;
        }
        long remainingMs = TimeUnit.NANOSECONDS.toMillis(Math.max(0L, deadlineNs - System.nanoTime()));
        boolean finished = stopping.awaitShutdown(remainingMs);
        if (finished) {
            stoppingCompanions.remove(key, stopping);
        }
        return finished;
    }

    /** Re-scans attached USB devices and updates passive route snapshots and Kishi companions. */
    public void refresh() {
        if (stopped || usbManager == null) {
            return;
        }
        if (!refreshQueued.compareAndSet(false, true)) {
            return;
        }
        try {
            ioExecutor.execute(() -> {
                refreshQueued.set(false);
                runRefresh();
            });
        } catch (RejectedExecutionException ignored) {
            refreshQueued.set(false);
        }
    }

    private void runRefresh() {
        if (stopped || usbManager == null) {
            return;
        }
        Map<String, UsbDevice> deviceMap;
        try {
            deviceMap = usbManager.getDeviceList();
        } catch (RuntimeException e) {
            return;
        }
        if (deviceMap == null) {
            deviceMap = Collections.emptyMap();
        }

        Set<String> seenKeys = new HashSet<>();
        Map<String, DualSenseController> activeDualSenses = new HashMap<>();
        Map<String, Short> dualSenseSlots = new HashMap<>();
        if (controllerHandler != null) {
            controllerHandler.collectActiveDualSenses(activeDualSenses, dualSenseSlots);
        }

        for (UsbDevice dev : deviceMap.values()) {
            if (stopped) {
                return;
            }
            WaveformBackendRegistry.DeviceIdentity identity =
                    WaveformBackendRegistry.DeviceIdentity.fromUsbDevice(dev);
            WaveformBackendRegistry.Candidate candidate = registry.match(identity);
            if (candidate == null) {
                continue;
            }
            String key = identity.deviceKey;
            seenKeys.add(key);
            boolean forwardedByKey;
            synchronized (stateLock) {
                if (stopped) {
                    return;
                }
                discoveredDevices.put(key, dev);
                forwardedByKey = forwardedDeviceKeys.contains(key);
            }

            boolean forwarded = forwardedByKey || isForwarded.test(dev);
            if (WaveformBackendRegistry.PROFILE_DUALSENSE_USB.equals(candidate.capability.profileId)) {
                updateDualSenseRoute(dev, candidate, forwarded, activeDualSenses.get(key), dualSenseSlots.get(key));
            } else if (WaveformBackendRegistry.PROFILE_RAZER_KISHI_USB.equals(candidate.capability.profileId)) {
                updateKishiRoute(dev, candidate, forwarded);
            }
        }

        // Tear down detached devices.
        List<String> detached = new ArrayList<>();
        synchronized (stateLock) {
            if (stopped) {
                return;
            }
            for (String existingKey : routeTokens.keySet()) {
                if (!seenKeys.contains(existingKey)) {
                    detached.add(existingKey);
                }
            }
        }
        for (String key : detached) {
            teardownCompanion(key);
            synchronized (stateLock) {
                if (stopped) {
                    return;
                }
                discoveredDevices.remove(key);
                routeTokens.remove(key);
                catalog.remove(key);
            }
        }

        notifyChanged();
    }

    private void updateDualSenseRoute(
            UsbDevice dev,
            WaveformBackendRegistry.Candidate candidate,
            boolean forwarded,
            DualSenseController controller,
            Short slot) {
        WaveformBackendRegistry.Availability availability;
        short playerSlot = slot != null ? slot : (short) -1;
        boolean playbackActive = false;
        boolean testing = false;
        boolean canTest = false;
        boolean canRequestPermission = false;

        String key = candidate.device.deviceKey;
        if (forwarded) {
            availability = WaveformBackendRegistry.Availability.BUSY;
        } else if (controller != null && controller.isWaveformReady()) {
            availability = WaveformBackendRegistry.Availability.READY;
            playbackActive = controller.isWaveformActive();
            testing = controller.isWaveformTesting();
            canTest = true;
        } else if (!usbManager.hasPermission(dev)) {
            availability = WaveformBackendRegistry.Availability.NEEDS_PERMISSION;
            canRequestPermission = true;
        } else if (Build.VERSION.SDK_INT < candidate.capability.minApiLevel) {
            availability = WaveformBackendRegistry.Availability.UNSUPPORTED_PATH;
        } else {
            availability = WaveformBackendRegistry.Availability.INITIALIZING;
        }

        final long token;
        synchronized (stateLock) {
            if (stopped) {
                return;
            }
            Long existingToken = routeTokens.get(key);
            if (existingToken == null) {
                token = catalog.register(new WaveformBackendRegistry.RouteSnapshot(
                        0L,
                        key,
                        candidate.capability.profileId,
                        candidate.capability.displayName,
                        candidate.capability.transportDetail,
                        candidate.capability.ownership,
                        availability,
                        playerSlot,
                        playbackActive,
                        testing,
                        canRequestPermission,
                        canTest));
                routeTokens.put(key, token);
            } else {
                token = existingToken;
                catalog.updateAvailability(
                        key,
                        token,
                        availability,
                        playerSlot,
                        canRequestPermission,
                        canTest);
                catalog.updateActivity(key, token, playbackActive, testing);
            }
        }

        if (controller != null) {
            if (availability == WaveformBackendRegistry.Availability.READY) {
                controller.setWaveformUiListener(() -> {
                    if (!stopped) {
                        catalog.updateActivity(
                                key, token, controller.isWaveformActive(), controller.isWaveformTesting());
                        notifyChanged();
                    }
                });
            } else {
                controller.setWaveformUiListener(null);
            }
        }
    }

    private void updateKishiRoute(
            UsbDevice dev,
            WaveformBackendRegistry.Candidate candidate,
            boolean forwarded) {
        String key = candidate.device.deviceKey;
        short slot = controllerHandler != null
                ? controllerHandler.findUniqueInputSlotForUsb(dev.getVendorId(), dev.getProductId())
                : (short) -1;
        boolean uniquelyAssociated = slot >= 0;
        boolean hasPermission = usbManager.hasPermission(dev);

        WaveformBackendRegistry.Availability policyState = WaveformBackendRegistry.ActivationPolicy.evaluate(
                candidate,
                Build.VERSION.SDK_INT,
                hasPermission,
                uniquelyAssociated,
                forwarded);

        CompanionBinding existing;
        synchronized (stateLock) {
            if (stopped) {
                return;
            }
            existing = activeCompanions.get(key);
        }
        if (policyState != WaveformBackendRegistry.Availability.INITIALIZING) {
            teardownCompanion(key);
            synchronized (stateLock) {
                if (stopped) {
                    return;
                }
                registerOrUpdateRouteLocked(
                        candidate,
                        policyState,
                        slot,
                        false,
                        false,
                        policyState == WaveformBackendRegistry.Availability.NEEDS_PERMISSION,
                        false);
            }
            return;
        }

        // Reuse an operational companion if still on the same slot.
        if (existing != null && existing.sink.isOperational() && existing.playerSlot == slot) {
            synchronized (stateLock) {
                if (stopped) {
                    return;
                }
                registerOrUpdateRouteLocked(
                        candidate,
                        WaveformBackendRegistry.Availability.READY,
                        slot,
                        existing.sink.isPlaybackActive(),
                        existing.sink.isTesting(),
                        false,
                        existing.sink.canTest());
            }
            return;
        }

        teardownCompanion(key);
        long token;
        long openGen;
        CountDownLatch openLatch;
        synchronized (stateLock) {
            if (stopped || forwardedDeviceKeys.contains(key)) {
                return;
            }
            token = ensureRouteTokenLocked(candidate, WaveformBackendRegistry.Availability.INITIALIZING, slot);
            openGen = generation;
            openLatch = new CountDownLatch(1);
            inFlightOpens.put(key, openLatch);
        }

        try {
            KishiUsbHapticsSink sink = Build.VERSION.SDK_INT >= Build.VERSION_CODES.O
                    ? KishiUsbHapticsSink.open(usbManager, dev)
                    : null;
            if (sink == null) {
                boolean shouldMarkFailed;
                synchronized (stateLock) {
                    shouldMarkFailed = !stopped && generation == openGen && !forwardedDeviceKeys.contains(key);
                }
                if (shouldMarkFailed) {
                    catalog.updateAvailability(
                            key, token, WaveformBackendRegistry.Availability.FAILED, slot, false, false);
                }
                return;
            }
            sink.setOnPlaybackChanged(active -> {
                if (controllerHandler != null) {
                    controllerHandler.setHardwareWaveformActive(slot, active);
                }
                catalog.updateActivity(key, token, active, sink.isTesting());
                notifyChanged();
            });
            sink.setOnTestStateChanged(isTesting -> {
                catalog.updateActivity(key, token, sink.isPlaybackActive(), isTesting);
                notifyChanged();
            });
            sink.setOnFailure(() -> scheduleFailureHandling(key, token, slot, sink));

            boolean forwardedNow = isForwarded.test(dev);
            CompanionBinding binding = null;
            synchronized (stateLock) {
                if (!stopped && generation == openGen && !forwardedNow && !forwardedDeviceKeys.contains(key)) {
                    binding = new CompanionBinding(token, slot, sink);
                    activeCompanions.put(key, binding);
                }
            }
            if (binding == null) {
                sink.setOnFailure(null);
                sink.setOnTestStateChanged(null);
                sink.setOnPlaybackChanged(null);
                sink.stop();
                return;
            }
            if (controllerHandler != null) {
                controllerHandler.registerCompanionWaveformSink(slot, sink);
            }
            boolean stillActive;
            synchronized (stateLock) {
                stillActive = !stopped && activeCompanions.get(key) == binding;
            }
            if (!stillActive) {
                if (controllerHandler != null) {
                    controllerHandler.unregisterCompanionWaveformSink(slot, sink);
                }
                return;
            }
            catalog.updateAvailability(
                    key, token, WaveformBackendRegistry.Availability.READY, slot, false, sink.canTest());
        } finally {
            inFlightOpens.remove(key, openLatch);
            openLatch.countDown();
        }
    }

    private void scheduleFailureHandling(
            String key, long token, short slot, KishiUsbHapticsSink failedSink) {
        if (stopped) {
            return;
        }
        try {
            ioExecutor.execute(() -> handleCompanionFailure(key, token, slot, failedSink));
        } catch (RejectedExecutionException ignored) {
        }
    }

    private void handleCompanionFailure(
            String key, long token, short slot, KishiUsbHapticsSink failedSink) {
        if (stopped) {
            return;
        }
        boolean removed = false;
        synchronized (stateLock) {
            if (stopped) {
                return;
            }
            CompanionBinding cur = activeCompanions.get(key);
            if (cur != null && cur.sink == failedSink && cur.token == token) {
                activeCompanions.remove(key);
                removed = true;
            }
        }
        if (removed) {
            if (controllerHandler != null) {
                controllerHandler.unregisterCompanionWaveformSink(slot, failedSink);
                controllerHandler.setHardwareWaveformActive(slot, false);
            }
            catalog.updateAvailability(
                    key, token, WaveformBackendRegistry.Availability.FAILED, slot, false, false);
            catalog.updateActivity(key, token, false, false);
            notifyChanged();
        }
    }

    private long ensureRouteTokenLocked(
            WaveformBackendRegistry.Candidate candidate,
            WaveformBackendRegistry.Availability availability,
            short slot) {
        String key = candidate.device.deviceKey;
        Long existing = routeTokens.get(key);
        if (existing != null) {
            catalog.updateAvailability(key, existing, availability, slot, false, false);
            return existing;
        }
        long token = catalog.register(new WaveformBackendRegistry.RouteSnapshot(
                0L,
                key,
                candidate.capability.profileId,
                candidate.capability.displayName,
                candidate.capability.transportDetail,
                candidate.capability.ownership,
                availability,
                slot,
                false,
                false,
                false,
                false));
        routeTokens.put(key, token);
        return token;
    }

    private void registerOrUpdateRouteLocked(
            WaveformBackendRegistry.Candidate candidate,
            WaveformBackendRegistry.Availability availability,
            short slot,
            boolean playbackActive,
            boolean testing,
            boolean canRequestPermission,
            boolean canTest) {
        String key = candidate.device.deviceKey;
        Long existing = routeTokens.get(key);
        if (existing == null) {
            long token = catalog.register(new WaveformBackendRegistry.RouteSnapshot(
                    0L,
                    key,
                    candidate.capability.profileId,
                    candidate.capability.displayName,
                    candidate.capability.transportDetail,
                    candidate.capability.ownership,
                    availability,
                    slot,
                    playbackActive,
                    testing,
                    canRequestPermission,
                    canTest));
            routeTokens.put(key, token);
        } else {
            catalog.updateAvailability(key, existing, availability, slot, canRequestPermission, canTest);
            catalog.updateActivity(key, existing, playbackActive, testing);
        }
    }

    private void teardownCompanion(String deviceKey) {
        KishiUsbHapticsSink stopping = stoppingCompanions.get(deviceKey);
        if (stopping != null) {
            if (stopping.awaitShutdown(300L)) {
                stoppingCompanions.remove(deviceKey, stopping);
            }
        }
        CompanionBinding binding;
        synchronized (stateLock) {
            binding = activeCompanions.remove(deviceKey);
            if (binding != null) {
                stoppingCompanions.put(deviceKey, binding.sink);
            }
        }
        if (binding != null) {
            binding.sink.setOnFailure(null);
            binding.sink.setOnTestStateChanged(null);
            binding.sink.setOnPlaybackChanged(null);
            if (controllerHandler != null) {
                controllerHandler.unregisterCompanionWaveformSink(binding.playerSlot, binding.sink);
                controllerHandler.setHardwareWaveformActive(binding.playerSlot, false);
            }
            binding.sink.stop();
            stoppingCompanions.remove(deviceKey, binding.sink);
        }
    }

    /** Returns immutable route snapshots for UI display (Control Center Waveform Haptics sheet). */
    public List<WaveformBackendRegistry.RouteSnapshot> getRoutes() {
        return catalog.snapshot();
    }

    /** Requests explicit Android USB permission for a route when the user clicks Grant. */
    public boolean requestPermission(String deviceKey) {
        if (stopped || usbManager == null || deviceKey == null) {
            return false;
        }
        UsbDevice dev;
        synchronized (stateLock) {
            if (stopped) {
                return false;
            }
            dev = discoveredDevices.get(deviceKey);
        }
        if (dev == null) {
            return false;
        }
        if (usbManager.hasPermission(dev)) {
            if (DualSenseController.canClaimDevice(dev)) {
                UsbDriverService.claimDualSenseForWaveform(dev);
            }
            refresh();
            return true;
        }
        int flags = PendingIntent.FLAG_UPDATE_CURRENT;
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            flags |= PendingIntent.FLAG_MUTABLE;
        }
        Intent intent = new Intent(ACTION_WAVEFORM_USB_PERMISSION);
        intent.setPackage(appContext.getPackageName());
        PendingIntent pi = PendingIntent.getBroadcast(appContext, dev.getDeviceId(), intent, flags);
        try {
            usbManager.requestPermission(dev, pi);
            return true;
        } catch (RuntimeException e) {
            LimeLog.warning("Waveform USB permission request failed: " + e.getMessage());
            return false;
        }
    }

    /** Starts or cancels the L->R hardware waveform test pulse for a route without blocking UI. */
    public void toggleTestPulse(String deviceKey) {
        if (stopped || deviceKey == null) {
            return;
        }
        try {
            ioExecutor.execute(() -> runToggleTestPulse(deviceKey));
        } catch (RejectedExecutionException ignored) {
        }
    }

    private void runToggleTestPulse(String deviceKey) {
        if (stopped) {
            return;
        }
        CompanionBinding companion;
        Long tok;
        synchronized (stateLock) {
            if (stopped) {
                return;
            }
            companion = activeCompanions.get(deviceKey);
            tok = routeTokens.get(deviceKey);
        }
        if (companion != null) {
            if (companion.sink.isTesting()) {
                companion.sink.cancelTest();
            } else {
                companion.sink.testChannels();
            }
            if (tok != null) {
                catalog.updateActivity(deviceKey, tok, companion.sink.isPlaybackActive(), companion.sink.isTesting());
            }
            notifyChanged();
            return;
        }
        if (controllerHandler == null) {
            return;
        }
        DualSenseController ds = controllerHandler.findDualSenseByUsbName(deviceKey);
        if (ds != null && ds.isWaveformReady()) {
            if (ds.isWaveformTesting()) {
                ds.cancelWaveformTest();
            } else {
                ds.testWaveformChannels();
            }
            if (tok != null) {
                catalog.updateActivity(deviceKey, tok, ds.isWaveformActive(), ds.isWaveformTesting());
            }
            notifyChanged();
        }
    }

    /** Cancels any active waveform test pulses off the UI thread (e.g. when Control Center sheet closes). */
    public void cancelAllTests() {
        if (stopped) {
            return;
        }
        try {
            ioExecutor.execute(this::runCancelAllTests);
        } catch (RejectedExecutionException ignored) {
        }
    }

    private void runCancelAllTests() {
        if (stopped) {
            return;
        }
        List<CompanionBinding> bindings;
        synchronized (stateLock) {
            if (stopped) {
                return;
            }
            bindings = new ArrayList<>(activeCompanions.values());
        }
        for (CompanionBinding binding : bindings) {
            binding.sink.cancelTest();
        }
        if (controllerHandler != null) {
            Map<String, DualSenseController> activeDualSenses = new HashMap<>();
            Map<String, Short> slots = new HashMap<>();
            controllerHandler.collectActiveDualSenses(activeDualSenses, slots);
            for (DualSenseController ds : activeDualSenses.values()) {
                ds.cancelWaveformTest();
            }
        }
        notifyChanged();
    }

    @SuppressWarnings("deprecation")
    private static UsbDevice extractUsbDevice(Intent intent) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            return intent.getParcelableExtra(UsbManager.EXTRA_DEVICE, UsbDevice.class);
        }
        return intent.getParcelableExtra(UsbManager.EXTRA_DEVICE);
    }

    private void notifyChanged() {
        Runnable listener = onRoutesChanged;
        if (listener != null) {
            mainHandler.post(listener);
        }
    }
}
