//! What the window's text view does with the menu bar's actions: the rules,
//! with no AppKit in them. The macOS view (`text_view`) applies them.
//!
//! The Edit menu's items, the app's own items and the Window menu's
//! Minimize and Close, and AppKit's Enter Full Screen, have no target, so
//! AppKit sends their actions along the responder chain to the key
//! window's first responder, the text view ([`MenuAction`]). The view:
//! - **validates** an item from what it already holds, with no snapshot
//!   taken ([`enabled`]): Undo and Redo by the window's undo history, Cut
//!   and Copy by the mode and the field's selection, an app's item unless
//!   the window disabled it or a typed key is matched whose chord a text
//!   field keeps while it has the focus ([`types_in_text`]), and the window's
//!   items by the window's own answer. While it offers a key-down to the
//!   menu itself, the items it can check again as they run answer yes, so
//!   the menu takes their chords;
//! - **acts** ([`act`]) after the latest snapshot: a command goes down the
//!   window's channel, after the composition is committed for Cut, Paste
//!   and Select All; what cannot be done beeps (Cut and Copy in a password
//!   field, a window that cannot do what its item asks), and a shut view
//!   does nothing;
//! - **offers** a key-down with Command held to the menu itself when its
//!   window is key ([`offers`]), so it knows the chords the menu took and
//!   drops their key-ups and repeats.

use kui_types::{Command, CommandId, ImeMode};

/// An action the text view answers for the menu bar, by its selector.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuAction {
    /// `undo:`.
    Undo,
    /// `redo:`.
    Redo,
    /// `cut:`.
    Cut,
    /// `copy:`.
    Copy,
    /// `paste:`.
    Paste,
    /// `selectAll:`.
    SelectAll,
    /// `kuiCommand:`: one of the app's own items, named by its tag.
    App,
    /// `performMiniaturize:`, passed to the window.
    Minimize,
    /// `performClose:`, passed to the window.
    Close,
    /// `toggleFullScreen:`, passed to the window.
    FullScreen,
}

impl MenuAction {
    /// The action `selector` names (its name with the colon), if the view
    /// answers it.
    pub fn of_selector(selector: &[u8]) -> Option<Self> {
        Some(match selector {
            b"undo:" => Self::Undo,
            b"redo:" => Self::Redo,
            b"cut:" => Self::Cut,
            b"copy:" => Self::Copy,
            b"paste:" => Self::Paste,
            b"selectAll:" => Self::SelectAll,
            b"kuiCommand:" => Self::App,
            b"performMiniaturize:" => Self::Minimize,
            b"performClose:" => Self::Close,
            b"toggleFullScreen:" => Self::FullScreen,
            _ => return None,
        })
    }

    /// The Edit command it sends; none for an app's item, which names its
    /// own, and for the window's actions.
    pub const fn edit_command(self) -> Option<Command> {
        Some(match self {
            Self::Undo => Command::Undo,
            Self::Redo => Command::Redo,
            Self::Cut => Command::Cut,
            Self::Copy => Command::Copy,
            Self::Paste => Command::Paste,
            Self::SelectAll => Command::SelectAll,
            Self::App | Self::Minimize | Self::Close | Self::FullScreen => return None,
        })
    }

    /// The window's own action, which the view passes on to it.
    pub const fn is_window(self) -> bool {
        matches!(self, Self::Minimize | Self::Close | Self::FullScreen)
    }

    /// It edits the text around the selection, so a composition is
    /// committed before it: Cut, Paste and Select All. Copy and an app's
    /// item change no text. Undo and Redo leave a composition alone: a
    /// composition is not in a field's history until it is committed, so a
    /// field with marked text takes Undo and Redo and changes nothing, and
    /// ending the composition here would only lose it.
    pub const fn commits(self) -> bool {
        matches!(self, Self::Cut | Self::Paste | Self::SelectAll)
    }
}

/// What the view holds as AppKit asks whether an item is enabled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ItemState {
    /// The mode in force.
    pub mode: ImeMode,
    /// The view is shut (its window is closing).
    pub shut: bool,
    /// The field's selection, as the view predicts it, is not empty.
    pub selection: bool,
    /// The view is offering a key-down to the menu ([`offers`]).
    pub offering: bool,
    /// A typed key is being matched, and the item's chord is one a text
    /// field keeps ([`types_in_text`]).
    pub text_chord: bool,
    /// The window's own answer, for the window's actions.
    pub window: bool,
    /// The window has not disabled the app's item: its enabled bit.
    pub app_enabled: bool,
    /// The window's undo history holds what the item asks: something to
    /// undo for Undo, to redo for Redo (the enabled bits the window
    /// publishes with its menu titles). Read for Undo and Redo only.
    pub history: bool,
}

/// Whether the item that sends `action` is enabled in `state`.
///
/// - Undo and Redo: by the window's history, so the menu at rest shows
///   exactly what can be undone; yes while the view offers a key-down,
///   since the bits the view holds lag the UI thread's (a Cmd-Z typed
///   right after an edit still reaches the window, whose thread beeps
///   when nothing can be undone).
/// - Paste and Select All: always (Paste does not ask the
///   pasteboard, which would cost a round trip at each menu open).
/// - Cut and Copy: with no text focus, since a list still copies; in a
///   field while its selection is not empty; never in a password field.
///   While the view offers a key-down they answer yes in a field, since the
///   selection the view holds lags the UI thread's (a selection made with
///   Shift and an arrow reaches it only as the UI thread publishes), and
///   yes in a password field, whose action then beeps.
/// - An app's item: unless the window disabled it, or a typed key is matched
///   whose chord a text field keeps, and a field has the focus, offered or
///   not, so the chord reaches the window as a key (the field's, or a
///   hotkey's). An open menu shows the item as the window has it, and a
///   click runs it, field or not.
/// - The window's actions: by the window's answer; yes while offering, and
///   the action asks the window again.
/// - Nothing while the view is shut.
pub const fn enabled(action: MenuAction, state: ItemState) -> bool {
    if state.shut {
        return false;
    }
    let text = !matches!(state.mode, ImeMode::Disabled);
    match action {
        MenuAction::Undo | MenuAction::Redo => state.offering || state.history,
        MenuAction::Paste | MenuAction::SelectAll => true,
        MenuAction::Cut | MenuAction::Copy => match state.mode {
            ImeMode::Disabled => true,
            ImeMode::Password => state.offering,
            _ => state.offering || state.selection,
        },
        MenuAction::App => state.app_enabled && !(text && state.text_chord),
        MenuAction::Minimize | MenuAction::Close | MenuAction::FullScreen => {
            state.offering || state.window
        }
    }
}

/// What the view holds as an action runs, after the latest snapshot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ActState {
    /// The mode in force.
    pub mode: ImeMode,
    /// The view is shut.
    pub shut: bool,
    /// The view holds marked text.
    pub marked: bool,
    /// The input context has an event: the view does not call it.
    pub handling: bool,
    /// A repeat of a held chord raised the action.
    pub repeat: bool,
    /// The app's item the sender names: an item of the bar that sends
    /// `kuiCommand:`, by its tag, while the window has it enabled; `None`
    /// for a sender that is no item of the bar, and for an item the window
    /// disabled after the menu validated it (a menu left open across the
    /// change).
    pub app: Option<CommandId>,
    /// The window can do what its item asks.
    pub window: bool,
}

/// What the view does for an action ([`act`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Act {
    /// Nothing: the view is shut, an app's action came from no item of the
    /// bar or from an item the window disabled, or a held chord repeated an
    /// app's item.
    Nothing,
    /// Beep: what the item asks cannot be done.
    Refuse,
    /// Send `command` down the window's channel, after committing the
    /// composition when `commit`.
    Send {
        /// The command.
        command: Command,
        /// Commit the composition first: discard the input context's marked
        /// text, then send an unmark that continues the composition.
        commit: bool,
    },
    /// Pass the action on to the window.
    Window,
}

/// What the view does for `action` in `state`.
///
/// A composition is committed only by an action that edits
/// ([`MenuAction::commits`]), and never while the input context has an
/// event, which the view never calls into: the UI thread then ends the
/// composition itself as the command reaches the field. An app's item
/// sends one command per press: a held chord's repeats send nothing, so a
/// held shortcut never repeats an app's action (an order, a delete), and a
/// press that began as typing in a field never runs one after the focus
/// leaves the field. The Edit and window items repeat, as AppKit's do.
pub const fn act(action: MenuAction, state: ActState) -> Act {
    if state.shut {
        return Act::Nothing;
    }
    match action {
        MenuAction::Cut | MenuAction::Copy if matches!(state.mode, ImeMode::Password) => {
            Act::Refuse
        }
        MenuAction::App if state.repeat => Act::Nothing,
        MenuAction::App => match state.app {
            Some(id) => Act::Send {
                command: Command::App(id),
                commit: false,
            },
            None => Act::Nothing,
        },
        MenuAction::Minimize | MenuAction::Close | MenuAction::FullScreen => {
            if state.window {
                Act::Window
            } else {
                Act::Refuse
            }
        }
        _ => match action.edit_command() {
            Some(command) => Act::Send {
                command,
                commit: action.commits() && state.marked && !state.handling,
            },
            None => Act::Nothing,
        },
    }
}

/// What the view holds as a key-down reaches `performKeyEquivalent:`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OfferState {
    /// Command is held: every chord the bar holds has it.
    pub command: bool,
    /// The view's window is key: a key panel's field editor keeps its own
    /// Copy and Paste.
    pub window_key: bool,
    /// An offer is in progress: no offer inside an offer.
    pub offering: bool,
    /// The view is shut.
    pub shut: bool,
}

/// Whether the view offers a key-down to the menu itself.
///
/// Only one with Command held, in a key window, outside an offer, while
/// the view is not shut ([`OfferState`]).
pub const fn offers(state: OfferState) -> bool {
    state.command && state.window_key && !state.offering && !state.shut
}

/// Whether an item's chord is one a text field with the focus keeps.
///
/// The chord is its key equivalent `key` (one UTF-16 unit, as AppKit
/// spells it) with `command`, `option` and `control` as its mask holds
/// them. A field types Command with Delete (delete to the line's start) or
/// with an arrow (to the line's or the text's ends), with or without Shift
/// (extending the selection): AppKit's standard key bindings give these
/// the editing actions a field reads. Command with Return is kept for a
/// text of several lines; a field of one line does nothing with it. The keys
/// are AppKit's
/// `NSBackspaceCharacter`, Return and `NSUpArrowFunctionKey` to
/// `NSRightArrowFunctionKey`, the same on every layout.
pub const fn types_in_text(key: u16, command: bool, option: bool, control: bool) -> bool {
    matches!(key, 0x08 | 0x0D | 0xF700..=0xF703) && command && !option && !control
}

#[cfg(test)]
mod tests {
    use super::*;

    use ImeMode::{Disabled, Password, Text};
    use MenuAction::{App, Close, Copy, Cut, FullScreen, Minimize, Paste, Redo, SelectAll, Undo};

    const ALL: [MenuAction; 10] = [
        Undo, Redo, Cut, Copy, Paste, SelectAll, App, Minimize, Close, FullScreen,
    ];

    const fn item(mode: ImeMode) -> ItemState {
        ItemState {
            mode,
            shut: false,
            selection: false,
            offering: false,
            text_chord: false,
            window: false,
            app_enabled: true,
            history: true,
        }
    }

    const fn acting(mode: ImeMode) -> ActState {
        ActState {
            mode,
            shut: false,
            marked: false,
            handling: false,
            repeat: false,
            app: Some(CommandId(4)),
            window: true,
        }
    }

    /// Each selector names its action, and no other does.
    #[test]
    fn each_selector_names_its_action() {
        let names = [
            "undo:",
            "redo:",
            "cut:",
            "copy:",
            "paste:",
            "selectAll:",
            "kuiCommand:",
            "performMiniaturize:",
            "performClose:",
            "toggleFullScreen:",
        ];
        for (name, action) in names.into_iter().zip(ALL) {
            assert_eq!(MenuAction::of_selector(name.as_bytes()), Some(action));
        }
        for other in ["undo", "performZoom:", "delete:", "hide:", "terminate:", ""] {
            assert_eq!(MenuAction::of_selector(other.as_bytes()), None, "{other}");
        }
    }

    /// With no text focus every Edit item is enabled; in a field Cut and
    /// Copy follow the selection; in a password field they are greyed; the
    /// rest stay enabled.
    #[test]
    fn edit_items_follow_the_mode_and_the_selection() {
        for action in [Undo, Redo, Paste, SelectAll] {
            for mode in [Disabled, Text, Password] {
                assert!(enabled(action, item(mode)), "{action:?} {mode:?}");
            }
        }
        for action in [Cut, Copy] {
            assert!(enabled(action, item(Disabled)), "{action:?}: a list copies");
            assert!(!enabled(action, item(Text)), "{action:?}: nothing selected");
            let selected = ItemState {
                selection: true,
                ..item(Text)
            };
            assert!(enabled(action, selected), "{action:?}: a selection");
            let password = ItemState {
                selection: true,
                ..item(Password)
            };
            assert!(!enabled(action, password), "{action:?}: a password");
        }
    }

    /// Undo and Redo follow the window's history at rest, and answer yes
    /// while the view offers a key-down whatever it says (fail-open: the
    /// bits lag the UI thread's); Paste and Select All read no history.
    #[test]
    fn undo_and_redo_follow_the_history() {
        for mode in [Disabled, Text, Password] {
            let none = ItemState {
                history: false,
                ..item(mode)
            };
            for action in [Undo, Redo] {
                assert!(
                    !enabled(action, none),
                    "{action:?} {mode:?}: greyed at rest"
                );
                assert!(
                    enabled(action, item(mode)),
                    "{action:?} {mode:?}: a history"
                );
                let offered = ItemState {
                    offering: true,
                    ..none
                };
                assert!(enabled(action, offered), "{action:?} {mode:?}: fail-open");
                let shut = ItemState {
                    shut: true,
                    ..offered
                };
                assert!(!enabled(action, shut), "{action:?} {mode:?}: shut");
            }
            for action in [Paste, SelectAll] {
                assert!(
                    enabled(action, none),
                    "{action:?} {mode:?}: no history read"
                );
            }
        }
    }

    /// While the view offers a key-down, Cut and Copy answer yes in a field
    /// with nothing selected as it knows (the key path fails open) and in a
    /// password field (the action beeps); an app's text chord stays refused
    /// in a field.
    #[test]
    fn an_offer_takes_every_chord_but_a_fields_text_chords() {
        for mode in [Disabled, Text, Password] {
            let offered = ItemState {
                offering: true,
                ..item(mode)
            };
            for action in ALL {
                let refused = action == App && mode != Disabled;
                let chord = ItemState {
                    text_chord: true,
                    ..offered
                };
                assert_eq!(enabled(action, chord), !refused, "{action:?} {mode:?}");
                assert!(enabled(action, offered), "{action:?} {mode:?}");
            }
        }
    }

    /// An app's item whose chord a text field keeps is refused while a
    /// field, plain or a password's, has the focus, and enabled with no
    /// text focus; one with any other chord is always enabled.
    #[test]
    fn an_apps_text_chord_is_refused_only_with_text_focus() {
        let chord = |mode| ItemState {
            text_chord: true,
            ..item(mode)
        };
        assert!(enabled(App, chord(Disabled)));
        assert!(!enabled(App, chord(Text)));
        assert!(!enabled(App, chord(Password)));
        for mode in [Disabled, Text, Password] {
            assert!(enabled(App, item(mode)), "the control: {mode:?}");
        }
    }

    /// An app's item the window disabled is refused in every mode, offered
    /// or not, so its typed chord goes on to the window as a key; the bit
    /// is the app's alone, so no other item reads it.
    #[test]
    fn an_apps_disabled_item_is_refused() {
        for mode in [Disabled, Text, Password] {
            for offering in [false, true] {
                let disabled = ItemState {
                    app_enabled: false,
                    offering,
                    ..item(mode)
                };
                assert!(!enabled(App, disabled), "{mode:?} {offering}");
                let enabled_again = ItemState {
                    app_enabled: true,
                    ..disabled
                };
                assert!(enabled(App, enabled_again), "{mode:?} {offering}");
                for action in [Undo, Redo, Paste, SelectAll] {
                    assert!(enabled(action, disabled), "{action:?} {mode:?}");
                }
            }
        }
    }

    /// The window's items take the window's answer, and yes while offered;
    /// a shut view enables nothing, offered or not.
    #[test]
    fn window_items_follow_the_window_and_a_shut_view_enables_nothing() {
        for action in [Minimize, Close, FullScreen] {
            assert!(!enabled(action, item(Disabled)), "{action:?}");
            let window = ItemState {
                window: true,
                ..item(Text)
            };
            assert!(enabled(action, window), "{action:?}");
        }
        for action in ALL {
            let shut = ItemState {
                shut: true,
                offering: true,
                selection: true,
                window: true,
                ..item(Disabled)
            };
            assert!(!enabled(action, shut), "{action:?}");
        }
    }

    /// Each Edit action sends its command; Cut, Paste and Select All commit
    /// a composition first, unless the input context has an event; Undo,
    /// Redo, Copy and an app's item leave it alone.
    #[test]
    fn edit_actions_send_their_command_and_commit_only_when_they_edit() {
        let commands = [
            (Undo, Command::Undo, false),
            (Redo, Command::Redo, false),
            (Cut, Command::Cut, true),
            (Copy, Command::Copy, false),
            (Paste, Command::Paste, true),
            (SelectAll, Command::SelectAll, true),
        ];
        for (action, command, commits) in commands {
            let marked = ActState {
                marked: true,
                ..acting(Text)
            };
            assert_eq!(
                act(action, marked),
                Act::Send {
                    command,
                    commit: commits
                },
                "{action:?}"
            );
            let unmarked = acting(Text);
            assert_eq!(
                act(action, unmarked),
                Act::Send {
                    command,
                    commit: false
                },
                "{action:?}: nothing marked"
            );
            let handling = ActState {
                handling: true,
                ..marked
            };
            assert_eq!(
                act(action, handling),
                Act::Send {
                    command,
                    commit: false
                },
                "{action:?}: inside the input context's event"
            );
        }
        let marked = ActState {
            marked: true,
            ..acting(Text)
        };
        assert_eq!(
            act(App, marked),
            Act::Send {
                command: Command::App(CommandId(4)),
                commit: false
            }
        );
    }

    /// Cut and Copy beep in a password field and leave its composition
    /// alone; Paste and the rest go on there.
    #[test]
    fn a_password_field_refuses_cut_and_copy() {
        let password = ActState {
            marked: true,
            ..acting(Password)
        };
        assert_eq!(act(Cut, password), Act::Refuse);
        assert_eq!(act(Copy, password), Act::Refuse);
        assert_eq!(
            act(Paste, password),
            Act::Send {
                command: Command::Paste,
                commit: true
            }
        );
        assert_eq!(
            act(Copy, acting(Disabled)),
            Act::Send {
                command: Command::Copy,
                commit: false
            },
            "the control: a list copies"
        );
    }

    /// An app's action from no item of the bar, and any action of a shut
    /// view, does nothing; a window's action goes to a window that can do
    /// it and beeps otherwise.
    #[test]
    fn no_item_a_shut_view_and_a_window_that_cannot_act() {
        let no_item = ActState {
            app: None,
            ..acting(Text)
        };
        assert_eq!(act(App, no_item), Act::Nothing);
        for action in ALL {
            let shut = ActState {
                shut: true,
                ..acting(Text)
            };
            assert_eq!(act(action, shut), Act::Nothing, "{action:?}");
        }
        for action in [Minimize, Close, FullScreen] {
            assert_eq!(act(action, acting(Text)), Act::Window, "{action:?}");
            let cannot = ActState {
                window: false,
                ..acting(Disabled)
            };
            assert_eq!(act(action, cannot), Act::Refuse, "{action:?}");
        }
    }

    /// A held chord's repeat sends nothing for an app's item, in any mode,
    /// and repeats every Edit and window action.
    #[test]
    fn an_apps_item_runs_once_per_press() {
        for mode in [Disabled, Text, Password] {
            let repeat = ActState {
                repeat: true,
                ..acting(mode)
            };
            assert_eq!(act(App, repeat), Act::Nothing, "{mode:?}");
            for action in ALL {
                if action != App {
                    let press = act(action, acting(mode));
                    assert_eq!(act(action, repeat), press, "{mode:?} {action:?}");
                }
            }
        }
        // The control: a press sends.
        assert_eq!(
            act(App, acting(Text)),
            Act::Send {
                command: Command::App(CommandId(4)),
                commit: false
            }
        );
    }

    /// A key-down is offered only with Command held, in a key window, with
    /// no offer in progress, by a view that is not shut.
    #[test]
    fn only_a_command_chord_in_the_key_window_is_offered() {
        let chord = OfferState {
            command: true,
            window_key: true,
            offering: false,
            shut: false,
        };
        assert!(offers(chord));
        let typing = OfferState {
            command: false,
            ..chord
        };
        assert!(!offers(typing), "typing pays nothing");
        let panel = OfferState {
            window_key: false,
            ..chord
        };
        assert!(!offers(panel), "a key panel's");
        let nested = OfferState {
            offering: true,
            ..chord
        };
        assert!(!offers(nested), "no re-entry");
        let shut = OfferState {
            shut: true,
            ..chord
        };
        assert!(!offers(shut), "shut");
    }

    /// Command with Delete, Return or an arrow, Shift or not, is a text
    /// chord; with Option or Control, without Command, or another key, it is
    /// not.
    #[test]
    fn text_chords_are_command_with_delete_return_or_an_arrow() {
        for key in [0x08, 0x0D, 0xF700, 0xF701, 0xF702, 0xF703] {
            assert!(types_in_text(key, true, false, false), "{key:#x}");
            assert!(!types_in_text(key, false, false, false), "{key:#x}");
            assert!(!types_in_text(key, true, true, false), "{key:#x} Option");
            assert!(!types_in_text(key, true, false, true), "{key:#x} Control");
        }
        // Forward Delete, Home, the keypad's Enter, a letter.
        for key in [0xF728, 0xF729, 0x03, u16::from(b'k'), 0x7F] {
            assert!(!types_in_text(key, true, false, false), "{key:#x}");
        }
    }
}
