package com.limelight.ui;

import android.content.Context;
import android.graphics.Canvas;
import android.graphics.Region;
import android.graphics.drawable.Drawable;
import android.util.AttributeSet;
import android.view.View;

import com.limelight.R;

/**
 * The pointer drawn on this device in Local cursor touch mode. It moves by translation only, so a
 * move costs no layout pass. {@link #setCursor} swaps the image, for example for a host cursor shape;
 * {@link #setStreamCursor} draws one at its size in the video (automatic mouse mode).
 */
public class LocalCursorView extends View {
    private Drawable cursor;
    private final int[] parentLocation = new int[2];
    private float hotspotX, hotspotY;
    private int cursorWidth = -1, cursorHeight = -1;
    private float pointerX = Float.NaN, pointerY = Float.NaN;
    // A setStreamCursor image: its size and hotspot in stream pixels, and how many view pixels one stream pixel takes.
    private boolean streamSized;
    private float streamWidth, streamHeight, streamHotspotX, streamHotspotY;
    private float viewPixelsPerStreamPixel = 1;

    public LocalCursorView(Context context) {
        this(context, null);
    }

    public LocalCursorView(Context context, AttributeSet attrs) {
        super(context, attrs);
        setClickable(false);
        setFocusable(false);
        setImportantForAccessibility(IMPORTANT_FOR_ACCESSIBILITY_NO);
        setDefaultCursor();
    }

    /** Back to Nightjar's own arrow. */
    public void setDefaultCursor() {
        // The arrow's tip sits 1dp inside the image so its outline is not clipped.
        float tip = getResources().getDisplayMetrics().density;
        setCursor(getContext().getDrawable(R.drawable.ic_local_cursor), tip, tip);
    }

    /**
     * Draws cursor with its hotspot, in pixels from its top-left corner, at the pointer position.
     * The hotspot stays where the pointer was, so a new shape does not jump.
     */
    public void setCursor(Drawable cursor, float hotspotX, float hotspotY) {
        streamSized = false;
        show(cursor, cursor != null ? cursor.getIntrinsicWidth() : 0, cursor != null ? cursor.getIntrinsicHeight() : 0,
                hotspotX, hotspotY);
    }

    /**
     * Draws cursor as large as the PC's cursor in the video: {@code width}, {@code height} and the hotspot are in
     * stream pixels, and {@link #setStreamScale} says how large one is here.
     */
    public void setStreamCursor(Drawable cursor, float width, float height, float hotspotX, float hotspotY) {
        streamSized = true;
        streamWidth = width;
        streamHeight = height;
        streamHotspotX = hotspotX;
        streamHotspotY = hotspotY;
        showStreamSized(cursor);
    }

    /** View pixels per stream pixel, desktop zoom included, for a {@link #setStreamCursor} image. */
    public void setStreamScale(float viewPixelsPerStreamPixel) {
        if (!(viewPixelsPerStreamPixel > 0) || viewPixelsPerStreamPixel == this.viewPixelsPerStreamPixel) return;
        this.viewPixelsPerStreamPixel = viewPixelsPerStreamPixel;
        if (streamSized) showStreamSized(cursor);
    }

    private void showStreamSized(Drawable cursor) {
        float scale = viewPixelsPerStreamPixel;
        show(cursor, Math.max(1, Math.round(streamWidth * scale)), Math.max(1, Math.round(streamHeight * scale)),
                streamHotspotX * scale, streamHotspotY * scale);
    }

    private void show(Drawable cursor, int width, int height, float hotspotX, float hotspotY) {
        this.cursor = cursor;
        this.hotspotX = hotspotX;
        this.hotspotY = hotspotY;
        if (cursor != null) cursor.setBounds(0, 0, width, height);
        // A shape of the same size only needs a redraw; most cursor changes keep the size.
        if (width != cursorWidth || height != cursorHeight) {
            cursorWidth = width;
            cursorHeight = height;
            requestLayout();
        }
        invalidate();
        if (!Float.isNaN(pointerX)) moveTo(pointerX, pointerY);
    }

    /** Puts the hotspot at (x, y) in the parent's coordinates. */
    public void moveTo(float x, float y) {
        pointerX = x;
        pointerY = y;
        setTranslationX(x - getLeft() - hotspotX);
        setTranslationY(y - getTop() - hotspotY);
    }

    @Override
    public boolean gatherTransparentRegion(Region region) {
        // SurfaceView's transparent region is computed at layout. A translation alone leaves
        // the old hint in place, so Android can clip the pointer as soon as it moves (#222).
        // While visible, reserve the area the pointer can reach without another layout.
        if (region != null && cursor != null && getVisibility() == VISIBLE && getParent() instanceof View parent) {
            parent.getLocationInWindow(parentLocation);
            int x = parentLocation[0], y = parentLocation[1];
            region.op(x, y, x + parent.getWidth(), y + parent.getHeight(), Region.Op.DIFFERENCE);
        }
        return super.gatherTransparentRegion(region);
    }

    @Override
    protected void onLayout(boolean changed, int left, int top, int right, int bottom) {
        // The translation is relative to left/top. The stream view's layout listener can move the
        // pointer before this view is laid out, with the position it had before a padding change.
        if (changed && !Float.isNaN(pointerX)) moveTo(pointerX, pointerY);
    }

    @Override
    protected void onMeasure(int widthMeasureSpec, int heightMeasureSpec) {
        setMeasuredDimension(cursor != null ? Math.max(0, cursorWidth) : 0, cursor != null ? Math.max(0, cursorHeight) : 0);
    }

    @Override
    protected void onDraw(Canvas canvas) {
        if (cursor != null) cursor.draw(canvas);
    }
}
