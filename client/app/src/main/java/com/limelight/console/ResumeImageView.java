/** Landscape art for the currently featured game in Home's continue-playing row. */
package com.limelight.console;

import android.content.Context;
import android.graphics.Bitmap;
import android.graphics.Canvas;
import android.graphics.drawable.Drawable;
import android.util.AttributeSet;
import android.view.View;

import com.limelight.nvstream.http.ComputerDetails;
import com.limelight.nvstream.http.NvApp;
import com.limelight.ui.AppTheme;
import com.limelight.ui.PosterImageView;

/** Keeps the cover loader's original image and scale, with a lower crop when the art is taller than the frame. */
public final class ResumeImageView extends PosterImageView {
    private HomeModel.GameCard bound;

    public ResumeImageView(Context context, AttributeSet attrs) {
        super(context, attrs);
    }

    /** The optional wider image goes above the original cover only while its card is still bound. */
    void bindWide(CoverLoaders covers, ComputerDetails pc, HomeModel.GameCard card,
                  ResumePlaceholder placeholder, View detailTitle) {
        bound = card;
        setImageDrawable(null);
        setVisibility(View.GONE);
        placeholder.bind(this, detailTitle);
        if (covers == null || !AppTheme.isHomeArtworkEnabled(getContext())) return;
        NvApp app = CoverLoaders.appOf(card.title, card.appId, card.source);
        Bitmap wide = covers.heroArt().peek(pc, app, card.source);
        if (wide != null) {
            setArt(wide);
            setVisibility(View.VISIBLE);
            placeholder.refresh();
            return;
        }
        covers.heroArt().load(pc, app, card.source, ready -> {
            if (ready != null && bound == card) {
                setArt(ready);
                setVisibility(View.VISIBLE);
                placeholder.refresh();
            }
        });
    }

    static float cropShift(int width, int height, int sourceWidth, int sourceHeight) {
        if (sourceWidth <= 0 || sourceHeight <= 0) return 0;
        float overflow = (float) width * sourceHeight / sourceWidth - height;
        return overflow > 0 ? -Math.round(overflow * .13f) : 0;
    }

    @Override protected void onDraw(Canvas canvas) {
        Drawable image = getDrawable();
        if (image == null || getScaleType() != ScaleType.CENTER_CROP) {
            super.onDraw(canvas);
            return;
        }
        int save = canvas.save();
        canvas.translate(0, cropShift(getWidth(), getHeight(), image.getIntrinsicWidth(), image.getIntrinsicHeight()));
        super.onDraw(canvas);
        canvas.restoreToCount(save);
    }
}
