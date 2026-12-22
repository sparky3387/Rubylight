/** Live SurfaceView host with opaque blanking and WorkStation input routing. */
package com.limelight.workstation;

import android.content.Context;
import android.graphics.Color;
import android.graphics.Rect;
import android.view.Gravity;
import android.view.InputDevice;
import android.view.KeyEvent;
import android.view.MotionEvent;
import android.view.Surface;
import android.view.SurfaceHolder;
import android.view.SurfaceView;
import android.view.View;
import android.widget.FrameLayout;

import androidx.annotation.NonNull;
import androidx.annotation.Nullable;

/**
 * Hosts the {@link SurfaceView} that receives MediaCodec output for one Work display or
 * application window, keeps an opaque black cover over it whenever the decoder is blanked or the
 * session is detached, and routes touch, stylus, mouse, scroll and keyboard events through a
 * {@link WorkInputRouter}. No stream-time blur or translucent effect is used: the cover is a
 * plain opaque studio surface.
 */
public final class WorkSurfaceHost extends FrameLayout {
    /** Notified when the platform surface becomes available or is destroyed. */
    public interface Listener {
        void onSurfaceAvailable(@NonNull Surface surface);

        void onSurfaceDestroyed();
    }

    private final SurfaceView surfaceView;
    private final View blankCover;
    @Nullable private WorkInputRouter inputRouter;
    @Nullable private Listener listener;
    @Nullable private Runnable userInteractionListener;
    @Nullable private Surface currentSurface;
    private boolean surfaceAvailable;
    private long surfaceId;
    private long surfaceIncarnation;
    private int surfaceWidth;
    private int surfaceHeight;
    private boolean blanked = true;

    public WorkSurfaceHost(@NonNull Context context) {
        super(context);
        setClipChildren(true);
        setClipToPadding(true);
        setBackgroundColor(Color.BLACK);
        setFocusable(true);
        setFocusableInTouchMode(true);
        setSaveEnabled(false);
        setSaveFromParentEnabled(false);

        surfaceView = new SurfaceView(context);
        surfaceView.setFocusable(false);
        surfaceView.setSaveEnabled(false);
        addView(surfaceView, new LayoutParams(
                LayoutParams.MATCH_PARENT, LayoutParams.MATCH_PARENT, Gravity.CENTER));
        surfaceView.getHolder().addCallback(new SurfaceHolder.Callback() {
            @Override
            public void surfaceCreated(@NonNull SurfaceHolder holder) {
                Surface surface = holder.getSurface();
                if (surface == null) return;
                currentSurface = surface;
                surfaceAvailable = true;
                if (listener != null) listener.onSurfaceAvailable(surface);
            }

            @Override
            public void surfaceChanged(@NonNull SurfaceHolder holder, int format,
                                       int width, int height) {
                updateLetterbox();
            }

            @Override
            public void surfaceDestroyed(@NonNull SurfaceHolder holder) {
                currentSurface = null;
                surfaceAvailable = false;
                if (listener != null) listener.onSurfaceDestroyed();
                setBlanked(true);
            }
        });

        blankCover = new View(context);
        blankCover.setBackgroundColor(Color.BLACK);
        blankCover.setImportantForAccessibility(View.IMPORTANT_FOR_ACCESSIBILITY_NO);
        blankCover.setClickable(false);
        blankCover.setFocusable(false);
        blankCover.setVisibility(VISIBLE);
        addView(blankCover, new LayoutParams(
                LayoutParams.MATCH_PARENT, LayoutParams.MATCH_PARENT));
    }

    public SurfaceView surfaceView() {
        return surfaceView;
    }

    public View blankCover() {
        return blankCover;
    }

    /** Registers the decoder surface lifecycle listener. */
    public void setListener(@Nullable Listener listener) {
        this.listener = listener;
        if (listener != null && surfaceAvailable && currentSurface != null) {
            listener.onSurfaceAvailable(currentSurface);
        }
    }

    /** Binds or clears the Work input router used for every event on this surface. */
    public void setInputRouter(@Nullable WorkInputRouter router) {
        this.inputRouter = router;
        applyRouterViewport();
    }

    /** Registers a callback invoked on explicit user tap or focus gain on this surface. */
    public void setUserInteractionListener(@Nullable Runnable listener) {
        this.userInteractionListener = listener;
    }

    /** Selects the Work surface id and client dimensions mapped by the input router. */
    public void setSurfaceTarget(long surfaceId, int width, int height) {
        setSurfaceTarget(surfaceId, 0L, width, height);
    }

    /** Selects the full 64-bit Work surface id, incarnation, and client dimensions. */
    public void setSurfaceTarget(long surfaceId, long incarnation, int width, int height) {
        this.surfaceId = surfaceId;
        this.surfaceIncarnation = incarnation;
        this.surfaceWidth = Math.max(0, width);
        this.surfaceHeight = Math.max(0, height);
        applyRouterViewport();
    }

    public long surfaceId() {
        return surfaceId;
    }

    public long surfaceIncarnation() {
        return surfaceIncarnation;
    }

    @Nullable
    public Surface currentSurface() {
        return surfaceAvailable ? currentSurface : null;
    }

    public boolean isSurfaceAvailable() {
        return surfaceAvailable && currentSurface != null;
    }

    /** Shows or removes the opaque black cover over the surface. */
    public void setBlanked(boolean blanked) {
        this.blanked = blanked;
        blankCover.setVisibility(blanked ? VISIBLE : GONE);
    }

    public boolean isBlanked() {
        return blanked;
    }

    @Override
    protected void onSizeChanged(int w, int h, int oldw, int oldh) {
        super.onSizeChanged(w, h, oldw, oldh);
        updateLetterbox();
    }

    private void applySurfaceLayout(int width, int height) {
        LayoutParams existing = surfaceView.getLayoutParams() instanceof LayoutParams
                ? (LayoutParams) surfaceView.getLayoutParams() : null;
        if (existing != null && existing.width == width && existing.height == height
                && existing.gravity == Gravity.CENTER) {
            return;
        }
        surfaceView.setLayoutParams(new LayoutParams(width, height, Gravity.CENTER));
    }

    private void updateLetterbox() {
        WorkInputRouter router = inputRouter;
        int viewWidth = getWidth();
        int viewHeight = getHeight();
        if (viewWidth <= 0 || viewHeight <= 0) return;
        if (surfaceWidth <= 0 || surfaceHeight <= 0) {
            applySurfaceLayout(LayoutParams.MATCH_PARENT, LayoutParams.MATCH_PARENT);
            if (router != null) {
                router.setContentRect(new Rect(0, 0, viewWidth, viewHeight));
            }
            return;
        }
        float scale = Math.min((float) viewWidth / surfaceWidth,
                (float) viewHeight / surfaceHeight);
        int contentWidth = Math.max(1, Math.round(surfaceWidth * scale));
        int contentHeight = Math.max(1, Math.round(surfaceHeight * scale));
        applySurfaceLayout(contentWidth, contentHeight);
        if (router != null) {
            router.setLetterbox(viewWidth, viewHeight, contentWidth, contentHeight);
        }
    }

    private void applyRouterViewport() {
        WorkInputRouter router = inputRouter;
        if (router != null) {
            router.setSurface(surfaceId, surfaceIncarnation, surfaceWidth, surfaceHeight);
        }
        updateLetterbox();
    }

    @Override
    protected void onFocusChanged(boolean gainFocus, int direction,
                                  @Nullable Rect previouslyFocusedRect) {
        super.onFocusChanged(gainFocus, direction, previouslyFocusedRect);
        if (gainFocus && userInteractionListener != null) {
            userInteractionListener.run();
        }
    }

    @Override
    public boolean dispatchTouchEvent(MotionEvent event) {
        if (event != null && event.getActionMasked() == MotionEvent.ACTION_DOWN) {
            requestFocus();
            if (userInteractionListener != null) {
                userInteractionListener.run();
            }
        }
        WorkInputRouter router = inputRouter;
        if (router == null || event == null) return super.dispatchTouchEvent(event);
        int toolType = actionToolType(event);
        boolean handled;
        if (toolType == MotionEvent.TOOL_TYPE_STYLUS || toolType == MotionEvent.TOOL_TYPE_ERASER) {
            handled = router.handleStylus(event);
        } else if (isMouseSource(event)) {
            handled = router.handlePointerMotion(event);
        } else {
            handled = router.handleTouch(event);
        }
        return handled || super.dispatchTouchEvent(event);
    }

    @Override
    public boolean onGenericMotionEvent(MotionEvent event) {
        WorkInputRouter router = inputRouter;
        if (router != null && event != null) {
            int toolType = actionToolType(event);
            if (toolType == MotionEvent.TOOL_TYPE_STYLUS
                    || toolType == MotionEvent.TOOL_TYPE_ERASER) {
                if (router.handleStylus(event)) return true;
            } else if (event.getActionMasked() == MotionEvent.ACTION_SCROLL) {
                if (router.handleScroll(event)) return true;
            } else if (isMouseSource(event)) {
                if (router.handlePointerMotion(event)) return true;
            }
        }
        return super.onGenericMotionEvent(event);
    }

    @Override
    public boolean dispatchKeyEvent(KeyEvent event) {
        WorkInputRouter router = inputRouter;
        if (router != null && event != null) {
            boolean focused = hasFocus();
            if (router.handleKeyEvent(event, focused)) return true;
        }
        return super.dispatchKeyEvent(event);
    }

    private static int actionToolType(@NonNull MotionEvent event) {
        int count = event.getPointerCount();
        if (count <= 0) return MotionEvent.TOOL_TYPE_UNKNOWN;
        int index = Math.max(0, Math.min(event.getActionIndex(), count - 1));
        return event.getToolType(index);
    }

    private static boolean isMouseSource(MotionEvent event) {
        int source = event.getSource();
        if ((source & InputDevice.SOURCE_MOUSE) == InputDevice.SOURCE_MOUSE) return true;
        if ((source & InputDevice.SOURCE_TRACKBALL) == InputDevice.SOURCE_TRACKBALL) return true;
        return actionToolType(event) == MotionEvent.TOOL_TYPE_MOUSE;
    }
}
