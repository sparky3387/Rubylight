/** External-display presentation manager for virtual workstation displays. */
package com.limelight.workstation;

import android.app.Activity;
import android.app.Presentation;
import android.content.Context;
import android.graphics.Color;
import android.hardware.display.DisplayManager;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.view.Display;
import android.view.Gravity;
import android.view.Surface;
import android.view.SurfaceView;
import android.view.View;
import android.view.WindowManager;
import android.widget.FrameLayout;
import android.widget.TextView;

import androidx.annotation.NonNull;
import androidx.annotation.Nullable;

import com.limelight.R;

import java.util.ArrayList;
import java.util.Collections;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;

/**
 * Maps virtual workstation displays onto attached secondary/external displays (USB-C DP Alt Mode
 * or tablet desktop mode), mirroring {@link com.limelight.ui.StreamPresentation}. Each physical
 * external display gets one {@link WorkDisplayPresentation} whose content honours the virtual
 * display's scale percentage and portrait rotation. Display removal dismisses and forgets the
 * matching presentation safely; input stays in the main Activity.
 */
public final class WorkPresentation {
    /** Notified when a presentation's live {@link Surface} is created or destroyed. */
    public interface SurfaceListener {
        void onSurfaceAvailable(@NonNull WorkHostState.Display display, @NonNull Surface surface);

        void onSurfaceDestroyed(@NonNull WorkHostState.Display display);
    }

    private final Activity activity;
    @Nullable private final DisplayManager displayManager;
    @Nullable private final Handler handler;
    private final Map<Integer, WorkDisplayPresentation> presentations = new LinkedHashMap<>();
    private final DisplayManager.DisplayListener displayListener =
            new DisplayManager.DisplayListener() {
                @Override
                public void onDisplayAdded(int displayId) {
                    rebuild();
                }

                @Override
                public void onDisplayRemoved(int displayId) {
                    dismissForDisplay(displayId);
                    rebuild();
                }

                @Override
                public void onDisplayChanged(int displayId) {
                    if (displayId == Display.DEFAULT_DISPLAY) return;
                    rebuild();
                }
            };
    private List<WorkHostState.Display> virtualDisplays = Collections.emptyList();
    @Nullable private WorkInputRouter inputRouter;
    @Nullable private SurfaceListener surfaceListener;
    private boolean started;

    public WorkPresentation(@NonNull Activity activity) {
        this.activity = activity;
        this.displayManager = (DisplayManager) activity.getSystemService(Context.DISPLAY_SERVICE);
        Looper looper = Looper.getMainLooper();
        this.handler = looper == null ? null : new Handler(looper);
    }

    /** Registers the display listener and maps any currently attached external displays. */
    public void start() {
        if (started) return;
        started = true;
        if (displayManager != null) {
            try {
                displayManager.registerDisplayListener(displayListener, handler);
            } catch (RuntimeException ignored) {
                // A non-visual wrapper may not register display listeners.
            }
        }
        rebuild();
    }

    /** Unregisters the listener and dismisses every external presentation. */
    public void stop() {
        started = false;
        if (displayManager != null) {
            try {
                displayManager.unregisterDisplayListener(displayListener);
            } catch (RuntimeException ignored) {
            }
        }
        dismissAll();
    }

    /** Replaces the virtual workstation display list and remaps external presentations. */
    public void updateVirtualDisplays(@Nullable List<WorkHostState.Display> displays) {
        virtualDisplays = displays == null || displays.isEmpty()
                ? Collections.<WorkHostState.Display>emptyList()
                : Collections.unmodifiableList(new ArrayList<>(displays));
        if (started) rebuild();
    }

    /** Routes every external display's touch/stylus/mouse/keyboard event through one router. */
    public void setInputRouter(@Nullable WorkInputRouter router) {
        this.inputRouter = router;
        for (WorkDisplayPresentation presentation : presentations.values()) {
            presentation.setInputRouter(router);
        }
    }

    /** Notified about live decoder surfaces for each mapped external display. */
    public void setSurfaceListener(@Nullable SurfaceListener listener) {
        this.surfaceListener = listener;
        for (WorkDisplayPresentation presentation : presentations.values()) {
            presentation.setSurfaceListener(listener);
        }
    }

    /** Shows or removes the opaque black cover over every external display surface. */
    public void setBlanked(boolean blanked) {
        for (WorkDisplayPresentation presentation : presentations.values()) {
            presentation.setBlanked(blanked);
        }
    }

    /** Shows or removes the opaque black cover on the external presentation for {@code displayId}. */
    public void setBlanked(long virtualDisplayId, boolean blanked) {
        for (WorkDisplayPresentation presentation : presentations.values()) {
            if (presentation.virtualDisplay().id == virtualDisplayId) {
                presentation.setBlanked(blanked);
            }
        }
    }

    /** Updates the 64-bit incarnation tracked on any external surface matching {@code displayId}. */
    public void setSurfaceIncarnation(long virtualDisplayId, long incarnation) {
        for (WorkDisplayPresentation presentation : presentations.values()) {
            WorkHostState.Display display = presentation.virtualDisplay();
            if (display.id == virtualDisplayId) {
                presentation.surfaceHost().setSurfaceTarget(display.id, incarnation,
                        display.width, display.height);
            }
        }
    }

    public int mappedDisplayCount() {
        return presentations.size();
    }

    @NonNull
    public List<Integer> mappedPhysicalDisplayIds() {
        return new ArrayList<>(presentations.keySet());
    }

    @Nullable
    public WorkDisplayPresentation presentationFor(int physicalDisplayId) {
        return presentations.get(physicalDisplayId);
    }

    @Nullable
    public WorkHostState.Display mappedVirtualDisplay(int physicalDisplayId) {
        WorkDisplayPresentation presentation = presentations.get(physicalDisplayId);
        return presentation == null ? null : presentation.virtualDisplay();
    }

    private void rebuild() {
        if (!started || activity.isDestroyed()) return;
        List<Display> external = externalDisplays();
        Map<Integer, WorkHostState.Display> desired = new LinkedHashMap<>();
        int count = Math.min(external.size(), virtualDisplays.size());
        for (int i = 0; i < count; i++) {
            desired.put(external.get(i).getDisplayId(), virtualDisplays.get(i));
        }
        // Drop maps whose physical display vanished or whose virtual display changed.
        List<Integer> stale = new ArrayList<>();
        for (Map.Entry<Integer, WorkDisplayPresentation> entry : presentations.entrySet()) {
            WorkHostState.Display next = desired.get(entry.getKey());
            if (next == null || !sameDisplay(entry.getValue().virtualDisplay(), next)) {
                stale.add(entry.getKey());
            }
        }
        for (Integer id : stale) dismissForDisplay(id);
        for (Map.Entry<Integer, WorkHostState.Display> entry : desired.entrySet()) {
            if (presentations.containsKey(entry.getKey())) continue;
            Display physical = findDisplay(entry.getKey());
            if (physical == null) continue;
            try {
                WorkDisplayPresentation presentation = new WorkDisplayPresentation(
                        activity, physical, entry.getValue());
                presentation.setInputRouter(inputRouter);
                presentation.setSurfaceListener(surfaceListener);
                presentation.show();
                presentations.put(entry.getKey(), presentation);
            } catch (RuntimeException ignored) {
                // Some contexts cannot host a Presentation; the in-app surface remains.
            }
        }
    }

    @Nullable
    private Display findDisplay(int displayId) {
        if (displayManager == null) return null;
        for (Display display : externalDisplays()) {
            if (display.getDisplayId() == displayId) return display;
        }
        return null;
    }

    @NonNull
    private List<Display> externalDisplays() {
        List<Display> result = new ArrayList<>();
        if (displayManager == null) return result;
        try {
            Display[] displays = displayManager.getDisplays(
                    DisplayManager.DISPLAY_CATEGORY_PRESENTATION);
            for (Display display : displays) {
                if (display != null && display.getDisplayId() != Display.DEFAULT_DISPLAY) {
                    result.add(display);
                }
            }
        } catch (RuntimeException ignored) {
        }
        return result;
    }

    private void dismissForDisplay(int physicalDisplayId) {
        WorkDisplayPresentation presentation = presentations.remove(physicalDisplayId);
        if (presentation == null) return;
        try {
            presentation.dismiss();
        } catch (RuntimeException ignored) {
        }
    }

    private void dismissAll() {
        for (WorkDisplayPresentation presentation : presentations.values()) {
            try {
                presentation.dismiss();
            } catch (RuntimeException ignored) {
            }
        }
        presentations.clear();
    }

    private static boolean sameDisplay(@Nullable WorkHostState.Display a,
                                       @Nullable WorkHostState.Display b) {
        if (a == b) return true;
        if (a == null || b == null) return false;
        return a.id == b.id && a.x == b.x && a.y == b.y && a.width == b.width
                && a.height == b.height && a.scalePct == b.scalePct
                && a.orientation.equals(b.orientation) && a.primary == b.primary;
    }

    /** Scale factor applied to a virtual display's content, clamped to a usable range. */
    public static float scaleFactor(@NonNull WorkHostState.Display display) {
        return Math.max(0.25f, Math.min(4f, display.scalePct / 100f));
    }

    /** Degrees the presentation content rotates so a portrait virtual display lands upright. */
    public static int rotationDegrees(@NonNull WorkHostState.Display display) {
        if (display == null) return 0;
        switch (display.orientation) {
            case "portrait": return 90;
            case "landscape_flipped": return 180;
            case "portrait_flipped": return 270;
            case "landscape":
            default: return 0;
        }
    }

    /**
     * One external-display Presentation for a single virtual workstation display. The inner
     * content carries the scale and rotation transform; the SurfaceView is exposed so the native
     * video renderer can attach its surface without recreating the presentation.
     */
    public static final class WorkDisplayPresentation extends Presentation {
        private final WorkHostState.Display virtualDisplay;
        private final FrameLayout content;
        private final WorkSurfaceHost surfaceHost;
        private final TextView labelView;

        public WorkDisplayPresentation(@NonNull Context context, @NonNull Display display,
                                      @NonNull WorkHostState.Display virtualDisplay) {
            super(context, display);
            this.virtualDisplay = virtualDisplay;
            this.content = new FrameLayout(getContext());
            this.content.setBackgroundColor(Color.BLACK);
            this.surfaceHost = new WorkSurfaceHost(getContext());
            this.surfaceHost.setSurfaceTarget(virtualDisplay.id, virtualDisplay.width,
                    virtualDisplay.height);
            this.content.addView(surfaceHost, new FrameLayout.LayoutParams(
                    FrameLayout.LayoutParams.MATCH_PARENT,
                    FrameLayout.LayoutParams.MATCH_PARENT, Gravity.CENTER));
            this.labelView = new TextView(getContext());
            this.labelView.setTextColor(Color.WHITE);
            this.labelView.setBackgroundColor(0x66000000);
            this.labelView.setPadding(16, 8, 16, 8);
            this.labelView.setText(describe(getContext(), virtualDisplay));
            this.content.addView(labelView, new FrameLayout.LayoutParams(
                    FrameLayout.LayoutParams.WRAP_CONTENT,
                    FrameLayout.LayoutParams.WRAP_CONTENT, Gravity.BOTTOM | Gravity.START));
            float scale = scaleFactor(virtualDisplay);
            this.content.setScaleX(scale);
            this.content.setScaleY(scale);
            this.content.setRotation(rotationDegrees(virtualDisplay));
        }

        public WorkHostState.Display virtualDisplay() {
            return virtualDisplay;
        }

        public SurfaceView surfaceView() {
            return surfaceHost.surfaceView();
        }

        public WorkSurfaceHost surfaceHost() {
            return surfaceHost;
        }

        /** Binds input routing for touch, stylus, mouse, scroll and keyboard events. */
        public void setInputRouter(@Nullable WorkInputRouter router) {
            surfaceHost.setInputRouter(router);
        }

        /** Binds the surface lifecycle listener used by the video decoder. */
        public void setSurfaceListener(@Nullable SurfaceListener listener) {
            if (listener == null) {
                surfaceHost.setListener(null);
                return;
            }
            surfaceHost.setListener(new WorkSurfaceHost.Listener() {
                @Override
                public void onSurfaceAvailable(@NonNull Surface surface) {
                    listener.onSurfaceAvailable(virtualDisplay, surface);
                }

                @Override
                public void onSurfaceDestroyed() {
                    listener.onSurfaceDestroyed(virtualDisplay);
                }
            });
        }

        public void setBlanked(boolean blanked) {
            surfaceHost.setBlanked(blanked);
        }

        public boolean isBlanked() {
            return surfaceHost.isBlanked();
        }

        public View content() {
            return content;
        }

        public TextView labelView() {
            return labelView;
        }

        private static String describe(@NonNull Context context, WorkHostState.Display display) {
            return context.getString(
                    display.primary
                            ? R.string.ws_displays_work_label_primary
                            : R.string.ws_displays_work_label,
                    display.id, display.width, display.height, display.scalePct,
                    WorkSubViews.localizedOrientation(context, display.orientation));
        }

        @Override
        protected void onCreate(Bundle state) {
            super.onCreate(state);
            getWindow().addFlags(WindowManager.LayoutParams.FLAG_FULLSCREEN
                    | WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON
                    | WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE);
            getWindow().getDecorView().setSystemUiVisibility(
                    View.SYSTEM_UI_FLAG_FULLSCREEN
                            | View.SYSTEM_UI_FLAG_HIDE_NAVIGATION
                            | View.SYSTEM_UI_FLAG_IMMERSIVE_STICKY);
            setContentView(content);
        }
    }
}
