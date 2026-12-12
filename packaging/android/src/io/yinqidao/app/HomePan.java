package io.yinqidao.app;

/** Arbitrates a single finger on Discover before GPUI's one-axis scroll starts. */
final class HomePan {
    private static final int OFF = 0, PENDING = 1, HORIZONTAL = 2, VERTICAL = 3;
    private int axis;
    private float startX, startY, slop;

    void begin(boolean enabled, float x, float y, float density) {
        axis = enabled ? PENDING : OFF;
        startX = x;
        startY = y;
        slop = density * 12f;
    }

    boolean admit(float x, float y) {
        if (axis != PENDING) return true;
        final float dx = Math.abs(x - startX);
        final float dy = Math.abs(y - startY);
        if (dx >= slop && dx > dy * 1.35f) {
            axis = HORIZONTAL;
        } else if (dy >= slop) {
            axis = VERTICAL;
        }
        return axis != PENDING;
    }

    boolean finishPendingDrag(float x, float y) {
        return axis == PENDING && admit(x, y);
    }

    float x(float x) { return axis == VERTICAL ? startX : x; }
    float y(float y) { return axis == HORIZONTAL ? startY : y; }
    void reset() { axis = OFF; }
}
