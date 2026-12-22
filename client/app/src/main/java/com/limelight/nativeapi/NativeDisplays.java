/**
 * Live mid-stream monitor switcher response types ({@code session.displays} and
 * {@code session.displays.switch}) gated strictly on {@link HostCapabilities.Feature#MONITOR_SWITCH}.
 */
package com.limelight.nativeapi;

import android.content.Context;

import com.limelight.LimeLog;
import com.limelight.R;
import com.limelight.nvstream.http.ComputerDetails;
import com.limelight.nvstream.http.HostCapabilities;
import com.limelight.nvstream.jni.Json;

import org.json.JSONException;

import java.util.ArrayList;
import java.util.Collections;
import java.util.List;
import java.util.Objects;

/** Typed representation of {@code GET /session/displays} and {@code POST /session/displays/switch}. */
public final class NativeDisplays {
    private NativeDisplays() { }

    /** One active host monitor selectable for mid-stream display switching. */
    public static final class DisplayInfo {
        public final int index;
        public final String name;
        public final String friendlyName;
        public final int width;
        public final int height;
        public final int x;
        public final int y;
        public final boolean primary;
        public final boolean current;

        public DisplayInfo(int index, String name, String friendlyName, int width, int height,
                           int x, int y, boolean primary, boolean current) {
            this.index = index;
            this.name = name == null ? "" : name;
            this.friendlyName = friendlyName == null ? "" : friendlyName;
            this.width = Math.max(0, width);
            this.height = Math.max(0, height);
            this.x = x;
            this.y = y;
            this.primary = primary;
            this.current = current;
        }

        public static DisplayInfo parse(Json.Obj obj, int fallbackIndex) {
            return new DisplayInfo(
                    obj.optInt("index", fallbackIndex),
                    obj.optString("name", ""),
                    obj.optString("friendly_name", ""),
                    obj.optInt("width", 0),
                    obj.optInt("height", 0),
                    obj.optInt("x", 0),
                    obj.optInt("y", 0),
                    obj.optBoolean("primary", false),
                    obj.optBoolean("current", false));
        }

        /** Concise label such as {@code "Display 1 · 2560 × 1440"} or {@code "Display 1"}. */
        public String shortLabel(Context context) {
            if (width > 0 && height > 0) {
                return context.getString(R.string.stream_switch_display_item_res, index, width, height);
            }
            return context.getString(R.string.stream_switch_display_item, index);
        }

        /** Picker row label appending Primary / Active tags when applicable. */
        public String pickerLabel(Context context) {
            String base = shortLabel(context);
            if (!primary && !current) return base;
            StringBuilder sb = new StringBuilder(base).append(" (");
            if (primary) sb.append(context.getString(R.string.stream_switch_display_primary));
            if (primary && current) sb.append(" · ");
            if (current) sb.append(context.getString(R.string.stream_switch_display_active));
            return sb.append(')').toString();
        }

        @Override
        public boolean equals(Object other) {
            if (this == other) return true;
            if (!(other instanceof DisplayInfo)) return false;
            DisplayInfo that = (DisplayInfo) other;
            return index == that.index
                    && width == that.width
                    && height == that.height
                    && x == that.x
                    && y == that.y
                    && primary == that.primary
                    && current == that.current
                    && Objects.equals(name, that.name)
                    && Objects.equals(friendlyName, that.friendlyName);
        }

        @Override
        public int hashCode() {
            return Objects.hash(index, name, friendlyName, width, height, x, y, primary, current);
        }
    }

    /** Active host display list and switch eligibility for the caller's stream. */
    public static final class Response {
        public final boolean eligible;
        public final String currentDisplay;
        public final String preparedDisplay;
        public final List<DisplayInfo> displays;

        public Response(boolean eligible, String currentDisplay, String preparedDisplay, List<DisplayInfo> displays) {
            this.eligible = eligible;
            this.currentDisplay = currentDisplay;
            this.preparedDisplay = preparedDisplay;
            this.displays = Collections.unmodifiableList(new ArrayList<>(displays));
        }

        /** True only when the stream is eligible to switch and the host exposes at least 2 displays. */
        public boolean canSwitch() {
            return eligible && displays.size() >= 2;
        }

        /** Returns the currently captured display info, or {@code null} when unknown. */
        public DisplayInfo current() {
            for (DisplayInfo display : displays) {
                if (display.current) return display;
            }
            if (currentDisplay != null) {
                for (DisplayInfo display : displays) {
                    if (display.name.equalsIgnoreCase(currentDisplay)) return display;
                }
            }
            return null;
        }

        public static Response parse(Json.Obj json) {
            boolean canSwitch = json.optBoolean("eligible", json.optBoolean("can_switch", false));
            String current = json.isNull("current_display") ? null : json.optString("current_display", null);
            String prepared = json.isNull("prepared_display") ? null : json.optString("prepared_display", null);
            List<DisplayInfo> list = new ArrayList<>();
            Json.Arr arr = json.optArray("displays");
            if (arr != null) {
                for (int i = 0; i < arr.length(); i++) {
                    Json.Obj item = arr.optObject(i);
                    if (item == null) continue;
                    DisplayInfo info = DisplayInfo.parse(item, i + 1);
                    if (!info.name.isEmpty()) list.add(info);
                }
            }
            return new Response(canSwitch, current, prepared, list);
        }

        @Override
        public boolean equals(Object other) {
            if (this == other) return true;
            if (!(other instanceof Response)) return false;
            Response that = (Response) other;
            return eligible == that.eligible
                    && Objects.equals(currentDisplay, that.currentDisplay)
                    && Objects.equals(preparedDisplay, that.preparedDisplay)
                    && Objects.equals(displays, that.displays);
        }

        @Override
        public int hashCode() {
            return Objects.hash(eligible, currentDisplay, preparedDisplay, displays);
        }
    }

    /** Whether {@code host} offers live monitor switching via {@link HostCapabilities.Feature#MONITOR_SWITCH}. */
    public static boolean hostOffers(ComputerDetails host) {
        if (host == null || host.caps == null) return false;
        if (host.caps.has(HostCapabilities.Feature.MONITOR_SWITCH)) return true;
        String known = KnownCapabilities.of(host.uuid);
        if (known == null) return false;
        try {
            return host.caps.withNativeCapabilities(known).has(HostCapabilities.Feature.MONITOR_SWITCH);
        } catch (JSONException e) {
            LimeLog.warning("Monitor switch: unreadable native capabilities: " + e.getMessage());
            return false;
        }
    }
}
