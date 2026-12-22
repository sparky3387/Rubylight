//! Exercise the live drawer over a synthetic stream. Only the effects that need a session
//! (the clipboard, commands, shortcuts and exits) stop at the test boundary.

use super::*;
use center::DrawerTab;
use egui::{Event, Key, Modifiers, accesskit};
use nightjar_policy::stream_menu::{Buttons, Hotkey};
use pages::{Choice, Controls};
use session_page::HostExit;
use stream_menu::{Chosen, Leave, Page};

const LONG: &str =
    "Restore the living room display layout and switch the game back to the main monitor";

struct Menu {
    ctx: egui::Context,
    overlay: StreamOverlay,
    swap: bool,
    dock: nightjar_policy::control_center::Dock,
    shortcuts: shortcuts::Shortcuts,
    commands: Vec<String>,
    pending: Option<usize>,
    actions: Vec<Choice>,
    exits: Vec<Leave>,
    tree: Option<accesskit::TreeUpdate>,
}

impl Menu {
    fn new(disconnect_quits: bool) -> Self {
        theme::own_palette();
        shortcuts::isolate_thread_hotkeys_for_test();
        let ctx = egui::Context::default();
        theme::apply(&ctx);
        theme::set_over_video(&ctx, true);
        ctx.enable_accesskit();
        let mut shortcuts = shortcuts::Shortcuts::default();
        shortcuts
            .save(None, "Map", &["M".to_string()], "desktop")
            .unwrap();
        let available = stream_menu::Available {
            shortcuts: true,
            microphone: Some(false),
            quality: true,
            clipboard: true,
            commands: true,
            exits: vec![HostExit::QuitApp],
            ..Default::default()
        };
        let buttons = Buttons::from([
            (Hotkey::Y, "disconnect".into()),
            (Hotkey::X, "quit_game".into()),
            (Hotkey::Lb, "clipboard_send".into()),
            (Hotkey::Rb, "server_commands".into()),
        ]);
        let dock = stream_menu::dock(
            &available,
            shortcuts.data.len(),
            &buttons,
            &Gates::default(),
        );
        let mut overlay = StreamOverlay::default();
        overlay.disconnect_quits = disconnect_quits;
        let mut menu = Self {
            ctx,
            overlay,
            swap: false,
            dock,
            shortcuts,
            commands: vec!["Mute".into(), String::new(), LONG.into()],
            pending: None,
            actions: Vec::new(),
            exits: Vec::new(),
            tree: None,
        };
        menu.settle();
        menu
    }

    fn frame(&mut self, events: Vec<Event>) {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1280.0, 720.0),
            )),
            events,
            ..Default::default()
        };
        let overlay = &mut self.overlay;
        let mut output = self.ctx.run_ui(input, |ui| {
            let frame = center::Frame {
                title: overlay.menu.title(overlay.disconnect_quits),
                line: "Demo",
                telemetry_dot: None,
                surface: surface(ui.ctx()),
                input: overlay.input,
                sub_page: overlay.menu.page != Page::Grid,
            };
            let leave = drawer(
                ui.ctx(),
                &self.dock,
                &frame,
                &mut overlay.menu,
                self.swap,
                overlay.disconnect_quits,
                |ui, input| {
                    let choice = Controls {
                        platform: nightjar_policy::http::HostPlatform::Windows,
                        shortcuts: &mut self.shortcuts,
                        commands: &self.commands,
                        pending_command: &mut self.pending,
                        command_focus: &mut overlay.command_focus,
                    }
                    .page(ui, input);
                    match choice {
                        Choice::Stay => {}
                        Choice::Open(next) => return Some(next),
                        action => self.actions.push(action),
                    }
                    None
                },
            );
            self.exits.extend(leave);
        });
        output.textures_delta.clear();
        self.tree = output.platform_output.accesskit_update;
    }

    fn settle(&mut self) {
        for _ in 0..4 {
            self.frame(Vec::new());
        }
    }

    fn node(&self, label: &str) -> &(accesskit::NodeId, accesskit::Node) {
        let tree = self.tree.as_ref().unwrap();
        tree.nodes
            .iter()
            .find(|(_, n)| {
                n.label().is_some_and(|s| {
                    s == label
                        || s.strip_prefix(label)
                            .is_some_and(|tail| tail.starts_with(", "))
                })
            })
            .unwrap_or_else(|| {
                panic!(
                    "missing {label} in {:?}",
                    tree.nodes
                        .iter()
                        .filter_map(|(_, n)| n.label())
                        .collect::<Vec<_>>()
                )
            })
    }

    #[track_caller]
    fn focus(&self, label: &str) {
        let tree = self.tree.as_ref().unwrap();
        let actual = tree
            .nodes
            .iter()
            .find(|(id, _)| *id == tree.focus)
            .and_then(|(_, n)| n.label());
        assert_eq!(
            tree.focus,
            self.node(label).0,
            "expected {label} to have focus, got {actual:?}"
        );
    }

    fn click(&mut self, label: &str) {
        let bounds = self.node(label).1.bounds().unwrap();
        let pos = egui::pos2(
            (bounds.x0 + bounds.x1) as f32 * 0.5,
            (bounds.y0 + bounds.y1) as f32 * 0.5,
        );
        self.overlay.input = input_source::InputSource::None;
        self.frame(vec![Event::PointerMoved(pos)]);
        for pressed in [true, false] {
            self.frame(vec![Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            }]);
        }
        self.settle();
    }

    fn key(&mut self, key: Key, mods: Modifiers) {
        self.overlay.input = input_source::InputSource::Keyboard;
        self.frame(
            gui::tap(key)
                .into_iter()
                .map(|mut event| {
                    if let Event::Key { modifiers, .. } = &mut event {
                        *modifiers = mods;
                    }
                    event
                })
                .collect(),
        );
        self.settle();
    }

    fn handle_back(&mut self, event: &SDL_Event) -> bool {
        self.overlay.input = input_source::of(event, |_| Some(SDL_GAMEPAD_TYPE_XBOXONE)).unwrap();
        let back = overlay::menu_back(event, self.swap);
        let step = menu_step(
            None,
            back,
            false,
            false,
            false,
            self.overlay.menu.page != Page::Grid,
        );
        if step == MenuStep::Pass {
            return false;
        }
        assert_eq!(step, MenuStep::ClosePage);
        self.overlay
            .menu
            .back_from_page(&self.ctx, &mut self.pending);
        self.settle();
        true
    }

    fn escape(&mut self) {
        let mut event = SDL_Event::default();
        event.key.r#type = SDL_EVENT_KEY_DOWN;
        event.key.which = SDL_KeyboardID(1);
        event.key.down = true;
        event.key.scancode = SDL_SCANCODE_ESCAPE;
        assert!(self.handle_back(&event));
    }

    fn button(&mut self, button: SDL_GamepadButton) {
        let mut event = SDL_Event::default();
        event.gbutton.r#type = SDL_EVENT_GAMEPAD_BUTTON_DOWN;
        event.gbutton.down = true;
        event.gbutton.button = button.0 as u8;
        if self.handle_back(&event) {
            return;
        }
        assert!(self.overlay.menu.button(button));
        self.settle();
    }

    fn access(&mut self, label: &str, action: accesskit::Action) {
        let target_node = self.node(label).0;
        self.frame(vec![Event::AccessKitActionRequest(
            accesskit::ActionRequest {
                action,
                target_tree: accesskit::TreeId::ROOT,
                target_node,
                data: None,
            },
        )]);
        self.settle();
    }
}

#[test]
fn keyboard_pointer_and_accessibility_reach_both_clipboard_directions() {
    let mut menu = Menu::new(false);
    menu.focus("Overlay");
    menu.key(Key::Tab, Modifiers::CTRL);
    assert_eq!(menu.overlay.menu.center.tab, DrawerTab::Picture);
    menu.key(Key::Tab, Modifiers::CTRL);
    assert_eq!(menu.overlay.menu.center.tab, DrawerTab::Audio);
    menu.focus("Microphone");
    menu.click("Controls & PC");
    assert_eq!(menu.overlay.menu.center.tab, DrawerTab::ControlsPc);
    menu.click("Send clipboard");
    menu.access("Get clipboard", accesskit::Action::Focus);
    menu.focus("Get clipboard");
    menu.access("Get clipboard", accesskit::Action::Click);
    assert!(
        matches!(
            menu.actions.as_slice(),
            [
                Choice::Card(Chosen::Tile("clipboard_send")),
                Choice::Card(Chosen::Tile("clipboard_receive"))
            ]
        ),
        "{:?}",
        menu.actions
    );
    menu.key(Key::Tab, Modifiers::CTRL | Modifiers::SHIFT);
    assert_eq!(menu.overlay.menu.center.tab, DrawerTab::Audio);
    assert!(menu.exits.is_empty());
}

#[test]
fn controller_commands_cancel_back_and_restore_the_chosen_row() {
    let mut menu = Menu::new(false);
    menu.button(SDL_GAMEPAD_BUTTON_RIGHT_SHOULDER);
    assert_eq!(menu.overlay.menu.center.tab, DrawerTab::ControlsPc);
    assert_eq!(menu.overlay.menu.page, Page::Commands);
    assert_eq!(menu.node("Back").1.label(), Some("Back, B"));
    menu.focus("Mute");
    menu.key(Key::ArrowDown, Modifiers::NONE);
    menu.focus(LONG);
    menu.key(Key::Enter, Modifiers::NONE);
    assert_eq!(menu.pending, Some(2));
    menu.focus("Cancel");
    menu.key(Key::Enter, Modifiers::NONE);
    assert!(menu.pending.is_none());
    menu.focus(LONG);
    menu.click(LONG);
    assert_eq!(menu.node("Back").1.label(), Some("Back"));
    menu.escape();
    menu.focus(LONG);
    menu.click("Mute");
    menu.click("Back");
    menu.focus("Mute");
    menu.button(SDL_GAMEPAD_BUTTON_BACK);
    menu.focus("PC commands");
    assert!(menu.actions.is_empty() && menu.exits.is_empty());
}

#[test]
fn cancelling_a_nested_exit_keeps_the_command_question_and_its_original_index() {
    let mut menu = Menu::new(true);
    menu.click("Controls & PC");
    menu.click("PC commands");
    menu.click(LONG);
    menu.click("Leave and quit");
    menu.focus("Cancel");
    menu.click("Cancel");
    assert!(menu.actions.is_empty() && menu.exits.is_empty());
    assert_eq!(menu.pending, Some(2));
    menu.focus("Cancel");
    for label in ["Cancel", "Run command"] {
        let rect = menu.node(label).1.bounds().unwrap();
        assert!(rect.y1 - rect.y0 >= 48.0);
    }
    menu.click("Run command");
    assert!(matches!(menu.actions.as_slice(), [Choice::Run(2)]));
    assert!(menu.pending.is_none());
    menu.focus(LONG);
    menu.escape();
    menu.focus("PC commands");
}

#[test]
fn clicking_shortcuts_then_escape_or_back_restores_the_card() {
    let mut menu = Menu::new(false);
    menu.click("Shortcuts");
    menu.focus("Map");
    menu.escape();
    menu.focus("Shortcuts");
    menu.key(Key::Enter, Modifiers::NONE);
    menu.click("Back");
    menu.focus("Shortcuts");
    assert!(menu.actions.is_empty() && menu.exits.is_empty());
}

#[test]
fn ordinary_disconnect_is_direct_but_quit_requires_an_explicit_confirmation() {
    let mut menu = Menu::new(false);
    menu.click("Disconnect");
    assert_eq!(menu.exits, [Leave::Disconnect]);
    let mut menu = Menu::new(false);
    menu.click("Quit game");
    menu.focus("Cancel");
    menu.key(Key::Enter, Modifiers::NONE);
    assert!(menu.exits.is_empty());
    assert_eq!(menu.overlay.menu.page, Page::Grid);
    menu.button(SDL_GAMEPAD_BUTTON_WEST);
    menu.focus("Cancel");
    menu.key(Key::ArrowRight, Modifiers::NONE);
    menu.focus("Quit game");
    menu.key(Key::Enter, Modifiers::NONE);
    assert_eq!(menu.exits, [Leave::Exit(HostExit::QuitApp)]);
}

#[test]
fn controller_disconnect_and_quit_on_leave_never_bypass_cancel() {
    for auto_quit in [false, true] {
        let mut menu = Menu::new(auto_quit);
        if auto_quit {
            let labels = menu
                .tree
                .as_ref()
                .unwrap()
                .nodes
                .iter()
                .filter_map(|(_, n)| n.label());
            let exits: Vec<_> = labels
                .filter_map(|label| {
                    let name = label.split(", ").next()?;
                    matches!(name, "Disconnect" | "Quit game" | "Leave and quit").then_some(name)
                })
                .collect();
            assert_eq!(exits, ["Leave and quit"]);
            // A separately assigned Quit button is still bound, and still asks first.
            menu.button(SDL_GAMEPAD_BUTTON_WEST);
            menu.focus("Cancel");
            menu.escape();
            assert!(menu.exits.is_empty());
        }
        menu.button(SDL_GAMEPAD_BUTTON_NORTH);
        assert_eq!(
            menu.overlay.menu.title(auto_quit),
            if auto_quit {
                "Leave and quit"
            } else {
                "Disconnect"
            }
        );
        menu.focus("Cancel");
        menu.button(SDL_GAMEPAD_BUTTON_EAST);
        menu.focus("Overlay");
        if auto_quit {
            menu.click("Leave and quit");
        } else {
            menu.button(SDL_GAMEPAD_BUTTON_NORTH);
        }
        menu.focus("Cancel");
        menu.key(Key::Tab, Modifiers::CTRL);
        assert_eq!(menu.overlay.menu.page, Page::ConfirmDisconnect);
        menu.click("Cancel");
        assert_eq!(menu.overlay.menu.page, Page::Grid);
        assert!(menu.exits.is_empty());
        menu.button(SDL_GAMEPAD_BUTTON_NORTH);
        menu.focus("Cancel");
        menu.access(
            if auto_quit {
                "Leave and quit"
            } else {
                "Disconnect"
            },
            accesskit::Action::Click,
        );
        assert_eq!(menu.exits, [Leave::Disconnect]);
    }
}

#[test]
fn abandoning_an_exit_keeps_the_unfinished_shortcut() {
    for auto_quit in [false, true] {
        let mut menu = Menu::new(auto_quit);
        menu.click("Shortcuts");
        menu.access("Add shortcut", accesskit::Action::Click);
        assert!(matches!(menu.overlay.menu.page, Page::Editor(_)));
        menu.access("Shortcut name", accesskit::Action::Focus);
        menu.frame(vec![Event::Text("Quick chat".to_owned())]);
        menu.settle();
        let draft = menu.overlay.menu.page.clone();
        assert!(matches!(&draft, Page::Editor(draft) if draft.name == "Quick chat"));
        menu.click(if auto_quit {
            "Leave and quit"
        } else {
            "Quit game"
        });
        menu.focus("Cancel");
        if auto_quit {
            menu.escape();
        } else {
            menu.click("Cancel");
        }
        assert_eq!(menu.overlay.menu.page, draft);
        menu.escape();
        assert_eq!(menu.overlay.menu.page, Page::Shortcuts);
        menu.swap = true;
        menu.button(SDL_GAMEPAD_BUTTON_SOUTH);
        menu.focus("Shortcuts");
        assert!(menu.actions.is_empty() && menu.exits.is_empty());
    }
}

#[test]
fn a_controller_trigger_steps_tabs_and_a_hotkey_selects_the_clipboard_card() {
    let mut menu = Menu::new(false);
    for (value, tab) in [
        (20000, DrawerTab::Picture),
        (32000, DrawerTab::Picture),
        (0, DrawerTab::Picture),
        (17000, DrawerTab::Audio),
    ] {
        menu.overlay.menu.trigger(true, value, false);
        menu.settle();
        assert_eq!(menu.overlay.menu.center.tab, tab);
    }
    menu.button(SDL_GAMEPAD_BUTTON_LEFT_SHOULDER);
    menu.focus("Send clipboard");
    assert!(matches!(
        menu.actions.as_slice(),
        [Choice::Card(Chosen::Tile("clipboard_send"))]
    ));
    menu.click("Return to stream");
    assert_eq!(menu.exits, [Leave::Close]);
}
