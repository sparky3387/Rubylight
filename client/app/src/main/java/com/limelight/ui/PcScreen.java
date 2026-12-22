package com.limelight.ui;

import android.content.Context;
import android.content.res.Resources;
import android.graphics.Canvas;
import android.graphics.Outline;
import android.graphics.Paint;
import android.graphics.Path;
import android.graphics.RectF;
import android.graphics.drawable.Drawable;
import android.util.AttributeSet;
import android.view.View;
import android.view.ViewOutlineProvider;
import android.widget.FrameLayout;
import android.widget.ImageView;

import androidx.core.content.res.ResourcesCompat;

import com.limelight.R;

/**
 * A PC drawn as a small display on its stand. A handheld puts the game's cover on the face.
 * A TV uses the whole space for the cover, falling back to the display until the artwork arrives.
 */
public class PcScreen extends FrameLayout {
    private static final float FACE = .62f;
    private static final float RADIUS = .075f;
    private static final float NECK_W = .1f;
    private static final float NECK_H = .07f;
    private static final float BASE_W = .3f;
    private static final float BASE_H = .028f;
    /** How much of the ink the face holds where the light lands, at its far corner and while the PC is away. */
    static final float LIT = .18f;
    static final float DIM = .05f;
    static final float AWAY = .06f;
    /** The rim's share of the ink, and an away PC's. */
    static final float RIM = .32f;
    static final float RIM_AWAY = .16f;

    private final Paint face = new Paint(Paint.ANTI_ALIAS_FLAG | Paint.DITHER_FLAG);
    private final Paint rim = new Paint(Paint.ANTI_ALIAS_FLAG);
    private final Paint neck = new Paint(Paint.ANTI_ALIAS_FLAG);
    private final Paint base = new Paint(Paint.ANTI_ALIAS_FLAG);
    private final RectF rect = new RectF();
    private final Path softClip = new Path();
    private final RectF softRect = new RectF();
    private ImageView backdrop;
    private final boolean television;
    private final Drawable wallpaper;
    private final float density;
    private final int ink;
    private final int onlineRim;
    private final int offlineRim;
    private final boolean highContrast;
    private boolean away;
    private int shaderW;
    private int shaderH;
    private int faceW;
    private int faceH;
    private float radius;

    public PcScreen(Context context) {
        this(context, null);
    }

    public PcScreen(Context context, AttributeSet attrs) {
        super(context, attrs);
        Resources res = context.getResources();
        density = res.getDisplayMetrics().density;
        television = GlassForm.of(context) == GlassForm.TELEVISION;
        highContrast = AppTheme.isHighContrast(context);
        wallpaper = television && !highContrast
                ? androidx.appcompat.content.res.AppCompatResources.getDrawable(context, R.drawable.tv_pc_wallpaper) : null;
        boolean day = AppTheme.look(context) == AppTheme.Look.DAY;
        setWillNotDraw(false);
        setClipChildren(false);
        setClipToPadding(false);
        ink = com.google.android.material.color.MaterialColors.getColor(this, com.google.android.material.R.attr.colorOnSurface, 0xFFF5F7FA);
        onlineRim = highContrast ? ResourcesCompat.getColor(res, R.color.nj_hc_color_rim, null) : ink(ink, RIM);
        offlineRim = highContrast ? onlineRim : ink(ink, RIM_AWAY);
        rim.setStyle(Paint.Style.STROKE);
        rim.setStrokeWidth(highContrast ? res.getDimension(R.dimen.nj_glass_chrome_solid_rim_width) : Math.max(1f, density));
        neck.setColor(ResourcesCompat.getColor(res, day ? R.color.nj_day_tint_track_fill : R.color.nj_tint_track_fill, null));
        int label = com.google.android.material.color.MaterialColors.getColor(this, com.google.android.material.R.attr.colorOnSurfaceVariant, 0xFF8D90A0);
        base.setColor((label & 0xFFFFFF) | 0x80000000);
    }

    /** The ink at this share of its strength. */
    static int ink(int color, float share) {
        return (color & 0xFFFFFF) | (Math.round(255 * share) << 24);
    }

    @Override
    protected void onFinishInflate() {
        super.onFinishInflate();
        backdrop = findViewById(R.id.grid_backdrop);
        if (backdrop == null || television) return;
        backdrop.setOutlineProvider(new ViewOutlineProvider() {
            @Override public void getOutline(View view, Outline outline) {
                outline.setRoundRect(0, 0, view.getWidth(), view.getHeight(), radius);
            }
        });
        backdrop.setClipToOutline(true);
    }

    /** The screen clips the cover to its outline; a canvas without a GPU knows none and gets the same round rectangle. */
    @Override
    protected boolean drawChild(Canvas canvas, View child, long drawingTime) {
        if (television || child != backdrop || canvas.isHardwareAccelerated()) return super.drawChild(canvas, child, drawingTime);
        int saved = canvas.save();
        softClip.rewind();
        softRect.set(child.getLeft(), child.getTop(), child.getRight(), child.getBottom());
        softClip.addRoundRect(softRect, radius, radius, Path.Direction.CW);
        canvas.clipPath(softClip);
        boolean more = super.drawChild(canvas, child, drawingTime);
        canvas.restoreToCount(saved);
        return more;
    }

    /** Whether the PC is away: a dark face and a fainter rim. */
    public void setAway(boolean isAway) {
        if (away == isAway) return;
        away = isAway;
        invalidate();
    }

    @Override
    protected void onMeasure(int widthMeasureSpec, int heightMeasureSpec) {
        int w = MeasureSpec.getSize(widthMeasureSpec);
        boolean bounded = television && MeasureSpec.getMode(heightMeasureSpec) == MeasureSpec.EXACTLY;
        if (bounded) w = Math.min(w, Math.round(MeasureSpec.getSize(heightMeasureSpec) / (FACE + NECK_H + BASE_H)));
        faceW = w;
        faceH = Math.round(w * FACE);
        radius = television ? w * .045f : Math.max(5 * density, Math.round(w * RADIUS));
        if (bounded) {
            super.onMeasure(widthMeasureSpec, heightMeasureSpec);
            // Keep the pairing lock and the spinner inside the screen at large interface sizes.
            int limit = Math.round(faceH * .7f);
            for (int i = 0; i < getChildCount(); i++) {
                View child = getChildAt(i);
                if (child != backdrop && child.getVisibility() != GONE && child.getMeasuredHeight() > limit) {
                    int spec = MeasureSpec.makeMeasureSpec(limit, MeasureSpec.EXACTLY);
                    child.measure(spec, spec);
                }
            }
            return;
        }
        super.onMeasure(MeasureSpec.makeMeasureSpec(w, MeasureSpec.EXACTLY), MeasureSpec.makeMeasureSpec(faceH, MeasureSpec.EXACTLY));
        setMeasuredDimension(w, faceH + standHeight());
    }

    private int standHeight() {
        return Math.round(faceW * NECK_H) + standBase(faceW);
    }

    private int standBase(int w) {
        return Math.max(Math.round(2 * density), Math.round(w * BASE_H));
    }

    @Override
    protected void onLayout(boolean changed, int left, int top, int right, int bottom) {
        // Centre the glyph over the face. Only the TV artwork also gets the space under the stand.
        super.onLayout(changed, left, top, right, bottom - standHeight());
        if (television && backdrop != null) backdrop.layout(0, 0, right - left, bottom - top);
    }

    @Override
    protected void dispatchDraw(Canvas canvas) {
        int w = faceW;
        int h = faceH;
        if (w == 0 || (television && backdrop != null && backdrop.getDrawable() != null)) {
            super.dispatchDraw(canvas);
            return;
        }
        if (television) {
            canvas.save();
            canvas.translate((getWidth() - w) / 2f, (getHeight() - h - standHeight()) / 2f);
        }
        drawStand(canvas, w, h);
        if (wallpaper != null && !away) {
            wallpaper.setBounds(0, 0, w, h);
            wallpaper.draw(canvas);
        } else if (!highContrast) drawFace(canvas, w, h);
        if (!television) super.dispatchDraw(canvas);
        float inset = rim.getStrokeWidth() / 2f;
        rect.set(inset, inset, w - inset, h - inset);
        rim.setColor(away ? offlineRim : onlineRim);
        canvas.drawRoundRect(rect, radius - inset, radius - inset, rim);
        if (television) {
            canvas.restore();
            super.dispatchDraw(canvas);
        }
    }

    private void drawStand(Canvas canvas, int w, int h) {
        float neckW = w * NECK_W;
        float neckH = Math.round(w * NECK_H);
        canvas.drawRect((w - neckW) / 2f, h, (w + neckW) / 2f, h + neckH, neck);
        float baseW = w * BASE_W;
        float baseH = standBase(w);
        rect.set((w - baseW) / 2f, h + neckH, (w + baseW) / 2f, h + neckH + baseH);
        canvas.drawRoundRect(rect, 2 * density, 2 * density, base);
    }

    /** The bare face: the ink, strongest at the top corner the light comes from; one flat faint tone while the PC is away. */
    private void drawFace(Canvas canvas, int w, int h) {
        rect.set(0, 0, w, h);
        if (away) {
            face.setShader(null);
            face.setColor(ink(ink, AWAY));
            shaderW = 0;
        } else if (w != shaderW || h != shaderH) {
            shaderW = w;
            shaderH = h;
            face.setColor(0xFF000000);
            face.setShader(new android.graphics.LinearGradient(0, 0, w * .4f, h, ink(ink, LIT), ink(ink, DIM),
                    android.graphics.Shader.TileMode.CLAMP));
        }
        canvas.drawRoundRect(rect, radius, radius, face);
    }

    /** The face's height as measured, for tests. */
    public int faceHeight() {
        return faceH;
    }
}
