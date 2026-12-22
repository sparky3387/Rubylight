//! UI Automation element inspection and surrounding-text extraction.
use butterpollo_input_policy::text_input::{FocusedElement, Surrounding};
use std::{
    cell::RefCell,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        System::Ole::{SafeArrayAccessData, SafeArrayDestroy, SafeArrayUnaccessData},
        UI::Accessibility::{
            IUIAutomationElement, IUIAutomationTextPattern, IUIAutomationValuePattern,
            TextPatternRangeEndpoint_End, TextPatternRangeEndpoint_Start, TextUnit_Character,
            UIA_TextPatternId, UIA_ValuePatternId,
        },
    },
    core::BSTR,
};

/// What the focus watcher needs to know about `element`, from its cached properties.
pub(super) unsafe fn describe(element: &IUIAutomationElement) -> FocusedElement {
    let string = |value: windows::core::Result<BSTR>| {
        value.map(|value| value.to_string()).unwrap_or_default()
    };
    // SAFETY: the caller holds `element` on its COM thread, built with the watcher's cache.
    unsafe {
        let value = element
            .GetCachedPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
            .ok();
        FocusedElement {
            control_type: element
                .CachedControlType()
                .map(|kind| kind.0)
                .unwrap_or_default(),
            enabled: element
                .CachedIsEnabled()
                .is_ok_and(|enabled| enabled.as_bool()),
            password: element
                .CachedIsPassword()
                .is_ok_and(|password| password.as_bool()),
            read_only: value
                .and_then(|value| value.CachedIsReadOnly().ok())
                .map(|read_only| read_only.as_bool()),
            text_pattern: element
                .GetCachedPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId)
                .is_ok(),
            aria_role: string(element.CachedAriaRole()),
            name: string(element.CachedName()),
            automation_id: string(element.CachedAutomationId()),
            class_name: string(element.CachedClassName()),
            localized_type: string(element.CachedLocalizedControlType()),
            in_spinner: false,
        }
    }
}

/// The focused element's cached desktop bounding rectangle (`[left, top, right, bottom]`) from
/// UI Automation, or `None` when unavailable or zero-area.
pub(super) unsafe fn bounding_rect(element: &IUIAutomationElement) -> Option<[i32; 4]> {
    // SAFETY: the caller holds `element` on its COM thread, built with the watcher's cache.
    unsafe {
        let rect = element.CachedBoundingRectangle().ok()?;
        (rect.right > rect.left && rect.bottom > rect.top).then_some([
            rect.left,
            rect.top,
            rect.right,
            rect.bottom,
        ])
    }
}

/// The UI Automation runtime id of `element`, cached with the focused element and read only
/// when the focus moves to another field, on the watcher's thread.
pub(super) unsafe fn runtime_id(element: &IUIAutomationElement) -> Option<Vec<i32>> {
    // SAFETY: the caller holds `element` on its COM thread; the array UI Automation returns
    // is ours, read while locked and destroyed once.
    unsafe {
        let array = element.GetRuntimeId().ok()?;
        if array.is_null() {
            return None;
        }
        let ids = (|| {
            if (*array).cDims != 1 || (*array).cbElements as usize != size_of::<i32>() {
                return None;
            }
            let len = usize::try_from((*array).rgsabound[0].cElements).ok()?;
            if len == 0 {
                return None;
            }
            let mut data = std::ptr::null_mut();
            SafeArrayAccessData(array, &mut data).ok()?;
            let ids = (!data.is_null() && data.cast::<i32>().is_aligned())
                .then(|| std::slice::from_raw_parts(data.cast::<i32>(), len).to_vec());
            let _ = SafeArrayUnaccessData(array);
            ids
        })();
        let _ = SafeArrayDestroy(array);
        ids
    }
}

/// Threshold above which `ValuePattern::CurrentValue()` fallback is treated as a large editor
/// and throttled on repeated polls of the same element.
const LARGE_VALUE_UNITS: usize = 16_384;
/// Minimum interval between `ValuePattern::CurrentValue()` COM calls on the same large editor.
const LARGE_VALUE_COOLDOWN: Duration = Duration::from_millis(500);

#[derive(Default)]
struct LargeValueThrottle {
    cached: Option<CachedLargeValue>,
}

struct CachedLargeValue {
    runtime_id: Vec<i32>,
    max_text: usize,
    until: Instant,
    surrounding: Surrounding,
}

impl LargeValueThrottle {
    fn get(&mut self, runtime_id: &[i32], max_text: usize, now: Instant) -> Option<Surrounding> {
        let entry = self.cached.as_ref()?;
        if now < entry.until && entry.max_text == max_text && entry.runtime_id == runtime_id {
            return Some(entry.surrounding.clone());
        }
        if now >= entry.until {
            self.cached = None;
        }
        None
    }

    fn has_active(&self, now: Instant) -> bool {
        self.cached.as_ref().is_some_and(|entry| now < entry.until)
    }

    fn record(
        &mut self,
        runtime_id: Option<Vec<i32>>,
        wide_len: usize,
        max_text: usize,
        now: Instant,
        surrounding: &Surrounding,
    ) {
        if wide_len > LARGE_VALUE_UNITS
            && let Some(runtime_id) = runtime_id
        {
            self.cached = Some(CachedLargeValue {
                runtime_id,
                max_text,
                until: now + LARGE_VALUE_COOLDOWN,
                surrounding: surrounding.clone(),
            });
        } else {
            self.cached = None;
        }
    }
}

thread_local! {
    static LARGE_VALUE_CACHE: RefCell<LargeValueThrottle> = RefCell::default();
}

/// Decodes only the trailing UTF-16 window needed by `text_input::bound` when `selection`
/// is unknown, avoiding full-buffer `BSTR -> String` conversion on large `ValuePattern` fields.
fn tail_utf16(wide: &[u16], max_bytes: usize) -> String {
    if max_bytes == 0 || wide.is_empty() {
        return String::new();
    }
    let mut start = wide.len().saturating_sub(max_bytes);
    if start > 0
        && (0xDC00..=0xDFFF).contains(&wide[start])
        && (0xD800..=0xDBFF).contains(&wide[start - 1])
    {
        start -= 1;
    }
    String::from_utf16_lossy(&wide[start..])
}

/// The text around the cursor of `element`: up to `max_text` characters either side of the
/// selection from its text pattern, else the trailing window of its value without a selection.
/// Core cuts it to `max_text` bytes.
pub(super) unsafe fn read_text(
    element: &IUIAutomationElement,
    max_text: usize,
) -> Option<Surrounding> {
    let characters = i32::try_from(max_text).unwrap_or(i32::MAX);
    // SAFETY: the caller holds `element` on its COM thread.
    unsafe {
        if let Ok(pattern) =
            element.GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId)
            && let Some(surrounding) = around_selection(&pattern, characters)
        {
            return Some(surrounding);
        }
        let now = Instant::now();
        let mut id = None;
        if LARGE_VALUE_CACHE.with(|cache| cache.borrow().has_active(now)) {
            id = runtime_id(element);
            if let Some(ref runtime_id) = id
                && let Some(cached) = LARGE_VALUE_CACHE
                    .with(|cache| cache.borrow_mut().get(runtime_id, max_text, now))
            {
                return Some(cached);
            }
        }
        let value = element
            .GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
            .ok()?;
        let raw = value.CurrentValue().ok()?;
        let wide: &[u16] = &raw;
        let surrounding = Surrounding {
            text: tail_utf16(wide, max_text),
            selection: None,
        };
        if wide.len() > LARGE_VALUE_UNITS {
            let rid = id.or_else(|| runtime_id(element));
            LARGE_VALUE_CACHE.with(|cache| {
                cache
                    .borrow_mut()
                    .record(rid, wide.len(), max_text, now, &surrounding);
            });
        } else {
            LARGE_VALUE_CACHE.with(|cache| {
                cache.borrow_mut().cached = None;
            });
        }
        Some(surrounding)
    }
}

unsafe fn around_selection(
    pattern: &IUIAutomationTextPattern,
    characters: i32,
) -> Option<Surrounding> {
    // SAFETY: the caller holds `pattern` on its COM thread.
    unsafe {
        let ranges = pattern.GetSelection().ok()?;
        if ranges.Length().ok()? < 1 {
            return None;
        }
        let selection = ranges.GetElement(0).ok()?;
        let before = selection.Clone().ok()?;
        before
            .MoveEndpointByRange(
                TextPatternRangeEndpoint_End,
                &selection,
                TextPatternRangeEndpoint_Start,
            )
            .ok()?;
        before
            .MoveEndpointByUnit(
                TextPatternRangeEndpoint_Start,
                TextUnit_Character,
                -characters,
            )
            .ok()?;
        let after = selection.Clone().ok()?;
        after
            .MoveEndpointByRange(
                TextPatternRangeEndpoint_Start,
                &selection,
                TextPatternRangeEndpoint_End,
            )
            .ok()?;
        after
            .MoveEndpointByUnit(TextPatternRangeEndpoint_End, TextUnit_Character, characters)
            .ok()?;
        let before = before.GetText(characters).ok()?.to_string();
        // A selection longer than `characters` is cut; the window core keeps then starts at
        // the selection and ends inside it, so the text after it never shows.
        let selected = selection.GetText(characters).ok()?.to_string();
        let after = after.GetText(characters).ok()?.to_string();
        let start = before.encode_utf16().count();
        let end = start + selected.encode_utf16().count();
        Some(Surrounding {
            text: before + &selected + &after,
            selection: Some((start, end)),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use butterpollo_input_policy::text_input;

    #[test]
    fn tail_utf16_bounds_large_buffers_and_preserves_surrogate_pairs() {
        let mut big = vec![b'a' as u16; 100_000];
        big.extend("tail".encode_utf16());
        let sliced = tail_utf16(&big, 8);
        assert_eq!(sliced, "aaaatail");
        assert_eq!(
            text_input::bound(
                &Surrounding {
                    text: sliced,
                    selection: None
                },
                8
            )
            .0,
            "aaaatail"
        );

        // Cut landing on low surrogate steps back to keep the full surrogate pair cleanly.
        let wide: Vec<u16> = "AB😀C".encode_utf16().collect();
        let tail = tail_utf16(&wide, 2);
        assert!(!tail.contains('\u{FFFD}'), "{tail:?}");
        assert_eq!(
            text_input::bound(
                &Surrounding {
                    text: tail,
                    selection: None
                },
                2
            )
            .0,
            "C"
        );
    }

    #[test]
    fn large_value_throttle_caches_large_editors_within_cooldown_only() {
        let mut throttle = LargeValueThrottle::default();
        let t0 = Instant::now();
        let surrounding = Surrounding {
            text: "end".into(),
            selection: None,
        };

        // Small editors are never cached.
        throttle.record(Some(vec![1, 2]), LARGE_VALUE_UNITS, 64, t0, &surrounding);
        assert!(!throttle.has_active(t0));
        assert_eq!(throttle.get(&[1, 2], 64, t0), None);

        // Large editors are cached until cooldown expires, and only for matching ID + max_text.
        throttle.record(
            Some(vec![1, 2]),
            LARGE_VALUE_UNITS + 1,
            64,
            t0,
            &surrounding,
        );
        assert!(throttle.has_active(t0 + Duration::from_millis(100)));
        assert_eq!(
            throttle.get(&[1, 2], 64, t0 + Duration::from_millis(100)),
            Some(surrounding.clone())
        );
        assert_eq!(
            throttle.get(&[1, 3], 64, t0 + Duration::from_millis(100)),
            None
        );
        assert_eq!(
            throttle.get(&[1, 2], 128, t0 + Duration::from_millis(100)),
            None
        );
        assert_eq!(throttle.get(&[1, 2], 64, t0 + LARGE_VALUE_COOLDOWN), None);
    }
}
