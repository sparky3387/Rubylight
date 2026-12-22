package com.limelight.ui;

import android.content.Context;
import android.content.res.TypedArray;
import android.graphics.Canvas;
import android.graphics.ColorMatrixColorFilter;
import android.graphics.Outline;
import android.graphics.Paint;
import android.graphics.Path;
import android.graphics.RecordingCanvas;
import android.graphics.Region;
import android.graphics.RenderNode;
import android.os.Build;
import android.util.AttributeSet;
import android.view.ViewParent;
import android.widget.FrameLayout;

import androidx.annotation.RequiresApi;

import com.limelight.R;

/** Token-colored surface with a uniform divider and a focus ring outside its bounds. */
public class GlassSurface extends FrameLayout {
    /** The blur works on the content at this fraction of its size. */
    static final int BLUR_SCALE = 4;

    private final String material;
    private GlassHost host;
    private GlassSpec spec;
    private GlassTier tier;
    private boolean day;
    private float radius = -1f;
    private final int[] at = new int[2];
    private final int[] hostAt = new int[2];
    private int atX;
    private int atY;

    private final Paint fillPaint = new Paint(Paint.ANTI_ALIAS_FLAG);
    private final Paint rimPaint = new Paint(Paint.ANTI_ALIAS_FLAG);
    private final Paint shadowPaint = new Paint(Paint.FILTER_BITMAP_FLAG);
    private final Paint bakedPaint = new Paint(Paint.FILTER_BITMAP_FLAG);
    private final Path shape = new Path();
    private final Path rimShape = new Path();

    private Object glassNode;
    private boolean nodesStale = true;

    public GlassSurface(Context context) {
        this(context, null);
    }

    public GlassSurface(Context context, AttributeSet attrs) {
        super(context, attrs);
        TypedArray a = context.obtainStyledAttributes(attrs, R.styleable.GlassSurface);
        String name = a.getString(R.styleable.GlassSurface_glassMaterial);
        material = name == null ? "chrome" : name;
        radius = a.getDimension(R.styleable.GlassSurface_glassRadius, getResources().getDimension(R.dimen.nj_radius_control));
        a.recycle();
        setWillNotDraw(false);
        setClipChildren(false);
        setClipToPadding(false);
        rimPaint.setStyle(Paint.Style.STROKE);
        setOutlineProvider(null);
    }

    private boolean plain;

    /** A toolbar supplies its own surface. Keep the hit area, press feedback and focus ring. */
    public void setPlain(boolean plain) {
        this.plain = plain;
        invalidate();
    }

    public void setCornerRadius(float radius) {
        if (this.radius == radius) return;
        this.radius = radius;
        rebuild();
    }

    /** The current tier as this surface draws it. */
    public GlassTier tier() {
        return tier;
    }

    private GlassHost findHost() {
        ViewParent parent = getParent();
        while (parent != null) {
            if (parent instanceof GlassHost) return (GlassHost) parent;
            parent = parent.getParent();
        }
        return null;
    }

    private final android.view.ViewTreeObserver.OnScrollChangedListener scrollListener = this::updateHostLocation;

    @Override
    protected void onAttachedToWindow() {
        super.onAttachedToWindow();
        host = findHost();
        if (host != null) host.register(this);
        getViewTreeObserver().addOnScrollChangedListener(scrollListener);
        onTierChanged();
    }

    @Override
    protected void onDetachedFromWindow() {
        super.onDetachedFromWindow();
        android.view.ViewTreeObserver observer = getViewTreeObserver();
        if (observer.isAlive()) observer.removeOnScrollChangedListener(scrollListener);
        if (host != null) host.unregister(this);
        host = null;
        glassNode = null;
    }

    void onTierChanged() {
        GlassTier now = host != null ? host.tier() : AppTheme.isHighContrast(getContext()) ? GlassTier.SOLID : GlassTier.BAKED;
        tier = now;
        day = AppTheme.look(getContext()) == AppTheme.Look.DAY;
        spec = GlassSpec.of(getContext(), material, now, day);
        fillPaint.setColor(spec.fill);
        shadowPaint.setColor(spec.shadowColor);
        rimPaint.setStrokeWidth(spec.rimWidth);
        rimPaint.setColor(spec.rimTop);
        bakedPaint.setColorFilter(new ColorMatrixColorFilter(GlassHost.glassMatrix(1f, spec.brightness)));
        nodesStale = true;
        rebuild();
    }

    @Override
    protected void onSizeChanged(int w, int h, int oldw, int oldh) {
        super.onSizeChanged(w, h, oldw, oldh);
        rebuild();
    }

    @Override
    protected void onLayout(boolean changed, int left, int top, int right, int bottom) {
        super.onLayout(changed, left, top, right, bottom);
        updateHostLocation();
    }

    private void updateHostLocation() {
        if (host == null) return;
        getLocationInWindow(at);
        host.getLocationInWindow(hostAt);
        // A transform in flight on this view is not part of where its backdrop lies.
        int x = at[0] - hostAt[0] - Math.round(getTranslationX());
        int y = at[1] - hostAt[1] - Math.round(getTranslationY());
        if (x != atX || y != atY) {
            atX = x;
            atY = y;
            nodesStale = true;
            invalidate();
        }
    }

    private float cornerRadius() {
        float half = Math.min(getWidth(), getHeight()) / 2f;
        return radius < 0f ? half : Math.min(radius, half);
    }

    private void rebuild() {
        int w = getWidth();
        int h = getHeight();
        if (w == 0 || h == 0 || spec == null) return;
        float r = cornerRadius();
        shape.reset();
        shape.addRoundRect(0, 0, w, h, r, r, Path.Direction.CW);
        float inset = spec.rimWidth / 2f;
        rimShape.reset();
        rimShape.addRoundRect(inset, inset, w - inset, h - inset, Math.max(0f, r - inset), Math.max(0f, r - inset), Path.Direction.CW);
        nodesStale = true;
        invalidate();
    }

    private final Runnable invalidator = this::invalidate;

    @Override
    protected void onDraw(Canvas canvas) {
        super.onDraw(canvas);
        if (plain || spec == null || getWidth() == 0) return;
        drawShadow(canvas);
        if (android.graphics.Color.alpha(spec.fill) < 255) drawBack(canvas);
        canvas.drawPath(shape, fillPaint);
        canvas.drawPath(rimShape, rimPaint);
    }

    @Override
    public void onDrawForeground(Canvas canvas) {
        super.onDrawForeground(canvas);
        // The entire outline belongs to the touch target, even under a clipping parent.
        // A tab strip already draws one outline for its focused child.
        if ((isFocused() || focusShown) && !(getParent() instanceof GlassTabs)) {
            float inset = focusRing().outset();
            focusRing().drawRing(canvas, inset, inset, getWidth() - inset, getHeight() - inset,
                    Math.max(0f, cornerRadius() - inset));
        }
    }

    private boolean focusShown;

    /** The ring for a surface whose focus is on what it holds, such as a text field, which has no ring of its own. */
    public void setFocusShown(boolean shown) {
        if (focusShown == shown) return;
        focusShown = shown;
        invalidate();
    }

    private FocusRing ring;

    private FocusRing focusRing() {
        if (ring == null) ring = new FocusRing(this, false);
        return ring;
    }

    @Override
    protected void onFocusChanged(boolean gainFocus, int direction, android.graphics.Rect previously) {
        super.onFocusChanged(gainFocus, direction, previously);
        retarget();
        invalidate();
    }

    @Override
    public void setPressed(boolean pressed) {
        boolean changed = pressed != isPressed();
        super.setPressed(pressed);
        if (changed && isClickable()) retarget();
    }

    private void retarget() {
        float focus = androidx.core.content.res.ResourcesCompat.getFloat(getResources(), R.dimen.nj_focus_scale_control);
        Springs.scale(this, isPressed() ? 0.97f : isFocused() ? focus : 1f, isPressed() ? Springs.Kind.PRESS : Springs.Kind.FOCUS);
    }

    private void drawShadow(Canvas canvas) {
        if (spec.shadowBlur <= 0f) return;
        GlassShadow shadow = GlassShadow.get(cornerRadius(), spec.shadowBlur, invalidator);
        if (shadow == null) return;
        canvas.save();
        // The surface is see-through: its own shadow must not show inside it.
        canvas.clipPath(shape, Region.Op.DIFFERENCE);
        shadow.draw(canvas, 0, spec.shadowY, getWidth(), getHeight() + spec.shadowY, shadowPaint);
        canvas.restore();
    }

    private void drawBack(Canvas canvas) {
        if (host == null || tier == GlassTier.SOLID) return;
        if (tier == GlassTier.BAKED) {
            canvas.save();
            canvas.clipPath(shape);
            host.drawBaked(canvas, atX, atY, getWidth(), getHeight(), bakedPaint);
            canvas.restore();
            return;
        }
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S && canvas.isHardwareAccelerated()) {
            drawLive(canvas);
        }
    }

    @RequiresApi(Build.VERSION_CODES.S)
    private void drawLive(Canvas canvas) {
        RenderNode blur = host.blurNode(spec);
        if (blur == null) {
            // The very first frame: fill only. The next one has the blur.
            post(invalidator);
            return;
        }
        boolean missingDisplayList = glassNode == null || !((RenderNode) glassNode).hasDisplayList();
        if (nodesStale || missingDisplayList) {
            recordGlass(blur);
            nodesStale = false;
        }
        canvas.drawRenderNode((RenderNode) glassNode);
    }

    @RequiresApi(Build.VERSION_CODES.S)
    private void recordGlass(RenderNode blur) {
        RenderNode node = glassNode == null ? new RenderNode("glass") : (RenderNode) glassNode;
        glassNode = node;
        clip(node);
        RecordingCanvas recording = node.beginRecording(getWidth(), getHeight());
        recording.translate(-atX, -atY);
        recording.scale(BLUR_SCALE, BLUR_SCALE);
        recording.drawRenderNode(blur);
        node.endRecording();
    }

    @RequiresApi(Build.VERSION_CODES.S)
    private void clip(RenderNode node) {
        node.setPosition(0, 0, getWidth(), getHeight());
        Outline outline = new Outline();
        outline.setRoundRect(0, 0, getWidth(), getHeight(), cornerRadius());
        node.setOutline(outline);
        node.setClipToOutline(true);
    }
}
