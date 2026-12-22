//! A row's text and what its value draws as: the label left, the value
//! right-aligned in [`COLUMNS`] characters, and the [`Widget`] the renderer
//! draws in the value's place.
use butterpollo_input_policy::couch_menu::layout::COLUMNS;

use super::{Control, Strings};

/// What a row line draws for its value, the last [`super::Line::value`]
/// characters of its text.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Widget {
    /// The value's text (also "Working..." and a PC command's "Run").
    #[default]
    Text,
    /// A pill switch.
    Switch(bool),
    /// An inline slider beside the value's text.
    Slider { value: i64, min: i64, max: i64 },
    /// The value between chevrons while focused (`< value >` in the text).
    Choice,
    /// A page link: a chevron for the text's `>`.
    Link,
}

impl Widget {
    pub(super) fn of(control: &Control) -> Self {
        match control {
            Control::Toggle(on) => Self::Switch(*on),
            Control::Integer { value, range, .. } => Self::Slider {
                value: *value,
                min: range.min,
                max: range.max,
            },
            Control::Choice { .. } => Self::Choice,
            Control::Action(_) | Control::Text(_) => Self::Text,
        }
    }
}

pub(super) fn shown(s: &Strings, control: &Control) -> String {
    match control {
        Control::Toggle(true) => s.on.clone(),
        Control::Toggle(false) => s.off.clone(),
        Control::Choice { index, options } => options
            .get(*index)
            .map_or_else(String::new, |o| o.label.clone()),
        Control::Integer { value, unit, .. } => match unit {
            Some(unit) => format!("{value} {unit}"),
            None => value.to_string(),
        },
        Control::Action(text) | Control::Text(text) => text.clone(),
    }
}

/// `text` cut to `width` characters, ending in "..." when cut (and too narrow for that, just
/// cut).
pub(crate) fn fit(text: &str, width: usize) -> String {
    if text.chars().count() <= width {
        return text.to_owned();
    }
    if width < 3 {
        return text.chars().take(width).collect();
    }
    let mut cut: String = text.chars().take(width - 3).collect();
    cut.push_str("...");
    cut
}

/// `text` wrapped to at most two lines of `width` characters, word by
/// word; a word longer than a line is hard-split, and what still does not
/// fit is cut with "..." on the second line.
pub(super) fn wrap2(text: &str, width: usize) -> Vec<String> {
    if width == 0 {
        return vec![String::new()];
    }
    // Words, hard-split so no piece is longer than a line.
    let mut pieces: Vec<String> = Vec::new();
    for word in text.split_whitespace() {
        let mut rest = word;
        while rest.chars().count() > width {
            let cut: String = rest.chars().take(width).collect();
            let used = cut.chars().count();
            let at = rest
                .char_indices()
                .nth(used)
                .map_or(rest.len(), |(at, _)| at);
            pieces.push(cut);
            rest = &rest[at..];
        }
        if !rest.is_empty() {
            pieces.push(rest.to_owned());
        }
    }
    if pieces.is_empty() {
        return vec![String::new()];
    }
    let mut lines = vec![String::new()];
    for (at, piece) in pieces.iter().enumerate() {
        let current = lines.last_mut().expect("one line");
        let needed = piece.chars().count() + usize::from(!current.is_empty());
        if current.chars().count() + needed <= width {
            if !current.is_empty() {
                current.push(' ');
            }
            current.push_str(piece);
        } else if lines.len() == 1 {
            lines.push(piece.clone());
        } else {
            // Past two lines: the rest joins the second line, cut to fit.
            let rest = pieces[at..].join(" ");
            lines[1] = fit(&format!("{} {rest}", lines[1]), width);
            return lines;
        }
    }
    lines
}

/// The label characters a row keeps beside a value too wide for both.
const LABEL_KEEPS: usize = 8;

/// A row line: the label on the left, the value right-aligned. A value that would leave the
/// label fewer than [`LABEL_KEEPS`] characters (or fewer than it has) is cut instead.
#[cfg(test)]
pub(super) fn columns(label: &str, value: &str) -> String {
    row_text(label, value).0
}

/// [`columns`] and how many characters at its end are the value.
pub(super) fn row_text(label: &str, value: &str) -> (String, usize) {
    let width = COLUMNS as usize;
    let keep = label.chars().count().min(LABEL_KEEPS);
    let room = if keep == 0 { width } else { width - keep - 1 };
    let value = fit(value, room);
    let value_len = value.chars().count();
    if value_len == 0 {
        return (fit(label, width), 0);
    }
    let label = fit(label, width.saturating_sub(value_len + 1));
    let gap = width.saturating_sub(value_len + label.chars().count());
    (format!("{label}{}{value}", " ".repeat(gap)), value_len)
}
