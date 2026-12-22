package com.limelight.console;

import android.content.Context;
import android.icu.text.DisplayContext;
import android.icu.text.RelativeDateTimeFormatter;
import android.icu.util.ULocale;
import android.text.format.DateUtils;

import androidx.core.os.ConfigurationCompat;

import java.time.Instant;
import java.time.ZoneId;
import java.util.Date;
import java.util.Locale;
import java.util.Objects;
import java.util.TimeZone;

/**
 * When a game was last played, the way a person says it: Today, Yesterday, the weekday, Last week; a date once it is older.
 * The words come from the platform in the device's language, so they need no translations of ours.
 */
final class PlayedWhen {
    private static final Object FORMAT_LOCK = new Object();
    private static final Date CACHED_DATE = new Date();
    private static Locale cachedLocale;
    private static String cachedZoneId;
    private static android.icu.text.SimpleDateFormat cachedWeekday;
    private static RelativeDateTimeFormatter cachedRelative;

    private PlayedWhen() {
    }

    /** Calendar days from {@code thenMs} to {@code nowMs} in this zone; a clock change does not move a day. */
    static int daysBetween(long thenMs, long nowMs, TimeZone zone) {
        return daysBetween(thenMs, nowMs, zone.toZoneId());
    }

    private static int daysBetween(long thenMs, long nowMs, ZoneId zone) {
        long thenDay = Instant.ofEpochMilli(thenMs).atZone(zone).toLocalDate().toEpochDay();
        long nowDay = Instant.ofEpochMilli(nowMs).atZone(zone).toLocalDate().toEpochDay();
        return (int) (nowDay - thenDay);
    }

    static CharSequence of(Context context, long thenMs, long nowMs) {
        Locale locale = ConfigurationCompat.getLocales(context.getResources().getConfiguration()).get(0);
        ZoneId zone = ZoneId.systemDefault();
        int days = daysBetween(thenMs, nowMs, zone);
        if (days >= 0 && days < 14) {
            synchronized (FORMAT_LOCK) {
                if (!Objects.equals(locale, cachedLocale)) {
                    cachedLocale = locale;
                    cachedZoneId = null;
                    cachedRelative = RelativeDateTimeFormatter.getInstance(ULocale.forLocale(locale), null,
                            RelativeDateTimeFormatter.Style.LONG, DisplayContext.CAPITALIZATION_FOR_BEGINNING_OF_SENTENCE);
                }
                if (days >= 2 && days < 7) {
                    String zoneId = zone.getId();
                    if (cachedWeekday == null || !Objects.equals(zoneId, cachedZoneId)) {
                        cachedZoneId = zoneId;
                        cachedWeekday = new android.icu.text.SimpleDateFormat("cccc", locale);
                    }
                    CACHED_DATE.setTime(thenMs);
                    return sentence(cachedWeekday.format(CACHED_DATE), locale);
                }
                if (days == 0) {
                    return cachedRelative.format(RelativeDateTimeFormatter.Direction.THIS, RelativeDateTimeFormatter.AbsoluteUnit.DAY);
                }
                if (days == 1) {
                    return cachedRelative.format(RelativeDateTimeFormatter.Direction.LAST, RelativeDateTimeFormatter.AbsoluteUnit.DAY);
                }
                return cachedRelative.format(RelativeDateTimeFormatter.Direction.LAST, RelativeDateTimeFormatter.AbsoluteUnit.WEEK);
            }
        }
        return DateUtils.formatDateTime(context, thenMs, DateUtils.FORMAT_SHOW_DATE | DateUtils.FORMAT_SHOW_YEAR);
    }

    private static String sentence(String word, Locale locale) {
        if (word.isEmpty()) return word;
        return word.substring(0, 1).toUpperCase(locale) + word.substring(1);
    }
}
