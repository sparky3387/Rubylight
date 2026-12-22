package com.limelight.nvstream.mdns;

/**
 * Listener receiving discovered mDNS host records and discovery errors from an
 * {@link MdnsDiscoveryAgent}.
 */
public interface MdnsDiscoveryListener {
    /** Returns true once the host answered; false lets a later discovery session report it again. */
    boolean notifyComputerAdded(MdnsComputer computer);
    void notifyDiscoveryFailure(Exception e);
}
