/** Finds PC menu buttons by their localized label, independently of any supporting line. */
package com.limelight.computers;

import static org.junit.Assert.assertNotNull;
import static org.junit.Assert.assertTrue;

import android.view.View;
import android.view.ViewGroup;

import com.google.android.material.button.MaterialButton;
import com.limelight.R;
import com.limelight.ui.ActionSheet;

import java.util.ArrayList;
import java.util.List;

public final class HostMenuFixture {
    private HostMenuFixture() { }

    public static MaterialButton button(ActionSheet sheet, int label) {
        return find(sheet.findViewById(android.R.id.content), sheet.getContext().getString(label));
    }

    private static MaterialButton find(View view, String label) {
        if (view instanceof MaterialButton) {
            MaterialButton button = (MaterialButton) view;
            String text = button.getText().toString();
            if (text.equals(label) || text.startsWith(label + "\n")) return button;
        } else if (view instanceof ViewGroup) {
            ViewGroup group = (ViewGroup) view;
            for (int i = 0; i < group.getChildCount(); i++) {
                MaterialButton found = find(group.getChildAt(i), label);
                if (found != null) return found;
            }
        }
        return null;
    }

    public static List<String> titles(List<String> labels) {
        List<String> result = new ArrayList<>();
        for (String text : labels) result.add(text.split("\n", 2)[0]);
        return result;
    }

    public static void open(ActionSheet sheet, int label) {
        MaterialButton page = button(sheet, label);
        assertNotNull(sheet.getContext().getString(label), page);
        assertTrue(page.performClick());
        assertTrue(sheet.isShowing());
        assertTrue(sheet.findViewById(R.id.action_sheet_back).isShown());
    }
}
