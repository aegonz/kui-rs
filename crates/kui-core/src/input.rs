//! Input: the vocabulary, and the queue that coalesces it.
//!
//! [`Pending`] holds a window's pointer and key input, in this crate's own
//! `Copy` vocabulary, from its arrival until the frame's produce point
//! dispatches it ([`crate::phase::Phases::dispatch`]).
//!
//! **The vocabulary.** Positions are logical points from the window's
//! top-left, and each input carries both of the OS's stamps ([`Stamp`]).
//! This crate names no host crate, so whoever implements the host's UI
//! core (kui-app's `CoreWindow`) translates the host's events into
//! [`Input`]. A body receives an [`Event`], whose positions are in its own
//! coordinates, and answers [`Handled`].
//!
//! **Coalescing.** Between two barriers [`Pending`] keeps one move, the
//! newest, and one wheel sum, wherever they fall among each other. A
//! barrier is any other input (a button, a key, a text input, a modifier
//! change, a leave, a cancel, a focus loss), or a wheel of another phase
//! than the
//! sum's. When a barrier closes the span, the move goes first and the
//! wheel sum second, both at the barrier's place, so the wheel is
//! hit-tested at the newest position. A frame therefore dispatches at most
//! one move and one wheel between barriers, each with one hit test.
//!
//! **Sizes.** [`Pending`] holds [`Pending::ENTRIES`] inputs and
//! [`Pending::TEXT`] bytes of text (keys', the text system's and a Paste's)
//! before it allocates. Past them it grows, and counts each growth
//! ([`Pending::growths`]); it keeps what it grew to, so a paste of more
//! than that grows it once, and a later one of that size does not. A
//! Paste's text is at most [`kui_types::PASTE_CEILING`] bytes, so the
//! arena keeps at most what one drain's texts summed to. Text that would
//! take the arena past 4 GB is not kept: its input arrives with no text
//! ([`Pending::dropped`]).

#![forbid(unsafe_code)]

use std::ops::{BitOr, BitOrAssign};
use std::time::Instant;

/// A position; in input, in logical points, right and down. It is
/// kui-types' `Point`, the one the renderer and the host use too. A point
/// from an origin is `point - origin`.
pub use kui_types::Point;

/// Text editing's vocabulary: what an editing key asks of a text field
/// ([`Event::Key`]'s `command`).
pub use kui_types::{
    EditDirection, EditUnit, ImeReplace, ImeSnapshot, ImeSnapshotLocal, TextCommand, TextEntry,
    Utf16Range,
};

/// What a menu item, or its shortcut, asks of a window
/// ([`Input::Command`], [`Event::Command`]).
pub use kui_types::{Command, CommandId};

/// A key with a name ([`Key::Named`]): kui-types' one, which the host's
/// key events and a menu's shortcuts name too.
pub use kui_types::NamedKey;

/// A physical key on the keyboard (USB HID usage, page `0x07`), used for
/// press/release pairing and layout-independent hotkey bindings.
pub use kui_types::KeyCode;

pub use command::text_command;

mod command;

/// An input's two stamps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stamp {
    /// When the input happened: the OS's event time.
    pub os: Instant,
    /// When the host's main thread received it. The latency bars start
    /// here.
    pub received: Instant,
}

impl Stamp {
    /// An input that happened and was received at `at`.
    #[must_use]
    pub const fn at(at: Instant) -> Self {
        Self {
            os: at,
            received: at,
        }
    }
}

/// A pointer button.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Button {
    /// The primary button (left on a right-handed mouse).
    Primary,
    /// The secondary button.
    Secondary,
    /// The middle button.
    Middle,
    /// The back button.
    Back,
    /// The forward button.
    Forward,
    /// Another button, by the OS's number.
    Other(u16),
}

impl Button {
    /// Its bit in a set of held buttons: the [`Button::Other`]s share the
    /// last three, by their number modulo 3.
    pub(crate) const fn bit(self) -> u8 {
        match self {
            Self::Primary => 1,
            Self::Secondary => 1 << 1,
            Self::Middle => 1 << 2,
            Self::Back => 1 << 3,
            Self::Forward => 1 << 4,
            Self::Other(id) => 1 << (5 + id % 3),
        }
    }
}

/// The modifier keys held.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Modifiers(u8);

impl Modifiers {
    /// None held.
    pub const NONE: Self = Self(0);
    /// Shift.
    pub const SHIFT: Self = Self(1);
    /// Control.
    pub const CONTROL: Self = Self(1 << 1);
    /// Alt (Option).
    pub const ALT: Self = Self(1 << 2);
    /// Super (Command).
    pub const SUPER: Self = Self(1 << 3);

    /// Whether every key of `other` is held.
    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    /// Whether none is held.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }
}

impl BitOr for Modifiers {
    type Output = Self;

    fn bitor(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

impl BitOrAssign for Modifiers {
    fn bitor_assign(&mut self, other: Self) {
        self.0 |= other.0;
    }
}

/// Packs the four modifier keys into the low four bits of one word, so a
/// `Latest<Modifiers>` mirror works like any other `Copy` value. It lives here,
/// not in `cells/latest.rs`, because the loom models include that file by path
/// without this module.
impl crate::cells::Word for Modifiers {
    fn to_word(self) -> u64 {
        let mut bits = 0_u64;
        if self.contains(Self::SHIFT) {
            bits |= 1;
        }
        if self.contains(Self::CONTROL) {
            bits |= 1 << 1;
        }
        if self.contains(Self::ALT) {
            bits |= 1 << 2;
        }
        if self.contains(Self::SUPER) {
            bits |= 1 << 3;
        }
        bits
    }

    fn from_word(word: u64) -> Self {
        let mut out = Self::NONE;
        if (word & 1) != 0 {
            out |= Self::SHIFT;
        }
        if (word & (1 << 1)) != 0 {
            out |= Self::CONTROL;
        }
        if (word & (1 << 2)) != 0 {
            out |= Self::ALT;
        }
        if (word & (1 << 3)) != 0 {
            out |= Self::SUPER;
        }
        out
    }
}

/// A logical key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Key {
    /// A key that types a character, as the layout maps it.
    Character(char),
    /// A key with a name.
    Named(NamedKey),
    /// A key the OS did not identify.
    Unidentified,
}

/// Which routing pass delivered an event to a node ([`crate::phase::EventCx::pass`]).
///
/// New passes may be added (for example, a z-first overlay pass), so matches
/// outside this crate require a wildcard arm:
///
/// ```compile_fail,E0004
/// use kui_core::input::Pass;
///
/// fn name(pass: Pass) -> &'static str {
///     match pass {
///         Pass::Route => "route",
///         Pass::Preempt => "preempt",
///         Pass::LastStop => "last",
///         Pass::Direct => "direct",
///     }
/// }
/// ```
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub enum Pass {
    /// The normal key route: `KEYS` captor, focus, `KEYS` ancestors, or key root.
    Route,
    /// To the window's hotkey node (`NodeFlags::HOTKEYS`) before the route,
    /// when `MountSpec::hotkeys_preempt` is true.
    Preempt,
    /// To the window's hotkey node after the route left the input unhandled.
    LastStop,
    /// Directly to a held key's recorded holder (repeats, release, eviction
    /// cancel) or directly to the hotkey node (`Event::Modifiers`).
    Direct,
}

/// Physical keys currently held down in the window ([`crate::phase::EventCx::keys_down`]).
///
/// Lists every active non-modifier press with a known [`KeyCode`] (both handled and
/// unhandled), never modifiers and never blur-swallowed entries. Holds up to 8 keys
/// inline.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct KeysDown {
    codes: [KeyCode; 8],
    len: u8,
}

impl Default for KeysDown {
    fn default() -> Self {
        Self::EMPTY
    }
}

impl KeysDown {
    /// Empty held-key set.
    pub const EMPTY: Self = Self {
        codes: [KeyCode(0); 8],
        len: 0,
    };

    /// Append a held physical key code (bounded to 8 entries).
    pub(crate) const fn push(&mut self, code: KeyCode) {
        if (self.len as usize) < self.codes.len() {
            self.codes[self.len as usize] = code;
            self.len += 1;
        }
    }

    /// Number of physical keys currently down.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.len as usize
    }

    /// Whether no physical keys are currently down.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Whether `code` is currently held down.
    #[must_use]
    pub fn contains(&self, code: KeyCode) -> bool {
        self.codes[..usize::from(self.len)].contains(&code)
    }

    /// Iterate the physical keys currently held down, oldest first.
    pub fn iter(&self) -> impl Iterator<Item = KeyCode> + '_ {
        self.codes[..usize::from(self.len)].iter().copied()
    }
}

/// A wheel's or trackpad scroll's phase. Discrete wheel clicks have none.
///
/// A phased scroll is a sequence, from `Began` through its fingers'
/// `Ended` and the momentum after it, to `MomentumEnded`, or to
/// `Cancelled`; dispatch keeps it on the node that took its first wheel
/// that moved ([`Event::Wheel`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum WheelPhase {
    /// A wheel click, outside any gesture.
    #[default]
    None,
    /// The fingers touched down.
    Began,
    /// The fingers moved.
    Changed,
    /// The fingers lifted.
    Ended,
    /// Momentum began after the lift.
    MomentumBegan,
    /// Momentum went on.
    Momentum,
    /// Momentum ended.
    MomentumEnded,
    /// The sequence was cancelled, by the OS, by a cancel of the pointer
    /// or by a capture that began during it, or it lifted with no momentum
    /// and the next one began: discard its velocity and start no momentum.
    Cancelled,
}

impl WheelPhase {
    /// Whether the phase ends its sequence: no momentum follows it.
    #[must_use]
    pub const fn ends(self) -> bool {
        matches!(self, Self::MomentumEnded | Self::Cancelled)
    }
}

/// Text kept in a [`Pending`]'s arena: a key's, the text system's, or a
/// Paste's.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Text {
    start: u32,
    len: u32,
}

impl Text {
    /// No text.
    pub const EMPTY: Self = Self { start: 0, len: 0 };

    /// This text in `arena`, a [`Pending`]'s whole text
    /// ([`Pending::drain_arena`]).
    pub(crate) fn of(self, arena: &str) -> &str {
        let start = self.start as usize;
        &arena[start..start + self.len as usize]
    }
}

/// Where key focus went when a window lost it ([`Input::Blur`]). The host
/// knows when it shows one of the window's own sheets or one of the app's
/// panels; anything else is [`Self::Elsewhere`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BlurCause {
    /// A sheet the window shows took key (a save panel shown as a sheet).
    OwnSheet,
    /// One of the app's panels took key (the colour or the font panel).
    OwnPanel,
    /// Anything else took key: another app, another window, a system
    /// prompt from another process.
    Elsewhere,
}

/// One input, as it arrived.
#[derive(Debug, Clone, Copy, PartialEq)]
// An explicit tag, its byte first: the dispatch loop reads it with one
// load, which measured 15 instructions a pointer frame fewer
// (`core/pointer_1k`) than the compiler's layout, for 16 B more an entry.
#[repr(u8)]
pub enum Input {
    /// The pointer moved to `at`.
    Move {
        /// Where, from the window's origin.
        at: Point,
        /// Its stamps.
        stamp: Stamp,
    },
    /// A button went down at `at`.
    Down {
        /// Which.
        button: Button,
        /// Where, from the window's origin.
        at: Point,
        /// The modifiers held.
        modifiers: Modifiers,
        /// Its stamps.
        stamp: Stamp,
    },
    /// A button went up at `at`.
    Up {
        /// Which.
        button: Button,
        /// Where, from the window's origin.
        at: Point,
        /// The modifiers held.
        modifiers: Modifiers,
        /// Its stamps.
        stamp: Stamp,
    },
    /// The wheel or a trackpad scrolled by `delta` points, at the
    /// pointer's position.
    Wheel {
        /// How far the content moves, in points: positive x and y move it
        /// right and down, revealing what lies left and above (winit's
        /// convention).
        delta: Point,
        /// Its phase.
        phase: WheelPhase,
        /// Its stamps (a sum's: the newest's).
        stamp: Stamp,
    },
    /// The pointer left the window.
    Leave {
        /// Its stamps.
        stamp: Stamp,
    },
    /// The OS took the pointer: the press or capture in progress ends
    /// without its up.
    Cancel {
        /// Its stamps.
        stamp: Stamp,
    },
    /// The window lost key focus.
    Blur {
        /// Its stamps.
        stamp: Stamp,
        /// Where key went.
        cause: BlurCause,
    },
    /// A key went down (`pressed`) or up.
    Key {
        /// Which.
        key: Key,
        /// Where it is on the keyboard (USB HID usage, page `0x07`), when the
        /// host knows: the core pairs a key's press with its release by it,
        /// and by `key` without one.
        code: Option<KeyCode>,
        /// Down, or up.
        pressed: bool,
        /// A repeat of a held key.
        repeat: bool,
        /// The modifiers held.
        modifiers: Modifiers,
        /// What it typed ([`Pending::text`]).
        text: Text,
        /// The editing command the host's text system picked for it
        /// ([`Event::Key`]'s `command`).
        command: Option<TextCommand>,
        /// Its stamps.
        stamp: Stamp,
    },
    /// The host's text system produced text or an editing command for the
    /// focused node ([`Event::Text`]).
    Text {
        /// What it produced.
        input: TextInput,
        /// Its place in the host's sequence of text inputs.
        entry: TextEntry,
        /// Its stamps.
        stamp: Stamp,
    },
    /// The modifiers held changed.
    Modifiers {
        /// The modifiers held now.
        modifiers: Modifiers,
        /// Its stamps.
        stamp: Stamp,
    },
    /// A menu item, or its shortcut, raised `command` ([`Event::Command`]).
    /// It takes no number: the host's channel keeps it in order with the
    /// keys around it.
    Command {
        /// What it asks.
        command: Command,
        /// The text it carries ([`Pending::text`]): a Paste's, which the
        /// host read from the pasteboard on its own thread; empty for any
        /// other command.
        text: Text,
        /// A Paste's: the number of this window's last clipboard write the
        /// host had taken when it read the pasteboard
        /// ([`crate::phase::Phases::clipboard_writes`]). A host that sends
        /// a Paste stamps it from its host-call cell after it made the
        /// window's owed calls and before it read; 0 for every other
        /// command. The dispatch pastes the window's own later write in
        /// place of the read when this falls behind ([`Event::Command`]).
        seen: u32,
        /// A held chord's repeat; false for its press and for a menu click.
        repeat: bool,
        /// Its stamps: the key's when a shortcut raised it, else its
        /// receipt.
        stamp: Stamp,
    },
    /// The host's menu took a key press, whatever its item did with it:
    /// sent a [`Self::Command`] (just before this), refused it, ran a
    /// window's action, sent nothing for a repeat, or ran one of the OS's
    /// own items (Hide Others, Quit), which send no command. Every press it
    /// takes, repeats included. The press never arrives as a
    /// [`Self::Key`], and nor does a first press's release. No node
    /// receives it; it is the user's activity ([`Self::is_user_activity`]).
    MenuTook {
        /// Its stamps: the key-down's, or its receipt when the host's item
        /// ran longer than the host's clock trusts an OS time (a later
        /// stamp, never an earlier one).
        stamp: Stamp,
    },
}

// Every input waits in `Pending` by value; a variant that grows `Input`
// past 88 bytes grows every entry there.
const _: () = assert!(size_of::<Input>() <= 88);

impl Input {
    /// Its stamps.
    #[must_use]
    pub const fn stamp(&self) -> Stamp {
        match *self {
            Self::Move { stamp, .. }
            | Self::Down { stamp, .. }
            | Self::Up { stamp, .. }
            | Self::Wheel { stamp, .. }
            | Self::Leave { stamp }
            | Self::Cancel { stamp }
            | Self::Blur { stamp, .. }
            | Self::Key { stamp, .. }
            | Self::Text { stamp, .. }
            | Self::Modifiers { stamp, .. }
            | Self::Command { stamp, .. }
            | Self::MenuTook { stamp } => stamp,
        }
    }

    /// Whether this input represents active non-synthetic user interaction
    /// (pointer move/press/release/wheel, key press/release, the text system's
    /// text, composition or command for a key the focus's text took, a
    /// menu's command, a press the menu took, or modifier change —
    /// excluding passive/synthetic `Leave`, `Cancel`,
    /// `Blur`, and the text system's unmark, which a blur or a click
    /// elsewhere ends a composition with).
    ///
    /// Used by `Phases::dispatch` to reset the ambient idle timeout.
    #[must_use]
    pub const fn is_user_activity(&self) -> bool {
        match *self {
            Self::Text { input, .. } => !matches!(input, TextInput::Unmark),
            _ => matches!(
                *self,
                Self::Move { .. }
                    | Self::Down { .. }
                    | Self::Up { .. }
                    | Self::Wheel { .. }
                    | Self::Key { .. }
                    | Self::Modifiers { .. }
                    | Self::Command { .. }
                    | Self::MenuTook { .. }
            ),
        }
    }
}

/// What the host's text system produced, as it arrived ([`Input::Text`]);
/// its text is in a [`Pending`]'s arena. [`TextEvent`] is what a body
/// receives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextInput {
    /// Insert `text`: committed text, which ends any composition.
    Insert {
        /// The text ([`Pending::text`]).
        text: Text,
        /// A key typed it, with these modifiers held: at a focus that
        /// takes no text, it goes as that key.
        typed: Option<Modifiers>,
        /// The range it replaces, as the host read it.
        replace: Option<ImeReplace>,
    },
    /// The composition's text is now `text`, with `selected` selected in
    /// it; empty text cancels the composition.
    Mark {
        /// The text ([`Pending::text`]).
        text: Text,
        /// The selection within `text`, in UTF-16 units, as the host gave
        /// it (unclamped).
        selected: Utf16Range,
        /// The range it replaces, as the host read it.
        replace: Option<ImeReplace>,
    },
    /// Keep the composition's text as typed and end the composition.
    Unmark,
    /// An editing command the text system raised with no key of its own
    /// to carry it.
    Command(TextCommand),
}

/// The text or editing command the host's text system produced for the
/// focused node, which has [`crate::node::NodeFlags::TEXT_INPUT`]
/// ([`Event::Text`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextEvent<'a> {
    /// Insert the text in place of `replace`, else of the composition if
    /// there is one, else of the selection. It ends any composition.
    Insert {
        /// The text.
        text: &'a str,
        /// The range it replaces, in UTF-16 units, unclamped: clamp it to
        /// the text. Only a range read against the field's current text
        /// comes (the press-and-hold accent menu's letter, a reconversion).
        replace: Option<Utf16Range>,
    },
    /// Replace `replace`, else the composition, or else the selection,
    /// with `text`, marked as the composition, with `selected` selected in
    /// it; empty text cancels the composition.
    Mark {
        /// The composition's text.
        text: &'a str,
        /// The selection within `text`, in UTF-16 units, as the host gave
        /// it: clamp it to `text`.
        selected: Utf16Range,
        /// The range it replaces, as for [`TextEvent::Insert`].
        replace: Option<Utf16Range>,
    },
    /// Keep the composition's text as typed and end the composition.
    Unmark,
    /// Apply the editing command. A command that came with a key rides on
    /// that key's [`Event::Key`] instead. A menu's Select All comes as this
    /// too ([`Event::Command`]); for it alone the answer counts: one the
    /// owner did not handle goes on to its ancestors as the command, and
    /// makes the window beep when none of them handles it either.
    Command(TextCommand),
}

/// What a body receives: positions are in its own coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Event<'a> {
    /// The pointer moved to `at`: over the node, or anywhere while the
    /// node holds the pointer ([`crate::phase::EventCx::capture`]).
    Move {
        /// Where.
        at: Point,
    },
    /// A button went down over the node.
    Down {
        /// Which.
        button: Button,
        /// Where.
        at: Point,
        /// The modifiers held.
        modifiers: Modifiers,
    },
    /// A button went up over the node, or anywhere while the node holds
    /// the pointer.
    Up {
        /// Which.
        button: Button,
        /// Where.
        at: Point,
        /// The modifiers held.
        modifiers: Modifiers,
    },
    /// The wheel or a trackpad scrolled over the node, or a phased scroll
    /// the node keeps scrolled on ([`WheelPhase`]).
    ///
    /// A phased scroll's first wheel that moves, cut to its dominant axis
    /// (the vertical on a tie), goes up from the node it began over (under
    /// a capture, to the captor alone). A
    /// node that can scroll that way returns [`Handled::Yes`] and keeps
    /// the rest of the sequence, which comes whole and only to it, momentum
    /// included, though it reaches its edge. One that cannot, at its edge
    /// or on that axis, or that does nothing with the wheel, returns
    /// [`Handled::No`] and passes it on. The carve-out: a node that uses
    /// the wheel on purpose (a chart's zoom, a rotary or zoom on a 3D
    /// surface) returns [`Handled::Yes`] and keeps the sequence as a
    /// scroller does. A scroll view sets
    /// [`crate::node::NodeFlags::SCROLLS_X`] or
    /// [`crate::node::NodeFlags::SCROLLS_Y`] for its axes: when no node
    /// takes the first moving wheel, the innermost one on its axis keeps
    /// the sequence, so it gets the rest after it returned `No`.
    ///
    /// What a node can rely on:
    /// - A still wheel (a trackpad's `Began` can carry no delta) has
    ///   nothing to scroll, and a scroll view passes it on. Still wheels
    ///   before the first move, a still end among them, go up from the
    ///   node the sequence began over, like any unkept wheel. So a node
    ///   hears `Began`, and other still wheels, of sequences it never
    ///   keeps, with no end after them: it opens no state at `Began` that
    ///   only an end closes.
    /// - The sequence a node keeps may start, for that node, at `Changed`,
    ///   `MomentumBegan` or `Momentum`, with no `Began`.
    /// - Only the sequence's end (`MomentumEnded` or `Cancelled`) is sure
    ///   to reach the node that keeps it, but for a captor while the
    ///   pointer is out of the window.
    Wheel {
        /// The pointer's position.
        at: Point,
        /// How far the content moves, in points: positive x and y move it
        /// right and down.
        delta: Point,
        /// Its phase.
        phase: WheelPhase,
    },
    /// A press went down and up on the node, within the slop (4 points),
    /// with no long press: after the up. `count` is 1, or one more than
    /// the last click's when this press went down within 500 ms of that
    /// click's up and 4 points of its down, on the same node with the same
    /// button (2 for a double click).
    Click {
        /// Which.
        button: Button,
        /// Where it went up.
        at: Point,
        /// The click count.
        count: u32,
        /// The modifiers held at the up.
        modifiers: Modifiers,
    },
    /// The press that went down on the node moved past the slop (4
    /// points): no click and no long press follow. The move that crossed
    /// comes next. A handler may capture the pointer here
    /// ([`crate::phase::EventCx::capture`]).
    DragStart {
        /// Which.
        button: Button,
        /// Where the press went down.
        from: Point,
        /// Where the pointer is now.
        at: Point,
    },
    /// The press that went down on the node was held 500 ms within the
    /// slop, under a node with [`crate::node::NodeFlags::GESTURES`]: no
    /// click follows its up. A handler may capture the pointer here.
    LongPress {
        /// Which.
        button: Button,
        /// Where the press went down.
        at: Point,
    },
    /// The pointer came over the node.
    Enter,
    /// The pointer left the node, or the window, or the node unmounted
    /// while the pointer was over it. An unmounted node hears it from its
    /// kept body at the next check after the delivery that unmounted it
    /// (see [`crate::node::NodeFlags::HOVERED`]): with no size, and what it
    /// asks (a capture, the focus, a reveal, a cursor) is dropped.
    Leave,
    /// A press this node holds is over without its release: the node lets
    /// go, with no activation, and hears nothing more of that press.
    /// - The pointer's press, when the node holds its capture, or else
    ///   handled it: the OS took the pointer, the window lost key focus, or
    ///   the press's target unmounted or was hidden (once another node took
    ///   the capture, that node), and the up that follows is swallowed. A
    ///   press that became a drag is not cancelled when its source hides.
    /// - The pointer's capture this node holds, when another node takes
    ///   it: the up goes to that node.
    /// - A key's first down the node handled, when the window lost key focus:
    ///   the key's repeats and release are swallowed until it is pressed
    ///   afresh (the same physical key, [`KeyCode`], when the host gives
    ///   one).
    /// - A key's first down the node handled, when the held keys' list is
    ///   full and a newer press evicts it (the oldest a node other than the
    ///   hotkey node holds, else the hotkey node's oldest): its repeats and
    ///   release then reach no node. This one names the evicted key
    ///   (`EventCx::key_code`, when the host gave one); a blur's names none,
    ///   as it ends every press the node holds.
    ///
    /// A node holding both when the window loses key focus hears it once.
    Cancel,
    /// The node took key focus: keys come to it first, after a pointer
    /// captor with [`crate::node::NodeFlags::KEYS`]. `by` is what moved it
    /// there:
    /// - Tab moves it by [`FocusCause::Keyboard`], and a down (on the node
    ///   or below it) by [`FocusCause::Pointer`];
    /// - a handler's [`crate::phase::EventCx::focus`] takes the cause of
    ///   the input it is handling: a key's is `Keyboard`, a pointer event's
    ///   (a move, a button, a wheel, a click, a drag's start, a long press,
    ///   an enter or a leave) is `Pointer`, and a cancel's is
    ///   [`FocusCause::Program`];
    /// - a pop-up's first focus is `Keyboard` while the last input that
    ///   tells the modality was a key, and `Program` otherwise;
    /// - a lease's ask ([`crate::phase::Lease::focus`], from a handler or
    ///   outside one) and the fallback when the focused node unmounts or
    ///   hides are `Program`.
    ///
    /// `visible` is the core's advice on showing a focus ring, after CSS's
    /// `:focus-visible` heuristic as browsers apply it: true when `by` is
    /// `Keyboard`, false when it is `Pointer`. For `Program` it is whether
    /// the last input that tells was a key press (a key press other than a
    /// modifier or lock key alone says yes, whatever else is held; a
    /// button press says no; moves, wheels, key ups and the rest say
    /// nothing), and false before any. So a click then arrow keys that
    /// move the focus by a lease shows the ring, and a click that makes
    /// the focus fall back hides it. A widget may still show its ring
    /// whatever `visible` says, and a text field does: CSS matches
    /// `:focus-visible` on a text input focused by the pointer too.
    FocusGained {
        /// What moved the focus.
        by: FocusCause,
        /// Whether to show a focus ring, as the core advises (above).
        visible: bool,
    },
    /// The node lost key focus.
    FocusLost,
    /// A key went down or up.
    Key {
        /// Which.
        key: Key,
        /// Down, or up.
        pressed: bool,
        /// A repeat of a held key.
        repeat: bool,
        /// The modifiers held.
        modifiers: Modifiers,
        /// What it typed.
        text: &'a str,
        /// The editing command the host's text system picked for it, or
        /// None when it picked none. A text field prefers it, and falls
        /// back to [`text_command`]'s table when it is None.
        command: Option<TextCommand>,
    },
    /// The modifiers held changed ([`Input::Modifiers`]); delivered directly
    /// to the window's [`crate::node::NodeFlags::HOTKEYS`] node with
    /// [`Pass::Direct`].
    Modifiers {
        /// The modifiers held now.
        modifiers: Modifiers,
    },
    /// The host's text system produced text or an editing command. It goes
    /// to the focused node only, and only when that node has
    /// [`crate::node::NodeFlags::TEXT_INPUT`]; it does not bubble. Its
    /// answer is not read, except for a menu's Select All
    /// ([`TextEvent::Command`]): one not handled goes on up as
    /// [`Event::Command`]. By reference, so the text's payload does not
    /// widen every event.
    Text(&'a TextEvent<'a>),
    /// A menu item, or its shortcut, asks `command` of the window. It goes the
    /// way a key goes: to a captor with
    /// [`crate::node::NodeFlags::KEYS`], then the focused node and up its
    /// ancestors with `KEYS` until one handles it, or with no focus the
    /// key home ([`crate::phase::Lease::set_key_home`]), then the last root
    /// with `KEYS`. A focus that takes text gets Select All as the text
    /// command, [`TextEvent::Command`] with
    /// [`TextCommand::SelectAll`], so a field handles one form; when it
    /// does not handle it, its ancestors with `KEYS` hear it as this
    /// command, as the Command-A key goes on to them. One no node handles
    /// makes the window beep ([`crate::phase::Phases::take_beep`]). A
    /// command leaves the key modality alone (a click in the menu is not a
    /// key), but a focus its handler takes is a keyboard focus, which
    /// shows the ring ([`Event::FocusGained`]).
    ///
    /// **The clipboard.** A Paste carries the pasteboard's text, which the
    /// host read on its own thread before it sent the command, so no
    /// handler waits on the pasteboard. A Cut or a Copy puts its text on
    /// the clipboard through the lease
    /// ([`crate::phase::Lease::write_clipboard`]), which the host writes
    /// on its own thread once this thread hands it over; a Paste read
    /// before that carries this window's text instead (below).
    /// A Paste pastes the newest text in this window's order: when the
    /// host's read came before this thread dispatched an earlier write,
    /// the Paste carries that write's text in place of the read. That
    /// happens whenever the Paste follows the write within one produce
    /// point, not only when this thread is busy. The window keeps its last
    /// written text until a Paste that saw it, or the next write. The
    /// order's limits: a Paste the host refuses (the pasteboard holds no
    /// text, or more than [`kui_types::PASTE_CEILING`] bytes) beeps, even
    /// while a write is on its way (F-548);
    /// another app's copy made while this window's Cut or Copy was not yet
    /// dispatched is not pasted, and the late write replaces it on the
    /// pasteboard (F-547); and the order holds within one window only
    /// (F-546).
    ///
    /// A Paste's text, read or this window's own, is at most
    /// [`kui_types::PASTE_CEILING`] bytes: the host refuses a larger read
    /// as it refuses an empty pasteboard, and the window refuses its own
    /// larger write the same way, with a beep, not for a repeat. A
    /// handler whose work grows with the text bounds it itself (a text
    /// field refuses a paste past its `max_bytes`). A node that owns a
    /// command it cannot do (a Copy with nothing selected) handles it all
    /// the same, so it goes no further, and asks for the beep
    /// ([`crate::phase::Lease::beep`]) when `repeat` is false: a held
    /// chord's refusal beeps once.
    Command {
        /// What it asks.
        command: Command,
        /// The text it carries: a Paste's; empty for any other command.
        text: &'a str,
        /// A held chord's repeat; false for its press and for a menu
        /// click.
        repeat: bool,
    },
    /// A deadline the node armed ([`crate::phase::EventCx::arm_deadline`],
    /// [`crate::phase::Lease::arm_deadline`]) came due: once, to that node
    /// alone ([`Pass::Direct`]), in time order among the input, stamped at
    /// its own instant ([`Stamp::at`]). A deadline that passed while the
    /// window was covered fires at the first dispatch after it shows
    /// ([`crate::phase::EventCx::covered_epoch`] tells a handler that the
    /// window was covered since the arm). Also the call a node asked for
    /// at a dispatch ([`crate::phase::BuildCx::hear_next`],
    /// [`crate::phase::Lease::hear_after_modal`]): once, to that node alone,
    /// at that dispatch's clock sample.
    Deadline {
        /// The instant the node armed; a call's, its dispatch's clock
        /// sample.
        at: Instant,
    },
    /// The pop-up whose root this is was dismissed for `reason`
    /// ([`crate::overlay`]): to the root alone ([`Pass::Direct`]), at the
    /// dispatch after the core found it (a reason found inside a frame
    /// waits for the next one, which the window asks for). The root
    /// unmounts right after its handler returns; the handler tells the
    /// owner, whose state says whether the pop-up is open.
    Dismiss {
        /// Why it closed.
        reason: crate::overlay::Reason,
    },
    /// Show the rect at `at`, `size` big, of a node inside this one: to
    /// the ancestors that scroll ([`crate::node::NodeFlags::SCROLLS_X`],
    /// [`crate::node::NodeFlags::SCROLLS_Y`]), nearest first, after a key
    /// moved the focus there or a handler asked
    /// ([`crate::phase::EventCx::reveal`]). `at` is in this node's
    /// coordinates, on the last frame's layout. A scroll that can show more
    /// of it moves the least that does (its start, when it is bigger than
    /// the view) and answers [`Handled::Yes`]. It hands on, through
    /// [`crate::phase::EventCx::reveal`] in its own coordinates, the rect
    /// as its moved content now holds it, cut to its view: the walk goes on
    /// from its parent with that rect, whatever it answered. A scroll that
    /// answers [`Handled::Yes`] and hands on nothing ends the walk; one that
    /// answers [`Handled::No`] passes the rect on as it came.
    Reveal {
        /// The rect's top left.
        at: Point,
        /// Its size.
        size: crate::layout::Size,
    },
}

// Each hop of a chain gets its own copy, moved to its origin: `Text` holds
// its payload by reference, so an event stays 32 bytes.
const _: () = assert!(size_of::<Event<'static>>() <= 32);

impl Event<'_> {
    /// This event with its position from `origin`.
    #[must_use]
    #[inline]
    pub(crate) fn relative_to(self, origin: Point) -> Self {
        match self {
            Self::Move { at } => Self::Move { at: at - origin },
            Self::Down {
                button,
                at,
                modifiers,
            } => Self::Down {
                button,
                at: at - origin,
                modifiers,
            },
            Self::Up {
                button,
                at,
                modifiers,
            } => Self::Up {
                button,
                at: at - origin,
                modifiers,
            },
            Self::Wheel { at, delta, phase } => Self::Wheel {
                at: at - origin,
                delta,
                phase,
            },
            Self::Click {
                button,
                at,
                count,
                modifiers,
            } => Self::Click {
                button,
                at: at - origin,
                count,
                modifiers,
            },
            Self::DragStart { button, from, at } => Self::DragStart {
                button,
                from: from - origin,
                at: at - origin,
            },
            Self::LongPress { button, at } => Self::LongPress {
                button,
                at: at - origin,
            },
            Self::Reveal { at, size } => Self::Reveal {
                at: at - origin,
                size,
            },
            other => other,
        }
    }
}

/// A step through the Tab order ([`crate::phase::Lease::focus_step`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Step {
    /// To the next Tab stop, as Tab.
    Next,
    /// To the one before, as Shift-Tab.
    Back,
}

/// A step among the members of a focus scope
/// ([`crate::phase::EventCx::focus_step_in_scope`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ScopeStep {
    /// To the next member in tree order.
    Next,
    /// To the one before.
    Back,
    /// To the first member.
    First,
    /// To the last.
    Last,
}

/// What moved the key focus ([`Event::FocusGained`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FocusCause {
    /// A key: Tab, or a key's handler. Its focus is visible.
    Keyboard,
    /// The pointer: a down, or a pointer event's handler. Its focus is
    /// not visible.
    Pointer,
    /// The program: a lease's ask, the fallback when the focused node
    /// unmounts or hides, or a cancel's handler. Its focus is visible when the last
    /// input that tells was a key press (see [`Event::FocusGained`]).
    Program,
}

impl Event<'_> {
    /// The cause a handler of this event gives the focus it takes
    /// ([`crate::phase::EventCx::focus`]).
    pub(crate) const fn cause(&self) -> FocusCause {
        match self {
            Self::Key { .. } | Self::Modifiers { .. } | Self::Text(_) | Self::Command { .. } => {
                FocusCause::Keyboard
            }
            Self::Move { .. }
            | Self::Down { .. }
            | Self::Up { .. }
            | Self::Wheel { .. }
            | Self::Click { .. }
            | Self::DragStart { .. }
            | Self::LongPress { .. }
            | Self::Enter
            | Self::Leave => FocusCause::Pointer,
            Self::Cancel
            | Self::FocusGained { .. }
            | Self::FocusLost
            | Self::Deadline { .. }
            | Self::Dismiss { .. }
            | Self::Reveal { .. } => FocusCause::Program,
        }
    }
}

/// Whether a body handled an event: an unhandled one bubbles on.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum Handled {
    /// Not handled: it goes on to the next ancestor that takes it.
    #[default]
    No,
    /// Handled: it stops here.
    Yes,
}

/// The pointer's shape over a node ([`crate::phase::Body::cursor`]), in
/// CSS's names, as the host's cursors are.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum CursorIcon {
    /// The arrow.
    #[default]
    Default,
    /// A hand: something to click.
    Pointer,
    /// An I-beam: text to select.
    Text,
    /// A crosshair: a point to pick.
    Crosshair,
    /// Something to move.
    Move,
    /// Something to drag.
    Grab,
    /// Something being dragged.
    Grabbing,
    /// An action that is not allowed here.
    NotAllowed,
    /// Busy: no input taken.
    Wait,
    /// Busy, but still taking input.
    Progress,
    /// A column's edge, to resize it.
    ColResize,
    /// A row's edge, to resize it.
    RowResize,
    /// An edge that resizes east and west.
    EwResize,
    /// An edge that resizes north and south.
    NsResize,
    /// A corner that resizes north-east and south-west.
    NeswResize,
    /// A corner that resizes north-west and south-east.
    NwseResize,
    /// Something to zoom into.
    ZoomIn,
    /// Something to zoom out of.
    ZoomOut,
}

/// A planted break in [`Pending`]'s coalescing (the input tests).
#[cfg(feature = "mutants")]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PendingMutant {
    /// Every input is kept, in order.
    NeverCoalesce,
    /// A span keeps its oldest move.
    OldestMove,
    /// A wheel replaces the span's sum instead of adding to it.
    WheelReplaces,
    /// A barrier leaves the span open: its move and wheel go after it.
    NoBarrier,
    /// A closed span's wheel goes before its move.
    WheelFirst,
    /// A wheel of another phase joins the sum.
    PhaseJoins,
}

/// The input waiting for the next dispatch. See the module doc.
#[derive(Debug)]
pub struct Pending {
    /// The closed spans' inputs, in order.
    entries: Vec<Input>,
    /// The key text.
    text: String,
    /// The open span's newest move: its point and stamps, not a whole
    /// input.
    moved: Option<(Point, Stamp)>,
    /// The open span's wheel sum.
    wheel: Option<Input>,
    growths: u32,
    dropped: u32,
    #[cfg(feature = "mutants")]
    mutant: Option<PendingMutant>,
}

impl Default for Pending {
    fn default() -> Self {
        Self::new()
    }
}

impl Pending {
    /// Inputs held before it allocates.
    pub const ENTRIES: usize = 256;
    /// Bytes of key text held before it allocates.
    pub const TEXT: usize = 4096;

    /// An empty queue, at its sizes.
    #[must_use]
    pub fn new() -> Self {
        Self {
            entries: Vec::with_capacity(Self::ENTRIES),
            text: String::with_capacity(Self::TEXT),
            moved: None,
            wheel: None,
            growths: 0,
            dropped: 0,
            #[cfg(feature = "mutants")]
            mutant: None,
        }
    }

    /// Plant `mutant` (the input tests).
    #[cfg(feature = "mutants")]
    pub const fn plant(&mut self, mutant: PendingMutant) {
        self.mutant = Some(mutant);
    }

    #[cfg(feature = "mutants")]
    fn planted(&self, mutant: PendingMutant) -> bool {
        self.mutant == Some(mutant)
    }

    #[cfg(not(feature = "mutants"))]
    #[allow(clippy::unused_self)]
    const fn planted(&self, _mutant: Mutant) -> bool {
        false
    }

    /// Whether nothing waits.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.entries.is_empty() && self.moved.is_none() && self.wheel.is_none()
    }

    /// The inputs a dispatch would deliver now.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len() + usize::from(self.moved.is_some()) + usize::from(self.wheel.is_some())
    }

    /// Times it grew past its sizes since it was made.
    #[must_use]
    pub const fn growths(&self) -> u32 {
        self.growths
    }

    /// Times a text was not kept, since it was made: the text held would
    /// have passed 4 GB ([`Self::text`]).
    #[must_use]
    pub const fn dropped(&self) -> u32 {
        self.dropped
    }

    /// Keep `text` for a key, a text input or a command (a Paste's) about
    /// to be pushed. A text that would take what the queue holds past
    /// 4 GB is not kept: it counts in [`Self::dropped`] and its input
    /// arrives with no text (an empty Paste, which a field refuses).
    pub fn text(&mut self, text: &str) -> Text {
        self.text_within(text, u32::MAX as usize)
    }

    /// [`Self::text`], with `limit` bytes in place of 4 GB: the tests'
    /// seam.
    pub(crate) fn text_within(&mut self, text: &str, limit: usize) -> Text {
        if text.is_empty() {
            return Text::EMPTY;
        }
        if self.text.len() + text.len() > limit {
            self.dropped += 1;
            return Text::EMPTY;
        }
        if self.text.len() + text.len() > self.text.capacity() {
            self.growths += 1;
        }
        // Both fit in `u32`: the check above keeps the arena within
        // `limit`, which is at most `u32::MAX`.
        #[expect(
            clippy::cast_possible_truncation,
            reason = "the limit check keeps the arena under u32::MAX bytes"
        )]
        let text_ref = Text {
            start: self.text.len() as u32,
            len: text.len() as u32,
        };
        self.text.push_str(text);
        text_ref
    }

    /// Queue `input`, coalescing it (see the module doc).
    pub fn push(&mut self, input: Input) {
        if self.planted(Mutant::NeverCoalesce) {
            self.put(input);
            return;
        }
        match input {
            Input::Move { at, stamp } => {
                if !(self.planted(Mutant::OldestMove) && self.moved.is_some()) {
                    self.moved = Some((at, stamp));
                }
            }
            Input::Wheel {
                delta,
                phase,
                stamp,
            } => {
                let joins = self.planted(Mutant::PhaseJoins);
                let replaces = self.planted(Mutant::WheelReplaces);
                match &mut self.wheel {
                    Some(Input::Wheel {
                        delta: sum,
                        phase: open,
                        stamp: newest,
                    }) if *open == phase || joins => {
                        if replaces {
                            *sum = delta;
                        } else {
                            sum.x += delta.x;
                            sum.y += delta.y;
                        }
                        *newest = stamp;
                    }
                    Some(_) => {
                        // A phase change is a barrier.
                        self.close();
                        self.wheel = Some(input);
                    }
                    None => self.wheel = Some(input),
                }
            }
            _ => {
                if !self.planted(Mutant::NoBarrier) {
                    self.close();
                }
                self.put(input);
            }
        }
    }

    /// Close the open span: its move, then its wheel sum. Inlined: each
    /// drain closes the span first, and a call costs a pointer frame more
    /// than the move it writes.
    #[allow(
        clippy::inline_always,
        reason = "each drain's first step; a call costs more than the move it writes"
    )]
    #[inline(always)]
    fn close(&mut self) {
        let moved = self
            .moved
            .take()
            .map(|(at, stamp)| Input::Move { at, stamp });
        let wheel = self.wheel.take();
        let (first, second) = if self.planted(Mutant::WheelFirst) {
            (wheel, moved)
        } else {
            (moved, wheel)
        };
        if let Some(input) = first {
            self.put(input);
        }
        if let Some(input) = second {
            self.put(input);
        }
    }

    fn put(&mut self, input: Input) {
        if self.entries.len() == self.entries.capacity() {
            self.growths += 1;
        }
        self.entries.push(input);
    }

    /// Hand each input waiting to `each` in order, with its text (a key's,
    /// a text input's or a command's; empty for any other input), and
    /// empty the queue. The open span closes first.
    pub fn drain(&mut self, mut each: impl FnMut(&Input, &str)) {
        self.drain_arena(|input, arena| {
            let text = match *input {
                Input::Key { text, .. }
                | Input::Command { text, .. }
                | Input::Text {
                    input: TextInput::Insert { text, .. } | TextInput::Mark { text, .. },
                    ..
                } => text.of(arena),
                _ => "",
            };
            each(input, text);
        });
    }

    /// [`Self::drain`] with the whole arena in place of each input's text,
    /// which the input's own [`Text`] reads: the dispatch's, so a pointer
    /// input costs no match for a text it has none of.
    pub(crate) fn drain_arena(&mut self, mut each: impl FnMut(&Input, &str)) {
        self.close();
        for input in &self.entries {
            each(input, &self.text);
        }
        self.entries.clear();
        self.text.clear();
    }
}

/// The mutants' names, whether or not the feature plants them.
#[cfg(feature = "mutants")]
use PendingMutant as Mutant;

/// The mutants' names without the feature: never planted.
#[cfg(not(feature = "mutants"))]
#[derive(Debug, Clone, Copy)]
enum Mutant {
    NeverCoalesce,
    OldestMove,
    WheelReplaces,
    NoBarrier,
    WheelFirst,
    PhaseJoins,
}

#[cfg(test)]
mod tests;
