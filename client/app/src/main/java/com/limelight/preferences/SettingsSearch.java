package com.limelight.preferences;

import java.text.Normalizer;
import java.util.Locale;
import java.util.regex.Pattern;

/**
 * Diacritic-insensitive multi-word query matcher filtering preference rows by title, summary,
 * and category.
 */
final class SettingsSearch {
    private static final Pattern COMBINING_MARKS = Pattern.compile("\\p{M}+");
    private static final Pattern WHITESPACE = Pattern.compile("\\s+");

    static boolean matches(String query, CharSequence title, CharSequence summary, CharSequence category) {
        String text = normalize((title == null ? "" : title) + " " +
                (summary == null ? "" : summary) + " " + (category == null ? "" : category));
        for (String word : WHITESPACE.split(normalize(query).trim())) {
            if (!text.contains(word)) return false;
        }
        return true;
    }

    private static String normalize(String value) {
        return COMBINING_MARKS.matcher(Normalizer.normalize(value, Normalizer.Form.NFKD)
                .toLowerCase(Locale.ROOT)).replaceAll("");
    }
}
