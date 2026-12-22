package com.limelight.computers;

import com.limelight.nvstream.http.ComputerDetails;

/**
 * Callback interface notified when a discovered or paired host's details or app list updates.
 */
public interface ComputerManagerListener {
    void notifyComputerUpdated(ComputerDetails details);

    default void notifyAppListUpdated(ComputerDetails details, boolean success) {
        if (success) notifyComputerUpdated(details);
    }
}
