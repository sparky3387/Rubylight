/** Main-thread binding to a native Work attachment. No session or network parameters are accepted. */
package com.limelight.workstation;

import android.content.Context;

import com.limelight.nvstream.jni.NightjarJni;

import org.json.JSONException;
import org.json.JSONObject;

/**
 * Owned while the manager is open. The native session's UI wake callback
 * calls refresh on the main thread. Close before removing the panel or
 * replacing the Work attachment. A queued wake after close is harmless.
 */
public final class WorkspaceBinding implements AutoCloseable {
    /** An action reply can retire the panel or replace its focused controls before the next wake. */
    public interface ProjectionListener {
        void onProjectionChanged(WorkspaceBinding source, boolean hadFocus);
    }

    interface Bridge {
        String call(long handle, String action);
    }

    private final WorkspacePanel panel;
    private final Bridge bridge;
    private ProjectionListener listener;
    private long handle;

    public WorkspaceBinding(Context context, long handle) {
        this(context, handle, NightjarJni::workspacePanel);
    }

    WorkspaceBinding(Context context, long handle, Bridge bridge) {
        this.handle = handle;
        this.bridge = bridge;
        this.panel = new WorkspacePanel(context, action -> update(action.toString()));
        update("open");
    }

    public WorkspacePanel panel() {
        return panel;
    }

    /** Observe subsequent native wakes and direct action replies. The opening view is already in panel(). */
    public void setProjectionListener(ProjectionListener listener) {
        this.listener = listener;
    }

    public void refresh() {
        update("view");
    }

    private void update(String input) {
        if (handle <= 0) {
            panel.clear();
            return;
        }
        boolean hadFocus = panel.hasFocus();
        String projection = bridge.call(handle, input);
        try {
            panel.render(projection == null ? null : new JSONObject(projection));
        } catch (JSONException ignored) {
            panel.clear();
        }
        if (listener != null) listener.onProjectionChanged(this, hadFocus);
    }

    @Override
    public void close() {
        listener = null;
        handle = 0;
        panel.clear();
    }
}
