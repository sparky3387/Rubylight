package com.limelight.utils;

/**
 * Mutable 2D float vector caching its Euclidean magnitude and providing normalization and scalar
 * multiplication for touch/stick math.
 */
public class Vector2d {
    private float x;
    private float y;
    private double magnitude;
    
    public static final Vector2d ZERO = new Vector2d();
    
    public Vector2d() {
        initialize(0, 0);
    }
    
    public void initialize(float x, float y) {
        this.x = x;
        this.y = y;
        this.magnitude = Math.sqrt(Math.pow(x, 2) + Math.pow(y, 2));
    }
    
    public double getMagnitude() {
        return magnitude;
    }
    
    public void setX(float x) {
        initialize(x, this.y);
    }
    
    public void setY(float y) {
        initialize(this.x, y);
    }
    
    public float getX() {
        return x;
    }
    
    public float getY() {
        return y;
    }
}
