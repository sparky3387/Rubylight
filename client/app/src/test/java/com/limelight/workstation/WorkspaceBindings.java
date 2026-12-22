/** Test factory for constructing {@link WorkspaceBinding} with deterministic in-memory projections. */
package com.limelight.workstation;

import android.content.Context;

import java.util.function.Function;

/** Allows cross-package Robolectric tests to drive {@link WorkspaceBinding} without native handles. */
public final class WorkspaceBindings {
    private WorkspaceBindings() {
    }

    public static WorkspaceBinding fake(Context context, long handle, Function<String, String> handler) {
        return new WorkspaceBinding(context, handle, (boundHandle, action) -> handler.apply(action));
    }
}
