/**
 * Pairing state machine combining separate Bluetooth Nintendo Joy-Con (L) and Joy-Con (R)
 * controllers into a single logical gamepad.
 *
 * Adapted from Moonlight V+ (https://github.com/qiin2333/moonlight-vplus, JoyConPairing.kt, GPL-3.0).
 */
package com.limelight.binding.input;

import java.util.ArrayList;
import java.util.HashMap;
import java.util.Iterator;
import java.util.List;
import java.util.Map;

/**
 * Tracks first-generation Nintendo Joy-Con (L) and Joy-Con (R) Bluetooth halves by USB/BT
 * vendor/product ID only (never guessing from Bluetooth display names) and pairs an unambiguous
 * remaining left/right pair while preserving established pairs across device changes.
 */
public final class JoyConPairing {
    public static final int NINTENDO_VENDOR_ID = 0x057e;
    public static final int JOYCON_LEFT_PRODUCT_ID = 0x2006;
    public static final int JOYCON_RIGHT_PRODUCT_ID = 0x2007;
    /** Combined Left+Right Joy-Con pair PID (matches SDL/joycond), sent to hosts when both halves share a slot. */
    public static final int JOYCON_PAIR_PRODUCT_ID = 0x2008;

    /** Physical half of a Nintendo Joy-Con pair. */
    public enum Side {
        LEFT,
        RIGHT
    }

    private final Map<Integer, Integer> partners = new HashMap<>();

    /** Returns {@link Side#LEFT} or {@link Side#RIGHT} for first-gen Nintendo Joy-Cons, or null. */
    public static Side sideFor(int vendorId, int productId) {
        if (vendorId != NINTENDO_VENDOR_ID) {
            return null;
        }
        if (productId == JOYCON_LEFT_PRODUCT_ID) {
            return Side.LEFT;
        }
        if (productId == JOYCON_RIGHT_PRODUCT_ID) {
            return Side.RIGHT;
        }
        return null;
    }

    /**
     * Product ID reported in {@code ControllerIdentity}: combined L+R pairs announce
     * {@link #JOYCON_PAIR_PRODUCT_ID} so the host keeps a full Switch Pro virtual controller,
     * while an unpaired single half keeps its individual Left/Right Joy-Con ID (#325).
     */
    public static int effectiveIdentityProductId(int vendorId, int productId, boolean paired) {
        if (paired && sideFor(vendorId, productId) != null) {
            return JOYCON_PAIR_PRODUCT_ID;
        }
        return productId;
    }

    /**
     * Reconciles active Joy-Con halves: drops pairs whose member disconnected or changed side,
     * preserves existing valid pairs, and automatically pairs a single remaining LEFT + RIGHT.
     */
    public synchronized void update(Map<Integer, Side> devices) {
        Iterator<Map.Entry<Integer, Integer>> it = partners.entrySet().iterator();
        while (it.hasNext()) {
            Map.Entry<Integer, Integer> entry = it.next();
            Integer id = entry.getKey();
            Integer peer = entry.getValue();
            Side sideA = devices.get(id);
            Side sideB = devices.get(peer);
            if (sideA == null || sideB == null || sideA == sideB) {
                it.remove();
            }
        }

        List<Integer> unpairedLeft = new ArrayList<>();
        List<Integer> unpairedRight = new ArrayList<>();
        for (Map.Entry<Integer, Side> entry : devices.entrySet()) {
            Integer id = entry.getKey();
            if (partners.containsKey(id)) {
                continue;
            }
            if (entry.getValue() == Side.LEFT) {
                unpairedLeft.add(id);
            } else if (entry.getValue() == Side.RIGHT) {
                unpairedRight.add(id);
            }
        }

        if (unpairedLeft.size() == 1 && unpairedRight.size() == 1) {
            int left = unpairedLeft.get(0);
            int right = unpairedRight.get(0);
            partners.put(left, right);
            partners.put(right, left);
        }
    }

    /** Removes {@code deviceId} and cleanly unlinks its partner, returning the former partner id or null. */
    public synchronized Integer remove(int deviceId) {
        Integer peer = partners.remove(deviceId);
        if (peer != null) {
            partners.remove(peer);
        }
        return peer;
    }

    /** Returns the paired partner device id for {@code deviceId}, or null if unpaired. */
    public synchronized Integer partner(int deviceId) {
        return partners.get(deviceId);
    }

    /** Returns true when {@code deviceId} is currently paired with the opposite Joy-Con half. */
    public synchronized boolean isPaired(int deviceId) {
        return partners.containsKey(deviceId);
    }

    /** Number of currently combined Left+Right Joy-Con pairs. */
    public synchronized int pairCount() {
        return partners.size() / 2;
    }

    /** Clears all pairing state. */
    public synchronized void clear() {
        partners.clear();
    }
}
