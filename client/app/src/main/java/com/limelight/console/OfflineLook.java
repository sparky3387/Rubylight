package com.limelight.console;

import android.content.Context;
import android.view.View;
import android.widget.TextView;

import com.limelight.R;
import com.limelight.nvstream.http.ComputerDetails;

/**
 * A failed poll tells us the PC is offline. It cannot tell us whether it is asleep.
 * The card stays focusable and clickable; a game on it opens its page, where it can wake the PC and play.
 */
final class OfflineLook {
    private OfflineLook() {
    }

    /** Away only once known to be offline, not while the first poll is still out. */
    static boolean isAway(ComputerDetails host) {
        return host != null && host.state == ComputerDetails.State.OFFLINE;
    }

    /** A card stands for several PCs when the game is on more than one; it is away only when every one of them is. */
    static boolean allAway(java.util.List<String> hostUuids, java.util.function.Function<String, ComputerDetails> hosts) {
        if (hostUuids.isEmpty()) {
            return false;
        }
        for (String uuid : hostUuids) {
            if (!isAway(hosts.apply(uuid))) {
                return false;
            }
        }
        return true;
    }

    /** Keep the device name when it is present and keep recovery actions at full contrast. */
    static String withLabel(Context context, CharSequence line) {
        String offline = context.getString(R.string.console_host_offline);
        return line == null || line.length() == 0 ? offline : context.getString(R.string.settings_joined, line, offline);
    }

    /**
     * Applies the look to a bound card, or takes it off a recycled one. Call it after the card's second line, badge
     * and description are set. A card without a second line (a poster on a TV) says it on its badge instead.
     */
    static void bind(View card, TextView subtitle, TextView badge, boolean away) {
        if (!away) {
            return;
        }
        Context context = card.getContext();
        if (subtitle != null) {
            subtitle.setText(withLabel(context, subtitle.getText()));
        } else if (badge != null && badge.getVisibility() != View.VISIBLE) {
            badge.setText(R.string.console_host_offline);
            badge.setVisibility(View.VISIBLE);
        }
        CharSequence description = card.getContentDescription();
        if (description != null) {
            card.setContentDescription(description + ", " + context.getString(R.string.console_host_offline));
        }
    }
}
