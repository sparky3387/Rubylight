//! Reading setting values as text, and reporting the ones the host refuses.

/// Report a setting value the host does not understand and will not use.
/// Each key and value is reported once.
pub fn invalid(key: &str, value: &str) {
    if first_report(key, value) {
        tracing::warn!(key, value, "unsupported setting value; using the default");
    }
}
/// [`invalid`], with the parse error that refused the value.
pub fn refused(key: &str, value: &str, error: &str) {
    if first_report(key, value) {
        tracing::warn!(
            key,
            value,
            error,
            "unsupported setting value; using the default"
        );
    }
}
pub fn first_report(key: &str, value: &str) -> bool {
    static SEEN: std::sync::Mutex<
        std::collections::BTreeMap<String, std::collections::BTreeSet<String>>,
    > = std::sync::Mutex::new(std::collections::BTreeMap::new());
    let mut seen = SEEN.lock().unwrap();
    if let Some(values) = seen.get_mut(key) {
        if values.contains(value) {
            return false;
        }
        values.insert(value.to_owned())
    } else {
        let mut values = std::collections::BTreeSet::new();
        values.insert(value.to_owned());
        seen.insert(key.to_owned(), values);
        true
    }
}
/// Report `value` unless it is the default the caller falls back to.
pub fn fallback(key: &str, value: &str, default: &str) {
    if value != default {
        invalid(key, value);
    }
}
pub fn unquote(value: &str) -> &str {
    value
        .strip_prefix('"')
        .and_then(|v| v.strip_suffix('"'))
        .unwrap_or(value)
}
/// A number setting's text as the host parses it: Vibepollo also writes
/// numbers in quotes (`"30"`), and the console shows them as numbers.
pub fn number_text(value: &str) -> &str {
    unquote(value.trim()).trim()
}
/// A boolean setting's text as the host reads it, `None` when it is neither.
pub fn parse_boolean(value: &str) -> Option<bool> {
    let s = unquote(value.trim());
    match s.len() {
        1 => match s.as_bytes()[0] {
            b'1' => Some(true),
            b'0' => Some(false),
            _ => None,
        },
        2 => {
            if s.eq_ignore_ascii_case("on") {
                Some(true)
            } else if s.eq_ignore_ascii_case("no") {
                Some(false)
            } else {
                None
            }
        }
        3 => {
            if s.eq_ignore_ascii_case("yes") {
                Some(true)
            } else if s.eq_ignore_ascii_case("off") {
                Some(false)
            } else {
                None
            }
        }
        4 => s.eq_ignore_ascii_case("true").then_some(true),
        5 => s.eq_ignore_ascii_case("false").then_some(false),
        6 => s.eq_ignore_ascii_case("enable").then_some(true),
        7 => {
            if s.eq_ignore_ascii_case("enabled") {
                Some(true)
            } else if s.eq_ignore_ascii_case("disable") {
                Some(false)
            } else {
                None
            }
        }
        8 => s.eq_ignore_ascii_case("disabled").then_some(false),
        _ => None,
    }
}
/// A time of day on the 24-hour clock, `HH:MM` (`3:00` is read as `03:00`),
/// as seconds after midnight; `None` when the text is not one.
pub fn parse_time_of_day(value: &str) -> Option<u32> {
    let (hours, minutes) = unquote(value.trim()).trim().split_once(':')?;
    let digits = |text: &str| text.bytes().all(|b| b.is_ascii_digit());
    if !matches!(hours.len(), 1 | 2) || minutes.len() != 2 || !digits(hours) || !digits(minutes) {
        return None;
    }
    let (hours, minutes): (u32, u32) = (hours.parse().ok()?, minutes.parse().ok()?);
    (hours < 24 && minutes < 60).then_some(hours * 3600 + minutes * 60)
}
pub fn parse_integer(value: &str) -> Option<i64> {
    let value = number_text(value);
    if let Some(hex) = value
        .strip_prefix("0x")
        .or_else(|| value.strip_prefix("0X"))
    {
        return i64::from_str_radix(hex, 16).ok();
    }
    value.parse().ok()
}
