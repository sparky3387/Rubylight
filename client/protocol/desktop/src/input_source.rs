//! SDL event classification into [`InputSource`], delegating pure button/hint logic to
//! `nightjar-desktop-ui::input_source`.

use nightjar_desktop_config::pads_view::PadBrand;
use nightjar_desktop_ui::glyphs::Style;
pub use nightjar_desktop_ui::input_source::{InputSource, STICK_HELD};
use sdl3_sys::everything::*;

fn brand_of_sdl_type(kind: SDL_GamepadType) -> PadBrand {
    match kind {
        SDL_GAMEPAD_TYPE_PS3 | SDL_GAMEPAD_TYPE_PS4 | SDL_GAMEPAD_TYPE_PS5 => PadBrand::PlayStation,
        SDL_GAMEPAD_TYPE_NINTENDO_SWITCH_PRO
        | SDL_GAMEPAD_TYPE_NINTENDO_SWITCH_JOYCON_LEFT
        | SDL_GAMEPAD_TYPE_NINTENDO_SWITCH_JOYCON_RIGHT
        | SDL_GAMEPAD_TYPE_NINTENDO_SWITCH_JOYCON_PAIR => PadBrand::Nintendo,
        _ => PadBrand::Xbox,
    }
}

/// What this event says of the device in the hand; `None` when it says nothing. `real_pad` gives
/// the type of a gamepad that is a real pad, with a stick.
pub fn of(
    event: &SDL_Event,
    real_pad: impl Fn(SDL_JoystickID) -> Option<SDL_GamepadType>,
) -> Option<InputSource> {
    let pad =
        |id| real_pad(id).map(|kind| InputSource::Pad(Style::of_brands([brand_of_sdl_type(kind)])));
    // SAFETY: union members read by event type.
    unsafe {
        match SDL_EventType(event.r#type) {
            // An Apple TV's Siri Remote presses come as keys of SDL's global keyboard (id 0); a
            // keyboard paired with it has an id of its own.
            SDL_EVENT_KEY_DOWN
                if cfg!(target_os = "tvos") && event.key.which == SDL_KeyboardID(0) =>
            {
                Some(InputSource::Remote)
            }
            SDL_EVENT_KEY_DOWN => Some(InputSource::Keyboard),
            SDL_EVENT_MOUSE_BUTTON_DOWN | SDL_EVENT_MOUSE_WHEEL | SDL_EVENT_FINGER_DOWN => {
                Some(InputSource::None)
            }
            SDL_EVENT_MOUSE_MOTION if event.motion.xrel != 0.0 || event.motion.yrel != 0.0 => {
                Some(InputSource::None)
            }
            SDL_EVENT_GAMEPAD_BUTTON_DOWN => pad(event.gbutton.which),
            SDL_EVENT_GAMEPAD_AXIS_MOTION => {
                let stick = matches!(
                    SDL_GamepadAxis(i32::from(event.gaxis.axis)),
                    SDL_GAMEPAD_AXIS_LEFTX | SDL_GAMEPAD_AXIS_LEFTY
                );
                (stick && i32::from(event.gaxis.value).abs() > STICK_HELD)
                    .then(|| pad(event.gaxis.which))
                    .flatten()
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nightjar_desktop_ui::glyphs::{self, Piece};

    fn event(kind: SDL_EventType) -> SDL_Event {
        // SAFETY: SDL_Event is plain data, and all zeroes is a valid one.
        let mut event: SDL_Event = unsafe { std::mem::zeroed() };
        event.r#type = kind.0;
        event
    }

    fn sony(_: SDL_JoystickID) -> Option<SDL_GamepadType> {
        Some(SDL_GAMEPAD_TYPE_PS5)
    }

    fn no_stick(_: SDL_JoystickID) -> Option<SDL_GamepadType> {
        None
    }

    #[test]
    fn each_device_says_what_it_is() {
        let mut key = event(SDL_EVENT_KEY_DOWN);
        let global = if cfg!(target_os = "tvos") {
            InputSource::Remote
        } else {
            InputSource::Keyboard
        };
        assert_eq!(of(&key, sony), Some(global));
        key.key.which = SDL_KeyboardID(1);
        assert_eq!(of(&key, sony), Some(InputSource::Keyboard));
        assert_eq!(
            of(&event(SDL_EVENT_MOUSE_BUTTON_DOWN), sony),
            Some(InputSource::None)
        );
        assert_eq!(
            of(&event(SDL_EVENT_MOUSE_WHEEL), sony),
            Some(InputSource::None)
        );
        assert_eq!(
            of(&event(SDL_EVENT_GAMEPAD_BUTTON_DOWN), sony),
            Some(InputSource::Pad(Style::PlayStation))
        );
        assert_eq!(
            of(&event(SDL_EVENT_WINDOW_RESIZED), sony),
            None,
            "a window event says nothing"
        );
    }

    #[test]
    fn a_mouse_that_did_not_move_says_nothing() {
        let mut still = event(SDL_EVENT_MOUSE_MOTION);
        assert_eq!(of(&still, sony), None);
        still.motion.xrel = 3.0;
        assert_eq!(of(&still, sony), Some(InputSource::None));
    }

    #[test]
    fn a_device_with_no_stick_is_no_pad() {
        assert_eq!(of(&event(SDL_EVENT_GAMEPAD_BUTTON_DOWN), no_stick), None);
    }

    #[test]
    fn a_drifting_stick_says_nothing() {
        let mut stick = event(SDL_EVENT_GAMEPAD_AXIS_MOTION);
        stick.gaxis.axis = SDL_GAMEPAD_AXIS_LEFTX.0 as u8;
        stick.gaxis.value = 9000;
        assert_eq!(of(&stick, sony), None, "at rest it drifts");
        stick.gaxis.value = -30000;
        assert_eq!(of(&stick, sony), Some(InputSource::Pad(Style::PlayStation)));
        stick.gaxis.axis = SDL_GAMEPAD_AXIS_LEFT_TRIGGER.0 as u8;
        assert_eq!(of(&stick, sony), None, "a trigger moves no focus");
    }

    #[test]
    fn the_hints_name_what_the_buttons_really_do() {
        let word = |pieces: Vec<Piece>| match pieces.as_slice() {
            [Piece::Face(name)] => (*name).to_owned(),
            other => panic!("one face button: {other:?}"),
        };
        assert_eq!(word(InputSource::Pad(Style::Xbox).go(false)), "A");
        assert_eq!(word(InputSource::Pad(Style::Xbox).more(false)), "Y");
        assert_eq!(
            word(InputSource::Pad(Style::Xbox).go(true)),
            "B",
            "the Nintendo layout setting trades them"
        );
        assert_eq!(
            glyphs::spoken(&InputSource::Keyboard.go(false)),
            if cfg!(any(
                target_os = "macos",
                target_os = "ios",
                target_os = "tvos"
            )) {
                "Return"
            } else {
                "Enter"
            }
        );
        assert_eq!(glyphs::spoken(&InputSource::Keyboard.more(false)), "F");
        assert!(InputSource::None.go(false).is_empty() && InputSource::None.more(false).is_empty());
    }
}
