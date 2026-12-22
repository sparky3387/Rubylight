package com.limelight.grid.assets;

import android.graphics.Bitmap;

/**
 * Decoded box-art {@link Bitmap} paired with the source image's original pixel dimensions.
 */
public class ScaledBitmap {
    public int originalWidth;
    public int originalHeight;

    public Bitmap bitmap;

    public ScaledBitmap() {}

    public ScaledBitmap(int originalWidth, int originalHeight, Bitmap bitmap) {
        this.originalWidth = originalWidth;
        this.originalHeight = originalHeight;
        this.bitmap = bitmap;
    }
}
