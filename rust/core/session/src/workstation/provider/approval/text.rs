//! Owner confirmation wording for a native local approval dialog.
//!
//! The host renders these plain-text strings with `SS_NOPREFIX`, so ampersands
//! stay literal and no markup is interpreted. Invalid metadata or an unsafe
//! paired-device label fails closed instead of producing a misleading prompt.

use crate::workstation::{AccessPath, access::Grant};

/// Keep the question and network path outside the untrusted plain-text
/// device label. A viewer can see only the presenter's current selection.
pub(super) fn describe(prompt: &super::super::LocalPrompt<'_>) -> Option<(String, String)> {
    let name = prompt.device_name;
    butterpollo_crypto::pairing::validate_device_name(name).ok()?;
    if name.trim() != name || name.chars().any(is_invisible) {
        return None;
    }
    let question = match (prompt.resuming, prompt.handoff, prompt.viewer) {
        (false, false, false) => "Start a new workstation session?",
        (true, false, false) => "Resume this workstation session?",
        (false, true, false) => "Switch control to this device?",
        (false, false, true) => "Share the current view with this device?",
        _ => return None,
    };
    let path = match prompt.path {
        AccessPath::Lan => "On your local network",
        AccessPath::Wan if prompt.grant.wan => "Over the Internet",
        AccessPath::Wan => return None,
    };
    let mut body = format!("{path}\nPaired device\n{name}\n\n");
    if prompt.viewer {
        let expected = Grant {
            wan: prompt.path == AccessPath::Wan,
            require_approval: true,
            ..Grant::view_only()
        };
        if *prompt.grant != expected {
            return None;
        }
        body.push_str(
            "This device can see the shared view only. It cannot control the workstation.",
        );
    } else {
        if prompt.handoff {
            body.push_str("The current controller will lose control. ");
        }
        body.push_str("This device can view and control the workstation.");
        let rights = additional_rights(*prompt.grant)?;
        if !rights.is_empty() {
            body.push_str("\n\nOther saved permissions include ");
            body.push_str(&rights.join(", "));
            body.push('.');
        }
    }
    Some((question.to_owned(), body))
}

/// Exhaustive so a new grant cannot be silently omitted from the prompt.
fn additional_rights(grant: Grant) -> Option<Vec<&'static str>> {
    let Grant {
        view: true,
        control: true,
        require_approval: true,
        wan,
        terminal,
        clipboard_read,
        clipboard_write,
        files_read,
        files_write,
        playback,
        microphone,
        webcam,
        printer,
        usb,
        tablet,
        security_key,
        notifications,
    } = grant
    else {
        return None;
    };
    Some(
        [
            (wan, "Internet access"),
            (terminal, "terminal"),
            (clipboard_read, "reading the clipboard"),
            (clipboard_write, "writing to the clipboard"),
            (files_read, "reading files"),
            (files_write, "writing files"),
            (playback, "audio playback"),
            (microphone, "microphone"),
            (webcam, "webcam"),
            (printer, "printer"),
            (usb, "USB devices"),
            (tablet, "drawing tablet"),
            (security_key, "security keys"),
            (notifications, "notifications"),
        ]
        .into_iter()
        .filter_map(|(enabled, label)| enabled.then_some(label))
        .collect(),
    )
}

/// Format controls, bidi controls, line separators, fillers, variation
/// selectors and tag characters can hide or reorder a label.
fn is_invisible(c: char) -> bool {
    matches!(
        c,
        '\u{00ad}'
            | '\u{034f}'
            | '\u{0600}'..='\u{0605}'
            | '\u{061c}'
            | '\u{06dd}'
            | '\u{070f}'
            | '\u{0890}'..='\u{0891}'
            | '\u{08e2}'
            | '\u{115f}'..='\u{1160}'
            | '\u{17b4}'..='\u{17b5}'
            | '\u{180b}'..='\u{180f}'
            | '\u{200b}'..='\u{200f}'
            | '\u{2028}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}'
            | '\u{2800}'
            | '\u{3164}'
            | '\u{fe00}'..='\u{fe0f}'
            | '\u{feff}'
            | '\u{ffa0}'
            | '\u{fff0}'..='\u{fffb}'
            | '\u{110bd}'
            | '\u{110cd}'
            | '\u{13430}'..='\u{1345f}'
            | '\u{1bca0}'..='\u{1bca3}'
            | '\u{1d173}'..='\u{1d17a}'
            | '\u{e0000}'..='\u{e007f}'
            | '\u{e0100}'..='\u{e01ef}'
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workstation::provider::LocalPrompt;

    const MAX_LABEL_CHARS: usize = 128;

    fn grant() -> Grant {
        Grant {
            view: true,
            control: true,
            require_approval: true,
            ..Default::default()
        }
    }

    fn shown(
        name: &str,
        resuming: bool,
        handoff: bool,
        viewer: bool,
        path: AccessPath,
        grant: &Grant,
    ) -> Option<(String, String)> {
        describe(&LocalPrompt {
            device_name: name,
            resuming,
            handoff,
            viewer,
            path,
            presentation: Default::default(),
            grant,
        })
    }

    #[test]
    fn actions_paths_and_limits_are_distinct() {
        let control = grant();
        let laptop = shown("Laptop", false, false, false, AccessPath::Lan, &control).unwrap();
        let resume = shown("Laptop", true, false, false, AccessPath::Lan, &control).unwrap();
        let handoff = shown("Tablet", false, true, false, AccessPath::Lan, &control).unwrap();
        let viewer_grant = Grant {
            require_approval: true,
            ..Grant::view_only()
        };
        let viewer = shown(
            "Guest",
            false,
            false,
            true,
            AccessPath::Wan,
            &Grant {
                wan: true,
                ..viewer_grant
            },
        )
        .unwrap();

        assert!(laptop.0.starts_with("Start"));
        assert!(resume.0.starts_with("Resume"));
        assert!(handoff.0.starts_with("Switch control"));
        assert!(viewer.0.starts_with("Share"));
        assert!(
            handoff
                .1
                .contains("The current controller will lose control.")
        );
        assert!(viewer.1.contains("shared view only"));
        assert!(viewer.1.contains("cannot control"));
        assert!(!viewer.1.contains("clipboard"));
        assert!(laptop.1.contains("\nLaptop\n"));
        assert!(laptop.1.starts_with("On your local network"));
        assert!(viewer.1.starts_with("Over the Internet"));
        for (question, body) in [&laptop, &resume, &handoff, &viewer] {
            assert!(question.chars().count() <= 55);
            assert!(body.chars().count() <= 500);
            assert!(!question.contains([':', ';']));
        }
    }

    #[test]
    fn all_additional_rights_are_listed_as_permissions() {
        let all = Grant {
            wan: true,
            terminal: true,
            clipboard_read: true,
            clipboard_write: true,
            files_read: true,
            files_write: true,
            playback: true,
            microphone: true,
            webcam: true,
            printer: true,
            usb: true,
            tablet: true,
            security_key: true,
            notifications: true,
            ..grant()
        };
        let long = "é".repeat(MAX_LABEL_CHARS);
        let (_, body) = shown(&long, false, true, false, AccessPath::Wan, &all).unwrap();
        for term in [
            "Internet access",
            "terminal",
            "reading the clipboard",
            "writing to the clipboard",
            "reading files",
            "writing files",
            "audio playback",
            "microphone",
            "webcam",
            "printer",
            "USB devices",
            "drawing tablet",
            "security keys",
            "notifications",
        ] {
            assert!(body.contains(term), "missing {term}");
        }
        assert!(body.contains("saved permissions"));
        assert!(!body.contains("active"));
        assert!(body.chars().count() <= 500);
        let minimal = shown("Laptop", false, false, false, AccessPath::Lan, &grant()).unwrap();
        assert!(!minimal.1.contains("saved permissions"));
    }

    #[test]
    fn labels_are_bounded_safe_and_international() {
        for name in [
            "Laptop",
            "Moto G(60)",
            "R&D Laptop",
            "Renée’s iPad",
            "子瑜のタブレット",
            "هاتف أحمد",
            "מכשיר",
            "📱 Tablet",
        ] {
            assert!(
                shown(name, false, false, false, AccessPath::Lan, &grant()).is_some(),
                "{name}"
            );
        }
        let max = "a".repeat(MAX_LABEL_CHARS);
        assert!(shown(&max, false, false, false, AccessPath::Lan, &grant()).is_some());

        let too_long = "a".repeat(MAX_LABEL_CHARS + 1);
        for name in [
            "",
            "   ",
            " Laptop",
            "Laptop ",
            "Lap\ntop",
            "Lap\rtop",
            "Lap\tTop",
            "Lap\u{2028}top",
            "Lap\u{2029}top",
            "Lap\u{200b}top",
            "Lap\u{200d}top",
            "Lap\u{202e}top",
            "Lap\u{2066}top",
            "Lap\u{feff}top",
            "Lap\u{00ad}top",
            "Lap\u{fe0f}top",
            "Lap<top>",
            too_long.as_str(),
        ] {
            assert!(
                shown(name, false, false, false, AccessPath::Lan, &grant()).is_none(),
                "{name:?}"
            );
        }
    }

    #[test]
    fn inconsistent_grants_and_modes_fail_closed() {
        let base = grant();
        assert!(shown("Laptop", false, false, false, AccessPath::Wan, &base).is_none());
        for invalid in [
            Grant {
                require_approval: false,
                ..base
            },
            Grant {
                view: false,
                ..base
            },
            Grant {
                control: false,
                ..base
            },
            Grant {
                clipboard_read: true,
                control: false,
                ..base
            },
        ] {
            assert!(shown("Laptop", false, false, false, AccessPath::Lan, &invalid).is_none());
        }
        let viewer = Grant {
            require_approval: true,
            ..Grant::view_only()
        };
        for invalid in [
            Grant {
                clipboard_read: true,
                ..viewer
            },
            Grant {
                wan: true,
                ..viewer
            },
            base,
        ] {
            assert!(shown("Guest", false, false, true, AccessPath::Lan, &invalid).is_none());
        }
        assert!(shown("Laptop", true, true, false, AccessPath::Lan, &base).is_none());
    }
}
