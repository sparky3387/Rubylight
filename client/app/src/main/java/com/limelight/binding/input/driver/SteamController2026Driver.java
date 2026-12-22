/**
 * Direct Android {@link android.hardware.usb.UsbManager} HID driver for the physical Steam
 * Controller (2026) over USB ({@code 28de:1302}) and its wireless puck ({@code 28de:1304}).
 *
 * <p>Claims the vendor HID interface, disables lizard mode, reads hardware firmware attributes
 * ({@code 0x5500_0008}) for host {@code vhf_steam} parity on connect and reconnect, decodes
 * {@code 0x42} input and {@code 0x43} battery reports (buttons, triggers, sticks, dual capacitive
 * trackpads, grip/stick touch, accel/gyro), and routes host {@code 0x5504} ({@code SteamHaptic})
 * and {@code 0x5505} ({@code SteamSettings}) directly back to hardware.
 *
 * <p>Report layouts, button masks, IMU scaling, and feature commands follow Valve's Steam
 * Controller (2026) HID protocol as captured in {@code Nonary/libvirtualgamepad}
 * ({@code include/libvirtualgamepad/sc26_usb.h}, MIT) and {@code Nonary/Vibepollo}
 * ({@code src/steam_controller_protocol.h}, GPL-3.0).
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

import java.nio.ByteBuffer;
import java.nio.ByteOrder;
import java.util.ArrayDeque;
import java.util.concurrent.atomic.AtomicBoolean;

public class SteamController2026Driver extends AbstractSteamController2026Driver {
    public static final int VALVE_VENDOR_ID = 0x28DE;
    public static final int PRODUCT_ID_USB = 0x1302;
    public static final int PRODUCT_ID_BLE = 0x1303;
    public static final int PRODUCT_ID_PUCK = 0x1304;

    // Arrival capabilities scoped to LI_CTYPE_STEAM (0x04).
    public static final short LI_CCAP_GRIP_SENSE = 0x0200;
    public static final short LI_CCAP_STICK_TOUCH = 0x0400;
    public static final short LI_CCAP_STEAM_HAPTIC = 0x0800;
    public static final short LI_CCAP_SC26_BUTTONS = 0x1000;
    public static final short LI_CCAP_STEAM_SETTINGS = 0x2000;
    /** 0x4000 on LI_CTYPE_STEAM (0x04); strictly distinct from PlayStation speaker 0x4000 on type 0x02. */
    public static final short LI_CCAP_STEAM_ATTRIBUTES = 0x4000;

    // Upper Moonlight button flags above MISC_FLAG (0x0020_0000).
    /** Shares 0x0040_0000 with Switch 2 Pro's C button; isolated by controller type / capability. */
    public static final int LEFT_GRIP_TOUCH_FLAG = 0x0040_0000;
    public static final int RIGHT_GRIP_TOUCH_FLAG = 0x0080_0000;
    public static final int LEFT_STICK_TOUCH_FLAG = 0x0100_0000;
    public static final int RIGHT_STICK_TOUCH_FLAG = 0x0200_0000;
    public static final int LEFT_PAD_CLICK_FLAG = 0x0400_0000;
    public static final int RIGHT_PAD_CLICK_FLAG = 0x0800_0000;
    public static final int LEFT_TRIGGER_CLICK_FLAG = 0x1000_0000;
    public static final int RIGHT_TRIGGER_CLICK_FLAG = 0x2000_0000;
    /** Capacitive touch-only flags that must not cancel Guide-hold or arm button chords. */
    public static final int CAPACITIVE_TOUCH_FLAGS =
            LEFT_GRIP_TOUCH_FLAG
                    | RIGHT_GRIP_TOUCH_FLAG
                    | LEFT_STICK_TOUCH_FLAG
                    | RIGHT_STICK_TOUCH_FLAG;
    /** Switch 2 Pro C-button wire bit (identical numeric bit to LEFT_GRIP_TOUCH_FLAG). */
    public static final int SWITCH2_C_BUTTON_FLAG = 0x0040_0000;

    // Raw SC26 HID input report (0x42) button bitmask.
    public static final int SC26_BTN_A = 0x0000_0001;
    public static final int SC26_BTN_B = 0x0000_0002;
    public static final int SC26_BTN_X = 0x0000_0004;
    public static final int SC26_BTN_Y = 0x0000_0008;
    public static final int SC26_BTN_QAM = 0x0000_0010;
    public static final int SC26_BTN_R3 = 0x0000_0020;
    public static final int SC26_BTN_VIEW = 0x0000_0040;
    public static final int SC26_BTN_R4 = 0x0000_0080;
    public static final int SC26_BTN_R5 = 0x0000_0100;
    public static final int SC26_BTN_R = 0x0000_0200;
    public static final int SC26_BTN_DPAD_DOWN = 0x0000_0400;
    public static final int SC26_BTN_DPAD_RIGHT = 0x0000_0800;
    public static final int SC26_BTN_DPAD_LEFT = 0x0000_1000;
    public static final int SC26_BTN_DPAD_UP = 0x0000_2000;
    public static final int SC26_BTN_MENU = 0x0000_4000;
    public static final int SC26_BTN_L3 = 0x0000_8000;
    public static final int SC26_BTN_STEAM = 0x0001_0000;
    public static final int SC26_BTN_L4 = 0x0002_0000;
    public static final int SC26_BTN_L5 = 0x0004_0000;
    public static final int SC26_BTN_L = 0x0008_0000;
    public static final int SC26_BTN_RIGHT_STICK_TOUCH = 0x0010_0000;
    public static final int SC26_BTN_RIGHT_PAD_TOUCH = 0x0020_0000;
    public static final int SC26_BTN_RIGHT_PAD_CLICK = 0x0040_0000;
    public static final int SC26_BTN_RIGHT_TRIGGER_CLICK = 0x0080_0000;
    public static final int SC26_BTN_LEFT_STICK_TOUCH = 0x0100_0000;
    public static final int SC26_BTN_LEFT_PAD_TOUCH = 0x0200_0000;
    public static final int SC26_BTN_LEFT_PAD_CLICK = 0x0400_0000;
    public static final int SC26_BTN_LEFT_TRIGGER_CLICK = 0x0800_0000;
    public static final int SC26_BTN_RIGHT_GRIP_TOUCH = 0x1000_0000;
    public static final int SC26_BTN_LEFT_GRIP_TOUCH = 0x2000_0000;

    // HID report IDs, sizes, and feature commands.
    public static final byte FEATURES_REPORT_ID = 0x01;
    public static final int FEATURE_REPORT_SIZE = 64;
    public static final byte INPUT_REPORT_ID = 0x42;
    public static final int INPUT_REPORT_SIZE = 54;
    public static final byte INPUT_REPORT_WIRELESS_ID = 0x45;
    public static final byte INPUT_REPORT_TIMESTAMPED_ID = 0x47;
    public static final int INPUT_REPORT_WIRELESS_SIZE = 46;
    public static final int INPUT_PAYLOAD_WIRELESS_SIZE = 45;
    public static final byte BATTERY_REPORT_ID = 0x43;
    public static final int BATTERY_REPORT_SIZE = 15;
    public static final byte WIRELESS_EVENT_REPORT_ID = 0x46;
    public static final byte WIRELESS_EVENT_ALT_REPORT_ID = 0x79;
    public static final byte WIRELESS_EVENT_DISCONNECT = 1;
    public static final byte WIRELESS_EVENT_CONNECT = 2;
    public static final byte HAPTIC_RUMBLE_ID = (byte) 0x80;
    public static final int HAPTIC_RUMBLE_REPORT_SIZE = 10;
    static final long RUMBLE_REFRESH_MS = 100L;

    public static final byte CMD_CLEAR_DIGITAL_MAPPINGS = (byte) 0x81;
    public static final byte CMD_GET_ATTRIBUTES_VALUES = (byte) 0x83;
    public static final byte CMD_SET_DEFAULT_DIGITAL_MAPPINGS = (byte) 0x85;
    public static final byte CMD_SET_SETTINGS_VALUES = (byte) 0x87;
    public static final byte CMD_LOAD_DEFAULT_SETTINGS = (byte) 0x8E;
    public static final byte CMD_GET_STRING_ATTRIBUTE = (byte) 0xAE;
    public static final byte CMD_GET_DEVICE_INFO = (byte) 0xF2;
    public static final int STRING_ATTRIBUTE_REQUEST_LENGTH = 0x15;

    public static final byte ATTR_CAPABILITIES = 2;
    public static final byte ATTR_FIRMWARE_BUILD_TIME = 4;
    public static final byte ATTR_BOARD_REVISION = 9;
    public static final byte ATTR_BOOTLOADER_BUILD_TIME = 10;

    public static final byte STRING_ATTR_BOARD_SERIAL = 0x00;
    public static final byte STRING_ATTR_UNIT_SERIAL = 0x01;

    public static final byte SETTING_LIZARD_MODE = 9;
    public static final byte SETTING_IMU_MODE = 48;
    public static final byte SETTING_WIRELESS_PACKET_VERSION = 49;
    public static final byte SETTING_LEFT_TRACKPAD_CLICK_PRESSURE = 52;
    public static final byte SETTING_RIGHT_TRACKPAD_CLICK_PRESSURE = 53;
    public static final byte SETTING_STEAM_WATCHDOG_ENABLE = 71;
    public static final int IMU_MODE_GYRO_ACCEL = 0x0018;

    private static final int[] HOST_SETTINGS_RESERVED = {
            SETTING_LIZARD_MODE,
            SETTING_IMU_MODE,
            SETTING_STEAM_WATCHDOG_ENABLE,
            SETTING_WIRELESS_PACKET_VERSION,
            SETTING_LEFT_TRACKPAD_CLICK_PRESSURE,
            SETTING_RIGHT_TRACKPAD_CLICK_PRESSURE,
    };

    public static final int STEAM_ATTRIBUTES_MAGIC = 0x5500_0008;
    public static final int STEAM_ATTRIBUTES_BYTES = 84;
    public static final byte LI_SCATTR_FIRMWARE_BUILD_TIME = 0x01;
    public static final byte LI_SCATTR_BOOTLOADER_BUILD_TIME = 0x02;
    public static final byte LI_SCATTR_BOARD_REVISION = 0x04;
    public static final byte LI_SCATTR_CAPABILITIES = 0x08;
    public static final byte LI_SCATTR_BUILD_ID = 0x40;
    public static final byte LI_SCATTR_SERIALS = (byte) 0x80;
    public static final byte LI_SCATTR_TRANSPORT_USB = 0;
    public static final byte LI_SCATTR_TRANSPORT_BLE = 1;
    public static final byte LI_SCATTR_TRANSPORT_PUCK = 2;

    public static final short SC26_ONLY_CAPABILITIES = (short) (
            LI_CCAP_GRIP_SENSE
                    | LI_CCAP_STICK_TOUCH
                    | LI_CCAP_STEAM_HAPTIC
                    | LI_CCAP_SC26_BUTTONS
                    | LI_CCAP_STEAM_SETTINGS
                    | LI_CCAP_STEAM_ATTRIBUTES
    );

    public static final short FULL_CAPABILITIES = (short) (
            MoonBridge.LI_CCAP_ANALOG_TRIGGERS
                    | MoonBridge.LI_CCAP_RUMBLE
                    | MoonBridge.LI_CCAP_TOUCHPAD
                    | MoonBridge.LI_CCAP_DUAL_TOUCHPAD
                    | MoonBridge.LI_CCAP_ACCEL
                    | MoonBridge.LI_CCAP_GYRO
                    | MoonBridge.LI_CCAP_BATTERY_STATE
                    | SC26_ONLY_CAPABILITIES
    );

    public static final int SUPPORTED_BUTTONS =
            ControllerPacket.A_FLAG | ControllerPacket.B_FLAG
                    | ControllerPacket.X_FLAG | ControllerPacket.Y_FLAG
                    | ControllerPacket.UP_FLAG | ControllerPacket.DOWN_FLAG
                    | ControllerPacket.LEFT_FLAG | ControllerPacket.RIGHT_FLAG
                    | ControllerPacket.PLAY_FLAG | ControllerPacket.BACK_FLAG
                    | ControllerPacket.LS_CLK_FLAG | ControllerPacket.RS_CLK_FLAG
                    | ControllerPacket.LB_FLAG | ControllerPacket.RB_FLAG
                    | ControllerPacket.SPECIAL_BUTTON_FLAG | ControllerPacket.MISC_FLAG
                    | ControllerPacket.PADDLE1_FLAG | ControllerPacket.PADDLE2_FLAG
                    | ControllerPacket.PADDLE3_FLAG | ControllerPacket.PADDLE4_FLAG
                    | LEFT_GRIP_TOUCH_FLAG | RIGHT_GRIP_TOUCH_FLAG
                    | LEFT_STICK_TOUCH_FLAG | RIGHT_STICK_TOUCH_FLAG
                    | LEFT_PAD_CLICK_FLAG | RIGHT_PAD_CLICK_FLAG
                    | LEFT_TRIGGER_CLICK_FLAG | RIGHT_TRIGGER_CLICK_FLAG;

    private static final int HID_REQ_GET_REPORT = 0x01;
    private static final int HID_REQ_SET_REPORT = 0x09;
    private static final int HID_RT_OUTPUT = 0x0200;
    private static final int HID_RT_FEATURE = 0x0300;
    private static final int USB_REQ_TYPE_CLASS_IF_OUT = 0x21;
    private static final int USB_REQ_TYPE_CLASS_IF_IN = 0xA1;
    private static final int USB_TIMEOUT_MS = 1000;
    private static final int READ_TIMEOUT_MS = 1000;
    private static final long STOP_JOIN_TIMEOUT_MS = READ_TIMEOUT_MS + 500L;
    private static final long FAST_FAIL_THRESHOLD_MS = 500L;
    private static final int MAX_OUTPUT_QUEUE = 32;
    private static final int HAPTIC_POOL_SIZE = 16;

    private static final class HapticSlot {
        final byte[] data = new byte[FEATURE_REPORT_SIZE];
        int len;
    }

    static final float ACCEL_SCALE = 9.807f / 16384.0f;
    static final float GYRO_SCALE = 1000.0f / 16384.0f;

    private final UsbDevice device;
    private final UsbDeviceConnection connection;
    private final Object stateLock = new Object();
    private final Object usbWriteLock = new Object();
    private final Object outputLock = new Object();
    private final ArrayDeque<Runnable> outputQueue = new ArrayDeque<>();
    private final ArrayDeque<HapticSlot> hapticQueue = new ArrayDeque<>(HAPTIC_POOL_SIZE);
    private final ArrayDeque<HapticSlot> freeHapticSlots = new ArrayDeque<>(HAPTIC_POOL_SIZE);
    private final AtomicBoolean stopQueued = new AtomicBoolean(false);
    private final java.util.concurrent.CountDownLatch closeLatch = new java.util.concurrent.CountDownLatch(1);

    private UsbInterface hidInterface;
    private UsbEndpoint inEndpoint;
    private UsbEndpoint outEndpoint;
    private Thread inputThread;
    private Thread outputThread;
    private volatile boolean stopped;
    private volatile boolean linked;
    private boolean started;
    private boolean closed;
    private boolean added;
    private boolean readLoopActive;
    private boolean closeOnReadExit;
    private boolean restoreLizardOnClose;
    private short rumbleLow;
    private short rumbleHigh;
    private boolean rumblePending;
    long rumbleRefreshMs = RUMBLE_REFRESH_MS;
    long stopJoinTimeoutMs = STOP_JOIN_TIMEOUT_MS;

    public SteamController2026Driver(UsbDevice device, UsbDeviceConnection connection,
                                     int deviceId, UsbDriverListener listener) {
        super(deviceId, listener, device.getVendorId(), device.getProductId(),
                device.getDeviceName(), FULL_CAPABILITIES);
        this.device = device;
        this.connection = connection;
        this.linked = !isPuckDevice(device.getVendorId(), device.getProductId());
        for (int i = 0; i < HAPTIC_POOL_SIZE; i++) {
            freeHapticSlots.add(new HapticSlot());
        }
    }

    public int getUsbDeviceId() {
        return device.getDeviceId();
    }

    public static boolean isPuckDevice(int vendorId, int productId) {
        return vendorId == VALVE_VENDOR_ID && productId == PRODUCT_ID_PUCK;
    }

    public boolean isPuck() {
        return isPuckDevice(getVendorId(), getProductId());
    }

    public boolean isLinked() {
        return linked;
    }

    /** True while an open wireless puck receiver remains active even if no controller is linked. */
    boolean isPuckStillOpen() {
        return isPuck() && !stopped;
    }

    public static boolean isSc26Device(int vendorId, int productId) {
        return vendorId == VALVE_VENDOR_ID
                && (productId == PRODUCT_ID_USB
                || productId == PRODUCT_ID_BLE
                || productId == PRODUCT_ID_PUCK);
    }

    /** Returns whether {@code controller} is a direct SC26 driver (USB/Puck or Bluetooth LE). */
    public static boolean isSc26Controller(AbstractController controller) {
        return controller instanceof AbstractSteamController2026Driver;
    }

    public static byte transportForProductId(int productId) {
        if (productId == PRODUCT_ID_BLE) return LI_SCATTR_TRANSPORT_BLE;
        if (productId == PRODUCT_ID_PUCK) return LI_SCATTR_TRANSPORT_PUCK;
        return LI_SCATTR_TRANSPORT_USB;
    }

    /** Returns whether {@code settingId} is owned by a BLE link and filtered from host {@code 0x5505} writes. */
    public static boolean isHostSettingReserved(int settingId) {
        for (int reserved : HOST_SETTINGS_RESERVED) {
            if (reserved == settingId) {
                return true;
            }
        }
        return false;
    }

    /** Filters {@link #HOST_SETTINGS_RESERVED} triples out of a host {@code 0x5505} payload. */
    public static byte[] filterBleSettingsTriples(byte[] triples) {
        if (triples == null || triples.length < 3) {
            return new byte[0];
        }
        int count = triples.length / 3;
        byte[] out = new byte[count * 3];
        int kept = 0;
        for (int i = 0; i < count; i++) {
            int id = triples[3 * i] & 0xFF;
            if (isHostSettingReserved(id)) {
                continue;
            }
            out[3 * kept] = triples[3 * i];
            out[3 * kept + 1] = triples[3 * i + 1];
            out[3 * kept + 2] = triples[3 * i + 2];
            kept++;
        }
        if (kept == count) {
            return out;
        }
        byte[] trimmed = new byte[kept * 3];
        System.arraycopy(out, 0, trimmed, 0, trimmed.length);
        return trimmed;
    }

    public static boolean canClaimDevice(UsbDevice device) {
        return device != null
                && isSc26Device(device.getVendorId(), device.getProductId())
                && findHidInterface(device) != null;
    }

    static UsbInterface findHidInterface(UsbDevice device) {
        UsbInterface fallback = null;
        for (int i = 0; i < device.getInterfaceCount(); i++) {
            UsbInterface iface = device.getInterface(i);
            if (iface.getInterfaceClass() != UsbConstants.USB_CLASS_HID) {
                continue;
            }
            boolean hasIn = false;
            for (int e = 0; e < iface.getEndpointCount(); e++) {
                UsbEndpoint ep = iface.getEndpoint(e);
                if (ep.getType() == UsbConstants.USB_ENDPOINT_XFER_INT
                        && ep.getDirection() == UsbConstants.USB_DIR_IN) {
                    hasIn = true;
                    break;
                }
            }
            if (!hasIn) {
                continue;
            }
            // Prefer non-boot vendor HID collection over boot mouse/keyboard interfaces.
            boolean isBootHid = iface.getInterfaceSubclass() == 1
                    && (iface.getInterfaceProtocol() == 1 || iface.getInterfaceProtocol() == 2);
            if (!isBootHid) {
                return iface;
            }
            if (fallback == null) {
                fallback = iface;
            }
        }
        return fallback;
    }

    /**
     * Enforces {@code 0x0040_0000} isolation between Switch 2 Pro's C button and SC26's left
     * grip touch ({@link #LEFT_GRIP_TOUCH_FLAG}).
     */
    public static int filterButtonFlags(byte controllerType, short capabilities, int buttons,
                                        boolean hostSupportsControllerIdentity) {
        if (controllerType == MoonBridge.LI_CTYPE_STEAM
                || (capabilities & LI_CCAP_GRIP_SENSE) != 0) {
            return buttons;
        }
        if (controllerType == MoonBridge.LI_CTYPE_NINTENDO && hostSupportsControllerIdentity) {
            return buttons;
        }
        return buttons & ~SWITCH2_C_BUTTON_FLAG;
    }

    /**
     * Enforces {@code 0x4000} capability scoping: {@link #LI_CCAP_STEAM_ATTRIBUTES} on
     * {@link MoonBridge#LI_CTYPE_STEAM} vs PlayStation speaker on {@link MoonBridge#LI_CTYPE_PS}.
     */
    public static short scopeCapabilities(byte controllerType, short capabilities) {
        if (controllerType == MoonBridge.LI_CTYPE_STEAM) {
            return capabilities;
        }
        if (controllerType == MoonBridge.LI_CTYPE_PS) {
            return (short) (capabilities & ~(LI_CCAP_STEAM_HAPTIC | LI_CCAP_STEAM_SETTINGS));
        }
        return (short) (capabilities & ~(LI_CCAP_STEAM_ATTRIBUTES | LI_CCAP_STEAM_HAPTIC | LI_CCAP_STEAM_SETTINGS));
    }

    /**
     * Scopes capabilities originating from a {@link SteamController2026Driver} to the effective
     * arrival type (e.g. when pinned to PlayStation/Xbox/Nintendo in {@code ControllerButtonMap}),
     * stripping Steam's {@code 0x4000} and other SC26-only flags so {@code 0x4000} never
     * masquerades as PlayStation speaker and {@code 0x0040_0000} stays isolated.
     */
    public static short scopeDriverCapabilities(byte controllerType, short capabilities) {
        if (controllerType == MoonBridge.LI_CTYPE_STEAM) {
            return capabilities;
        }
        return (short) (capabilities & ~SC26_ONLY_CAPABILITIES);
    }

    static boolean hasValidAttributes(byte[] packet) {
        return packet != null
                && packet.length == STEAM_ATTRIBUTES_BYTES
                && (packet[10] & 0xFF) != 0;
    }

    /** Maps raw SC26 HID input report button bits into Moonlight 32-bit button flags. */
    public static int decodeButtons(int raw) {
        int out = 0;
        if ((raw & SC26_BTN_A) != 0) out |= ControllerPacket.A_FLAG;
        if ((raw & SC26_BTN_B) != 0) out |= ControllerPacket.B_FLAG;
        if ((raw & SC26_BTN_X) != 0) out |= ControllerPacket.X_FLAG;
        if ((raw & SC26_BTN_Y) != 0) out |= ControllerPacket.Y_FLAG;
        if ((raw & SC26_BTN_DPAD_UP) != 0) out |= ControllerPacket.UP_FLAG;
        if ((raw & SC26_BTN_DPAD_DOWN) != 0) out |= ControllerPacket.DOWN_FLAG;
        if ((raw & SC26_BTN_DPAD_LEFT) != 0) out |= ControllerPacket.LEFT_FLAG;
        if ((raw & SC26_BTN_DPAD_RIGHT) != 0) out |= ControllerPacket.RIGHT_FLAG;
        if ((raw & SC26_BTN_VIEW) != 0) out |= ControllerPacket.PLAY_FLAG;
        if ((raw & SC26_BTN_MENU) != 0) out |= ControllerPacket.BACK_FLAG;
        if ((raw & SC26_BTN_L3) != 0) out |= ControllerPacket.LS_CLK_FLAG;
        if ((raw & SC26_BTN_R3) != 0) out |= ControllerPacket.RS_CLK_FLAG;
        if ((raw & SC26_BTN_L) != 0) out |= ControllerPacket.LB_FLAG;
        if ((raw & SC26_BTN_R) != 0) out |= ControllerPacket.RB_FLAG;
        if ((raw & SC26_BTN_STEAM) != 0) out |= ControllerPacket.SPECIAL_BUTTON_FLAG;
        if ((raw & SC26_BTN_QAM) != 0) out |= ControllerPacket.MISC_FLAG;
        if ((raw & SC26_BTN_R4) != 0) out |= ControllerPacket.PADDLE1_FLAG;
        if ((raw & SC26_BTN_L4) != 0) out |= ControllerPacket.PADDLE2_FLAG;
        if ((raw & SC26_BTN_R5) != 0) out |= ControllerPacket.PADDLE3_FLAG;
        if ((raw & SC26_BTN_L5) != 0) out |= ControllerPacket.PADDLE4_FLAG;
        if ((raw & SC26_BTN_LEFT_GRIP_TOUCH) != 0) out |= LEFT_GRIP_TOUCH_FLAG;
        if ((raw & SC26_BTN_RIGHT_GRIP_TOUCH) != 0) out |= RIGHT_GRIP_TOUCH_FLAG;
        if ((raw & SC26_BTN_LEFT_STICK_TOUCH) != 0) out |= LEFT_STICK_TOUCH_FLAG;
        if ((raw & SC26_BTN_RIGHT_STICK_TOUCH) != 0) out |= RIGHT_STICK_TOUCH_FLAG;
        if ((raw & SC26_BTN_LEFT_PAD_CLICK) != 0) out |= LEFT_PAD_CLICK_FLAG;
        if ((raw & SC26_BTN_RIGHT_PAD_CLICK) != 0) out |= RIGHT_PAD_CLICK_FLAG;
        if ((raw & SC26_BTN_LEFT_TRIGGER_CLICK) != 0) out |= LEFT_TRIGGER_CLICK_FLAG;
        if ((raw & SC26_BTN_RIGHT_TRIGGER_CLICK) != 0) out |= RIGHT_TRIGGER_CLICK_FLAG;
        return out;
    }

    /** Expected HID output report byte length for an SC26 haptic report ID ({@code 0x80..=0x85}), or 0 if invalid. */
    public static int hapticReportSize(byte reportId) {
        switch (reportId & 0xFF) {
            case 0x80:
            case 0x83:
                return 10;
            case 0x81:
                return 8;
            case 0x82:
            case 0x85:
                return 4;
            case 0x84:
                return 9;
            default:
                return 0;
        }
    }

    /** Encodes standard Moonlight dual-motor rumble into SC26's 10-byte {@code 0x80} output report. */
    public static byte[] buildRumbleReport(short lowFreqMotor, short highFreqMotor) {
        int low = lowFreqMotor & 0xFFFF;
        int high = highFreqMotor & 0xFFFF;
        return new byte[] {
                HAPTIC_RUMBLE_ID,
                0,
                (byte) 0xFF,
                (byte) 0xFF,
                (byte) (low & 0xFF),
                (byte) ((low >> 8) & 0xFF),
                0,
                (byte) (high & 0xFF),
                (byte) ((high >> 8) & 0xFF),
                0
        };
    }

    /** Encodes a host {@code 0x5505} settings message into a 64-byte SC26 HID feature report ({@code 0x01}). */
    public static byte[] encodeSettingsFeatureReport(byte command, byte[] triples) {
        byte[] report = new byte[FEATURE_REPORT_SIZE];
        report[0] = FEATURES_REPORT_ID;
        report[1] = command;
        int len = triples == null ? 0 : triples.length;
        if (command == CMD_SET_SETTINGS_VALUES) {
            if (len % 3 != 0 || len > 27) {
                return null;
            }
            report[2] = (byte) len;
            if (len > 0) {
                System.arraycopy(triples, 0, report, 3, len);
            }
            return report;
        }
        if (command == CMD_LOAD_DEFAULT_SETTINGS && len == 0) {
            report[2] = 0;
            return report;
        }
        return null;
    }

    /** Builds a 64-byte SC26 HID feature request report ({@code 0x01}). */
    public static byte[] buildFeatureRequest(byte command, byte... payload) {
        byte[] out = new byte[FEATURE_REPORT_SIZE];
        out[0] = FEATURES_REPORT_ID;
        out[1] = command;
        int len = payload == null ? 0 : Math.min(payload.length, FEATURE_REPORT_SIZE - 3);
        out[2] = (byte) len;
        if (len > 0) {
            System.arraycopy(payload, 0, out, 3, len);
        }
        return out;
    }

    /**
     * Builds the 64-byte {@code 0x87} feature report that re-enables lizard mode, clears IMU
     * streaming, and re-enables the firmware Steam watchdog when releasing the controller.
     */
    static byte[] buildRestoreLizardSettingsReport() {
        return buildFeatureRequest(
                CMD_SET_SETTINGS_VALUES,
                SETTING_LIZARD_MODE, (byte) 1, (byte) 0,
                SETTING_IMU_MODE, (byte) 0, (byte) 0,
                SETTING_STEAM_WATCHDOG_ENABLE, (byte) 1, (byte) 0);
    }

    /** Builds a 64-byte SC26 HID {@code 0xAE} string attribute request padded to {@code 0x15} payload bytes. */
    public static byte[] buildStringAttributeRequest(byte tag) {
        byte[] payload = new byte[STRING_ATTRIBUTE_REQUEST_LENGTH];
        payload[0] = tag;
        return buildFeatureRequest(CMD_GET_STRING_ATTRIBUTE, payload);
    }

    /** Assembles an 84-byte {@code 0x5500_0008} ({@code SteamAttributes}) packet from feature replies. */
    public static byte[] buildAttributesPacket(byte controllerNumber, byte transport,
                                               byte[] attrReply, byte[] devInfoReply,
                                               byte[] unitSerialReply, byte[] boardSerialReply) {
        int validMask = 0;
        int fwBuildTime = 0;
        int bootBuildTime = 0;
        int boardRevision = 0;
        int capWord = 0;
        byte[] buildId = new byte[16];
        byte[] unitSerial = new byte[16];
        byte[] boardSerial = new byte[16];

        if (attrReply != null && attrReply.length >= 3
                && attrReply[0] == FEATURES_REPORT_ID && attrReply[1] == CMD_GET_ATTRIBUTES_VALUES) {
            int len = Math.min(attrReply[2] & 0xFF, attrReply.length - 3);
            for (int off = 0; off + 5 <= len; off += 5) {
                byte tag = attrReply[3 + off];
                int val = readLeInt(attrReply, 4 + off);
                if (tag == ATTR_FIRMWARE_BUILD_TIME) {
                    fwBuildTime = val;
                    validMask |= LI_SCATTR_FIRMWARE_BUILD_TIME;
                } else if (tag == ATTR_BOOTLOADER_BUILD_TIME) {
                    bootBuildTime = val;
                    validMask |= LI_SCATTR_BOOTLOADER_BUILD_TIME;
                } else if (tag == ATTR_BOARD_REVISION) {
                    boardRevision = val;
                    validMask |= LI_SCATTR_BOARD_REVISION;
                } else if (tag == ATTR_CAPABILITIES) {
                    capWord = val;
                    validMask |= LI_SCATTR_CAPABILITIES;
                }
            }
        }

        if (devInfoReply != null && devInfoReply.length >= 44
                && devInfoReply[0] == FEATURES_REPORT_ID
                && devInfoReply[1] == CMD_GET_DEVICE_INFO
                && devInfoReply[3] == 0) {
            int fw = readLeInt(devInfoReply, 4);
            if (fw != 0) {
                fwBuildTime = fw;
                validMask |= LI_SCATTR_FIRMWARE_BUILD_TIME;
            }
            int rev = readLeInt(devInfoReply, 8);
            if (rev != 0) {
                boardRevision = rev;
                validMask |= LI_SCATTR_BOARD_REVISION;
            }
            if (copyPrintableAscii(buildId, devInfoReply, 12, 16)) {
                validMask |= LI_SCATTR_BUILD_ID;
            }
            if (copyPrintableAscii(unitSerial, devInfoReply, 28, 16)) {
                validMask |= LI_SCATTR_SERIALS;
            }
        }

        if (applyStringReply(unitSerialReply, STRING_ATTR_UNIT_SERIAL, unitSerial)) {
            validMask |= LI_SCATTR_SERIALS;
        }
        if (applyStringReply(boardSerialReply, STRING_ATTR_BOARD_SERIAL, boardSerial)) {
            validMask |= LI_SCATTR_SERIALS;
        }

        ByteBuffer buf = ByteBuffer.allocate(STEAM_ATTRIBUTES_BYTES);
        buf.order(ByteOrder.BIG_ENDIAN).putInt(STEAM_ATTRIBUTES_BYTES - 4);
        buf.order(ByteOrder.LITTLE_ENDIAN);
        buf.putInt(STEAM_ATTRIBUTES_MAGIC);
        buf.put(controllerNumber);
        buf.put(transport);
        buf.put((byte) validMask);
        buf.put((byte) 0);
        buf.putInt(fwBuildTime);
        buf.putInt(bootBuildTime);
        buf.putInt(boardRevision);
        buf.putInt(capWord);
        buf.putInt(0); // radio_firmware_build_time
        buf.putInt(0); // dongle_firmware_build_time
        buf.put(buildId);
        buf.put(unitSerial);
        buf.put(boardSerial);
        return buf.array();
    }

    private static boolean applyStringReply(byte[] reply, byte expectedTag, byte[] dst) {
        if (reply == null || reply.length < 5
                || reply[0] != FEATURES_REPORT_ID
                || reply[1] != CMD_GET_STRING_ATTRIBUTE
                || reply[3] != expectedTag) {
            return false;
        }
        int len = Math.min(reply[2] & 0xFF, reply.length - 3);
        return len >= 2 && copyPrintableAscii(dst, reply, 4, len - 1);
    }

    private static boolean copyPrintableAscii(byte[] dst, byte[] src, int offset, int maxLen) {
        byte[] tmp = new byte[dst.length];
        int n = 0;
        int limit = Math.min(Math.min(15, dst.length - 1), Math.min(maxLen, src.length - offset));
        for (int i = 0; i < limit; i++) {
            int b = src[offset + i] & 0xFF;
            if (b == 0) break;
            if (b < 0x20 || b > 0x7E) {
                return false;
            }
            tmp[n++] = (byte) b;
        }
        if (n == 0) {
            return false;
        }
        System.arraycopy(tmp, 0, dst, 0, dst.length);
        return true;
    }

    /**
     * Assembles an 84-byte {@code 0x5500_0008} attributes packet for Bluetooth LE from ID-less
     * GATT feature replies ({@code [cmd][len][payload...]}).
     */
    public static byte[] buildAttributesPacketFromBleReplies(byte controllerNumber,
                                                             byte[] attrReply, byte[] devInfoReply,
                                                             byte[] unitSerialReply, byte[] boardSerialReply) {
        return buildAttributesPacket(
                controllerNumber,
                LI_SCATTR_TRANSPORT_BLE,
                prefixFeatureReportId(attrReply),
                prefixFeatureReportId(devInfoReply),
                prefixFeatureReportId(unitSerialReply),
                prefixFeatureReportId(boardSerialReply));
    }

    private static byte[] prefixFeatureReportId(byte[] bleReply) {
        if (bleReply == null || bleReply.length < 2) {
            return null;
        }
        byte[] prefixed = new byte[bleReply.length + 1];
        prefixed[0] = FEATURES_REPORT_ID;
        System.arraycopy(bleReply, 0, prefixed, 1, bleReply.length);
        return prefixed;
    }

    static byte decodeBatteryState(int chargeState) {
        switch (chargeState) {
            case 1: return MoonBridge.LI_BATTERY_STATE_DISCHARGING;
            case 2: return MoonBridge.LI_BATTERY_STATE_CHARGING;
            case 3: return MoonBridge.LI_BATTERY_STATE_NOT_CHARGING;
            case 4: return MoonBridge.LI_BATTERY_STATE_FULL;
            default: return MoonBridge.LI_BATTERY_STATE_UNKNOWN;
        }
    }

    static int readLeInt(byte[] b, int off) {
        return (b[off] & 0xFF)
                | ((b[off + 1] & 0xFF) << 8)
                | ((b[off + 2] & 0xFF) << 16)
                | ((b[off + 3] & 0xFF) << 24);
    }

    static short readLeShort(byte[] b, int off) {
        return (short) ((b[off] & 0xFF) | ((b[off + 1] & 0xFF) << 8));
    }

    static int readLeU16(byte[] b, int off) {
        return (b[off] & 0xFF) | ((b[off + 1] & 0xFF) << 8);
    }

    static float clampUnit(float v) {
        return v < 0.0f ? 0.0f : (Math.min(v, 1.0f));
    }

    static float stickToFloat(short raw) {
        return raw < 0 ? raw / 32768.0f : raw / 32767.0f;
    }

    static float triggerToFloat(short raw) {
        return raw <= 0 ? 0.0f : clampUnit(raw / 32767.0f);
    }

    @Override
    public boolean start() {
        UsbInterface claimed;
        UsbEndpoint foundIn = null;
        UsbEndpoint foundOut = null;
        synchronized (stateLock) {
            if (stopped || started) {
                return false;
            }
            claimed = findHidInterface(device);
            if (claimed == null) {
                LimeLog.warning("SteamController2026: no usable HID interface on " + device.getDeviceName());
                return false;
            }
            if (!connection.claimInterface(claimed, true)) {
                LimeLog.warning("SteamController2026: failed to claim HID interface on " + device.getDeviceName());
                return false;
            }
            registerPendingRelease(device.getDeviceName(), closeLatch);
            for (int i = 0; i < claimed.getEndpointCount(); i++) {
                UsbEndpoint ep = claimed.getEndpoint(i);
                if (ep.getType() != UsbConstants.USB_ENDPOINT_XFER_INT) {
                    continue;
                }
                if (ep.getDirection() == UsbConstants.USB_DIR_IN && foundIn == null) {
                    foundIn = ep;
                } else if (ep.getDirection() == UsbConstants.USB_DIR_OUT && foundOut == null) {
                    foundOut = ep;
                }
            }
            if (foundIn == null) {
                connection.releaseInterface(claimed);
                closeLatch.countDown();
                clearPendingRelease(device.getDeviceName(), closeLatch);
                LimeLog.warning("SteamController2026: missing interrupt IN endpoint");
                return false;
            }
            synchronized (usbWriteLock) {
                hidInterface = claimed;
                inEndpoint = foundIn;
                outEndpoint = foundOut;
            }
        }

        boolean puck = isPuck();
        if (!puck) {
            // Disable lizard mode and capture firmware attributes on the USB worker before arrival.
            sendFeatureReport(buildFeatureRequest(CMD_CLEAR_DIGITAL_MAPPINGS));
            sendFeatureReport(buildFeatureRequest(CMD_SET_SETTINGS_VALUES, SETTING_LIZARD_MODE, (byte) 0, (byte) 0));
            byte[] probed = queryAttributes((byte) 0);
            if (hasValidAttributes(probed)) {
                cachedAttributes = probed;
            }
        }

        boolean abortStart = false;
        synchronized (stateLock) {
            if (stopped) {
                abortStart = true;
            } else {
                started = true;
                linked = !puck;
                added = !puck;
                restoreLizardOnClose = !puck;
                readLoopActive = true;
                outputThread = new Thread(this::outputLoop, "SC26-OUT-" + getControllerId());
                inputThread = new Thread(this::readLoop, "SC26-HID-" + getControllerId());
                outputThread.start();
                inputThread.start();
                if (!puck) {
                    notifyDeviceAdded();
                }
            }
        }
        if (abortStart) {
            if (!puck) {
                restoreLizardMode();
            }
            closeUsbConnection();
            return false;
        }
        return true;
    }

    @Override
    public void stop() {
        stopped = true;
        if (!stopQueued.compareAndSet(false, true)) {
            return;
        }
        Thread reader;
        Thread writer;
        boolean wasAdded;
        boolean shouldRestore;
        synchronized (stateLock) {
            reader = inputThread;
            writer = outputThread;
            inputThread = null;
            outputThread = null;
            wasAdded = added;
            added = false;
            shouldRestore = linked;
            linked = false;
            restoreLizardOnClose = shouldRestore;
        }
        boolean sendStopRumble;
        synchronized (outputLock) {
            sendStopRumble = shouldRestore && !steamHapticActive && (rumbleLow != 0 || rumbleHigh != 0);
            rumbleLow = 0;
            rumbleHigh = 0;
            rumblePending = false;
            outputQueue.clear();
            outputLock.notifyAll();
        }
        if (reader != null) {
            reader.interrupt();
        }
        if (writer != null) {
            writer.interrupt();
        }
        runOnUsbWorker(() -> {
            long joinTimeoutMs = stopJoinTimeoutMs;
            joinQuietly(writer, joinTimeoutMs);
            joinQuietly(reader, joinTimeoutMs);
            boolean closeNow;
            synchronized (stateLock) {
                if (readLoopActive) {
                    closeOnReadExit = true;
                    closeNow = false;
                } else {
                    closeNow = true;
                }
            }
            if (closeNow) {
                if (sendStopRumble) {
                    sendHapticReport(buildRumbleReport((short) 0, (short) 0), true);
                }
                if (shouldRestore) {
                    restoreLizardMode();
                }
                closeUsbConnection();
            }
            if (wasAdded) {
                notifyDeviceRemoved();
            }
        });
    }

    private static void joinQuietly(Thread t, long timeoutMs) {
        if (t == null || t == Thread.currentThread()) {
            return;
        }
        try {
            t.join(Math.max(1L, timeoutMs));
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
        }
    }

    private void closeUsbConnection() {
        try {
            synchronized (usbWriteLock) {
                if (closed) {
                    return;
                }
                closed = true;
                if (hidInterface != null) {
                    connection.releaseInterface(hidInterface);
                    hidInterface = null;
                }
                connection.close();
            }
        } finally {
            closeLatch.countDown();
            clearPendingRelease(device.getDeviceName(), closeLatch);
        }
    }

    private void enqueueOutput(Runnable task, boolean dropOldestIfFull) {
        if (stopped || !linked) {
            return;
        }
        synchronized (outputLock) {
            if (stopped || !linked) {
                return;
            }
            if (outputQueue.size() >= MAX_OUTPUT_QUEUE) {
                if (dropOldestIfFull) {
                    outputQueue.pollFirst();
                } else {
                    return;
                }
            }
            outputQueue.addLast(task);
            outputLock.notify();
        }
    }

    private void clearHapticQueueLocked() {
        while (!hapticQueue.isEmpty()) {
            HapticSlot slot = hapticQueue.pollFirst();
            if (freeHapticSlots.size() < HAPTIC_POOL_SIZE) {
                freeHapticSlots.addLast(slot);
            }
        }
    }

    private void outputLoop() {
        long lastRumbleNs = 0L;
        byte[] hapticScratch = new byte[FEATURE_REPORT_SIZE];
        while (!stopped && !Thread.currentThread().isInterrupted()) {
            Runnable next = null;
            int hapticLen = 0;
            byte[] rumbleReport = null;
            synchronized (outputLock) {
                while (!stopped && outputQueue.isEmpty() && hapticQueue.isEmpty() && !rumblePending) {
                    boolean keepRumbling = linked && !steamHapticActive && (rumbleLow != 0 || rumbleHigh != 0);
                    if (keepRumbling) {
                        long refreshNs = Math.max(1L, rumbleRefreshMs) * 1_000_000L;
                        long nowNs = System.nanoTime();
                        long elapsedNs = lastRumbleNs == 0L ? refreshNs : (nowNs - lastRumbleNs);
                        if (elapsedNs >= refreshNs) {
                            rumbleReport = buildRumbleReport(rumbleLow, rumbleHigh);
                            break;
                        }
                        long waitMs = Math.max(1L, (refreshNs - elapsedNs + 999_999L) / 1_000_000L);
                        try {
                            outputLock.wait(waitMs);
                        } catch (InterruptedException e) {
                            return;
                        }
                    } else {
                        try {
                            outputLock.wait();
                        } catch (InterruptedException e) {
                            return;
                        }
                    }
                }
                if (stopped) {
                    return;
                }
                if (!hapticQueue.isEmpty()) {
                    HapticSlot slot = hapticQueue.pollFirst();
                    hapticLen = slot.len;
                    System.arraycopy(slot.data, 0, hapticScratch, 0, hapticLen);
                    if (freeHapticSlots.size() < HAPTIC_POOL_SIZE) {
                        freeHapticSlots.addLast(slot);
                    }
                } else if (!outputQueue.isEmpty()) {
                    next = outputQueue.pollFirst();
                } else if (rumblePending) {
                    rumblePending = false;
                    if (linked && !steamHapticActive) {
                        rumbleReport = buildRumbleReport(rumbleLow, rumbleHigh);
                    }
                }
            }
            if (hapticLen > 0) {
                if (linked) {
                    sendHapticReport(hapticScratch, hapticLen, false);
                }
            } else if (next != null) {
                if (linked) {
                    next.run();
                }
            } else if (rumbleReport != null) {
                if (linked) {
                    lastRumbleNs = System.nanoTime();
                    sendHapticSync(rumbleReport);
                }
            }
        }
    }

    private byte[] queryAttributes(byte controllerNumber) {
        byte[] attrReply = queryFeatureReply(buildFeatureRequest(CMD_GET_ATTRIBUTES_VALUES), CMD_GET_ATTRIBUTES_VALUES);
        byte[] devInfoReply = queryFeatureReply(buildFeatureRequest(CMD_GET_DEVICE_INFO, (byte) 0), CMD_GET_DEVICE_INFO);
        byte[] unitReply = queryFeatureReply(buildStringAttributeRequest(STRING_ATTR_UNIT_SERIAL), CMD_GET_STRING_ATTRIBUTE);
        byte[] boardReply = queryFeatureReply(buildStringAttributeRequest(STRING_ATTR_BOARD_SERIAL), CMD_GET_STRING_ATTRIBUTE);
        byte[] pkt = buildAttributesPacket(
                controllerNumber,
                transportForProductId(getProductId()),
                attrReply,
                devInfoReply,
                unitReply,
                boardReply);
        return hasValidAttributes(pkt) ? pkt : null;
    }

    private byte[] queryFeatureReply(byte[] request, byte expectedCmd) {
        if (!sendFeatureReport(request)) {
            return null;
        }
        byte[] reply = new byte[FEATURE_REPORT_SIZE];
        for (int attempt = 0; attempt < 3 && !stopped; attempt++) {
            reply[0] = FEATURES_REPORT_ID;
            int n;
            synchronized (usbWriteLock) {
                if (stopped || closed || hidInterface == null) return null;
                n = connection.controlTransfer(
                        USB_REQ_TYPE_CLASS_IF_IN,
                        HID_REQ_GET_REPORT,
                        HID_RT_FEATURE | (FEATURES_REPORT_ID & 0xFF),
                        hidInterface.getId(),
                        reply,
                        reply.length,
                        USB_TIMEOUT_MS);
            }
            if (n >= 3 && reply[0] == FEATURES_REPORT_ID && reply[1] == expectedCmd) {
                return reply;
            }
        }
        return null;
    }

    private void restoreLizardMode() {
        // Restore default settings, default digital mappings, lizard mode, and the firmware
        // watchdog before releasing the USB interface so the controller keeps working on Android
        // UI / Samsung DeX after Nightjar exits (nightjar#261). Bail out early on a failed
        // transfer (e.g. physical unplug) so teardown never stacks multiple USB timeouts.
        if (!sendFeatureReport(buildFeatureRequest(CMD_LOAD_DEFAULT_SETTINGS), true)) {
            return;
        }
        if (!sendFeatureReport(buildFeatureRequest(CMD_SET_DEFAULT_DIGITAL_MAPPINGS), true)) {
            return;
        }
        sendFeatureReport(buildRestoreLizardSettingsReport(), true);
    }

    private boolean sendFeatureReport(byte[] report) {
        return sendFeatureReport(report, false);
    }

    private boolean sendFeatureReport(byte[] report, boolean allowWhileStopping) {
        synchronized (usbWriteLock) {
            if ((!allowWhileStopping && stopped) || closed || hidInterface == null || report == null) {
                return false;
            }
            int sent = connection.controlTransfer(
                    USB_REQ_TYPE_CLASS_IF_OUT,
                    HID_REQ_SET_REPORT,
                    HID_RT_FEATURE | (report[0] & 0xFF),
                    hidInterface.getId(),
                    report,
                    report.length,
                    USB_TIMEOUT_MS);
            return sent >= 0;
        }
    }

    private void sendHapticSync(byte[] report) {
        sendHapticReport(report, report != null ? report.length : 0, false);
    }

    private void sendHapticReport(byte[] report, boolean allowWhileStopping) {
        sendHapticReport(report, report != null ? report.length : 0, allowWhileStopping);
    }

    private void sendHapticReport(byte[] report, int reportLength, boolean allowWhileStopping) {
        synchronized (usbWriteLock) {
            if ((!allowWhileStopping && stopped) || closed || hidInterface == null || report == null || reportLength <= 0) {
                return;
            }
            if (outEndpoint != null) {
                connection.bulkTransfer(outEndpoint, report, reportLength, USB_TIMEOUT_MS);
            } else {
                connection.controlTransfer(
                        USB_REQ_TYPE_CLASS_IF_OUT,
                        HID_REQ_SET_REPORT,
                        HID_RT_OUTPUT | (report[0] & 0xFF),
                        hidInterface.getId(),
                        report,
                        reportLength,
                        USB_TIMEOUT_MS);
            }
        }
    }

    @Override
    public void steamHaptic(byte[] report) {
        if (stopped || !linked || report == null || report.length == 0) {
            return;
        }
        int expected = hapticReportSize(report[0]);
        if (expected == 0 || report.length != expected || report.length > FEATURE_REPORT_SIZE) {
            return;
        }
        synchronized (outputLock) {
            if (stopped || !linked) {
                return;
            }
            steamHapticActive = true;
            rumbleLow = 0;
            rumbleHigh = 0;
            rumblePending = false;
            HapticSlot slot;
            if (hapticQueue.size() >= MAX_OUTPUT_QUEUE) {
                slot = hapticQueue.pollFirst();
            } else {
                slot = freeHapticSlots.pollFirst();
                if (slot == null) {
                    slot = new HapticSlot();
                }
            }
            System.arraycopy(report, 0, slot.data, 0, report.length);
            slot.len = report.length;
            hapticQueue.addLast(slot);
            outputLock.notify();
        }
    }

    @Override
    public void steamSettings(byte command, byte[] triples) {
        if (stopped || !linked) {
            return;
        }
        byte[] feature = encodeSettingsFeatureReport(command, triples);
        if (feature != null) {
            enqueueOutput(() -> sendFeatureReport(feature), false);
        }
    }

    @Override
    public void setMotionEventState(byte motionType, short reportRateHz) {
        if (stopped || !linked) {
            return;
        }
        byte[] imuRequest = null;
        synchronized (outputLock) {
            if (stopped || !linked) {
                return;
            }
            Boolean wantImu = updateMotionState(motionType, reportRateHz & 0xFFFF);
            if (wantImu != null) {
                int mode = wantImu ? IMU_MODE_GYRO_ACCEL : 0;
                imuRequest = buildFeatureRequest(
                        CMD_SET_SETTINGS_VALUES,
                        SETTING_IMU_MODE,
                        (byte) (mode & 0xFF),
                        (byte) ((mode >> 8) & 0xFF));
            }
        }
        if (imuRequest != null) {
            byte[] req = imuRequest;
            enqueueOutput(() -> sendFeatureReport(req), false);
        }
    }

    @Override
    public void rumble(short lowFreqMotor, short highFreqMotor) {
        if (stopped || !linked || steamHapticActive) {
            return;
        }
        synchronized (outputLock) {
            if (stopped || !linked || steamHapticActive) {
                return;
            }
            if (rumbleLow == lowFreqMotor && rumbleHigh == highFreqMotor
                    && lowFreqMotor == 0 && highFreqMotor == 0) {
                return;
            }
            rumbleLow = lowFreqMotor;
            rumbleHigh = highFreqMotor;
            rumblePending = true;
            outputLock.notify();
        }
    }

    private void readLoop() {
        try {
            UsbEndpoint in = inEndpoint;
            if (in == null) {
                return;
            }
            int packetSize = Math.max(FEATURE_REPORT_SIZE, in.getMaxPacketSize());
            byte[] buffer = new byte[packetSize];
            while (!stopped && !Thread.currentThread().isInterrupted()) {
                long before = SystemClock.uptimeMillis();
                int len = connection.bulkTransfer(in, buffer, buffer.length, READ_TIMEOUT_MS);
                if (len <= 0) {
                    // A fast failure indicates USB disconnect/error; an expired read can be retried.
                    if (SystemClock.uptimeMillis() - before < FAST_FAIL_THRESHOLD_MS) {
                        break;
                    }
                    continue;
                }
                handleReport(buffer, len);
            }
        } finally {
            boolean shouldClose;
            boolean shouldRestore;
            synchronized (stateLock) {
                readLoopActive = false;
                shouldClose = closeOnReadExit;
                shouldRestore = restoreLizardOnClose;
            }
            if (shouldClose) {
                if (shouldRestore) {
                    restoreLizardMode();
                }
                closeUsbConnection();
            }
            stop();
        }
    }

    private void onWirelessConnect() {
        if (!isPuck()) {
            return;
        }
        boolean shouldProbe;
        synchronized (stateLock) {
            if (stopped || linked) {
                return;
            }
            shouldProbe = started;
        }
        if (shouldProbe) {
            sendFeatureReport(buildFeatureRequest(CMD_CLEAR_DIGITAL_MAPPINGS));
            sendFeatureReport(buildFeatureRequest(CMD_SET_SETTINGS_VALUES, SETTING_LIZARD_MODE, (byte) 0, (byte) 0));
            byte[] probed = queryAttributes((byte) 0);
            if (hasValidAttributes(probed)) {
                cachedAttributes = probed;
            }
        }
        boolean notify;
        synchronized (stateLock) {
            if (stopped || linked) {
                return;
            }
            linked = true;
            added = true;
            restoreLizardOnClose = true;
            notify = true;
        }
        if (notify) {
            forgetTouches();
            resetBatteryState();
            notifyDeviceAdded();
        }
    }

    private void onWirelessDisconnect() {
        if (!isPuck()) {
            return;
        }
        boolean wasAdded;
        synchronized (stateLock) {
            if (!linked) {
                return;
            }
            linked = false;
            wasAdded = added;
            added = false;
            restoreLizardOnClose = false;
            cachedAttributes = null;
        }
        synchronized (outputLock) {
            accelIntervalNs = 0L;
            gyroIntervalNs = 0L;
            lastAccelNs = 0L;
            lastGyroNs = 0L;
            imuActive = false;
            steamHapticActive = false;
            rumbleLow = 0;
            rumbleHigh = 0;
            rumblePending = false;
            outputQueue.clear();
            clearHapticQueueLocked();
            outputLock.notify();
        }
        forgetTouches();
        resetBatteryState();
        if (wasAdded) {
            notifyDeviceRemoved();
        }
    }

    /** Decodes one raw HID input ({@code 0x42}/{@code 0x45}/{@code 0x47}), battery ({@code 0x43}), or wireless event ({@code 0x46}/{@code 0x79}) report. */
    void handleReport(byte[] report, int len) {
        handleReportAt(report, len, SystemClock.elapsedRealtimeNanos());
    }

    void handleReportAt(byte[] report, int len, long nowNs) {
        if (len <= 0) {
            return;
        }
        byte reportId = report[0];
        if ((reportId == WIRELESS_EVENT_REPORT_ID || reportId == WIRELESS_EVENT_ALT_REPORT_ID) && len >= 2) {
            byte event = report[1];
            if (event == WIRELESS_EVENT_CONNECT) {
                onWirelessConnect();
            } else if (event == WIRELESS_EVENT_DISCONNECT) {
                onWirelessDisconnect();
            }
            return;
        }
        boolean isWiredInput = reportId == INPUT_REPORT_ID && len >= INPUT_REPORT_SIZE;
        boolean isWirelessInput = (reportId == INPUT_REPORT_WIRELESS_ID || reportId == INPUT_REPORT_TIMESTAMPED_ID)
                && len >= INPUT_REPORT_WIRELESS_SIZE;
        if (isWiredInput || isWirelessInput) {
            if (isPuck() && !linked) {
                onWirelessConnect();
            }
            if (linked) {
                handleInputPayload(report, 1, reportId == INPUT_REPORT_TIMESTAMPED_ID, nowNs);
            }
        } else if (len >= BATTERY_REPORT_SIZE && reportId == BATTERY_REPORT_ID) {
            if (linked) {
                handleBatteryPayload(report, 1);
            }
        }
    }
}
