/** Optional, immutable gyro routing for one modern Look zone. */
package com.limelight.binding.input.pad;

import java.util.ArrayList;
import java.util.Collections;
import java.util.List;

final class PadGyroConfig {
    final int sensitivity;
    final boolean accelerate;
    // Empty only for an explicit Always selection. An empty hold selection means Off (null).
    final List<String> buttons;

    private PadGyroConfig(int sensitivity, boolean accelerate, List<String> buttons) {
        this.sensitivity = sensitivity;
        this.accelerate = accelerate;
        this.buttons = Collections.unmodifiableList(new ArrayList<>(buttons));
    }

    static PadGyroConfig always() {
        return new PadGyroConfig(100, false, Collections.emptyList());
    }

    PadGyroConfig tune(int percent, boolean acceleration) {
        return new PadGyroConfig(Math.max(PadTouchZone.MIN_SENSITIVITY,
                Math.min(PadTouchZone.MAX_SENSITIVITY, percent)), acceleration, buttons);
    }

    PadGyroConfig hold(List<String> ids) {
        return ids.isEmpty() ? null : new PadGyroConfig(sensitivity, accelerate, ids);
    }

    PadGyroConfig without(String id) {
        if (!buttons.contains(id)) return this;
        List<String> remaining = new ArrayList<>(buttons);
        remaining.remove(id);
        return hold(remaining);
    }

    static void select(PadLayout layout, PadTouchZone target, PadGyroConfig config) {
        for (PadTouchZone zone : layout.touchZones()) {
            zone.gyro = zone == target && zone.kind.isLook() ? config : null;
        }
    }

    /** Validate after the entire layout loads, since buttons follow zones. Never guess an owner. */
    static PadTouchZone owner(PadLayout layout) {
        PadTouchZone owner = null;
        for (PadTouchZone zone : layout.touchZones()) {
            if (zone.gyro == null) continue;
            if (owner != null || !zone.kind.isLook()) return null;
            for (String id : zone.gyro.buttons) if (layout.customButton(id) == null) return null;
            owner = zone;
        }
        return owner;
    }

    String encode() {
        StringBuilder out = new StringBuilder(buttons.isEmpty() ? "g1:a:" : "g1:h:");
        out.append(sensitivity).append(accelerate ? ":1" : ":0");
        for (String id : buttons) out.append(':').append(id);
        return out.toString();
    }

    static PadGyroConfig parse(String text) {
        if (text == null || text.length() > 16 + 33 * PadCustomButton.MAX_CUSTOM_BUTTONS) return null;
        String[] parts = text.split(":", -1);
        if (parts.length < 4 || parts.length > 4 + PadCustomButton.MAX_CUSTOM_BUTTONS
                || !"g1".equals(parts[0]) || !(parts.length == 4 ? "a" : "h").equals(parts[1])
                || !("0".equals(parts[3]) || "1".equals(parts[3]))) return null;
        int sensitivity;
        try {
            sensitivity = Integer.parseInt(parts[2]);
        } catch (NumberFormatException ignored) {
            return null;
        }
        if (sensitivity < PadTouchZone.MIN_SENSITIVITY || sensitivity > PadTouchZone.MAX_SENSITIVITY
                || !Integer.toString(sensitivity).equals(parts[2])) return null;
        List<String> ids = new ArrayList<>();
        for (int i = 4; i < parts.length; i++) {
            String id = parts[i];
            if (!id.equals(PadTouchZone.sanitizeId(id, null)) || ids.contains(id)) return null;
            ids.add(id);
        }
        return new PadGyroConfig(sensitivity, "1".equals(parts[3]), ids);
    }

    @Override public boolean equals(Object other) {
        if (!(other instanceof PadGyroConfig)) return false;
        PadGyroConfig config = (PadGyroConfig) other;
        return sensitivity == config.sensitivity && accelerate == config.accelerate && buttons.equals(config.buttons);
    }

    @Override public int hashCode() {
        return 31 * sensitivity + (accelerate ? 1 : 0) + 37 * buttons.hashCode();
    }
}
