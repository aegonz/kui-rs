//! Text input's sequence (F-213): each text input's fate, the barrier,
//! `foreign`, the focused text node's answer, and what is published for
//! the host's text client ([`Phases::take_ime`]).
//!
//! **Fate.** The host numbers its text inputs ([`TextEntry`]). Each one
//! dispatched advances `seq`. One that continues a composition that began
//! at or before the barrier is dropped and counted ([`Phases::ime_dead`]):
//! that composition is over. Any other goes to the focused node when it
//! takes text ([`NodeFlags::TEXT_INPUT`]). At a focus that takes none, a
//! typed single-character insert goes as its key, a press and its release
//! at once (the host's text view keeps that key's own release), so Tab to
//! a button then Space presses it; anything else is dropped and counted
//! ([`Phases::text_dropped`]).
//!
//! **The barrier** rises to `seq` when the text owner changes (a focus
//! move, an unmount, the flag's change) and at an unmark the UI side made.
//! The framework itself unmarks a marked owner: the old one before its
//! `FocusLost`, and the owner at a window blur. A fresh input names itself as its
//! composition's start, past any barrier, so it is never dropped: type-ahead
//! across a focus change keeps every key, and no continuation lands in
//! another field.
//!
//! **The answer and `foreign`.** The owner is asked for its answer
//! ([`super::super::Body::text_input`]) only when an input reached it, a
//! pass other than Semantics ran it, a lease took its body to change
//! ([`super::super::Lease::body_mut`]), something on its path moved, or
//! the owner changed. While it is marked, each text input asks it first, so
//! an unmark made since its last answer (Escape, a command, another node's
//! handler or a lease editing it) raises the barrier before the text
//! input's fate. The core predicts each answer from the last one and the
//! host's inputs delivered since, applied as sent, on the length, the
//! selection, the marked range and the edit count ([`ImePrediction`];
//! [`ImeSnapshotLocal::revision`]: each insert and mark counts one). An
//! answer that differs raises `foreign`: a command, a click, a program's
//! text (one of the same length too), an input the field rejected or
//! changed. One that lost the mark the prediction kept is an
//! unmark the UI side made. An owner change raises `foreign` too.
//!
//! **Replacement ranges.** An insert or a mark may name the range it
//! replaces, read by the host against a `foreign`
//! ([`ImeReplace`](crate::input::ImeReplace)). The
//! owner's answer is settled first (asked when an ask is owed), and the
//! range goes to the owner only when that `foreign` is still the core's:
//! else a change the host did not see moved the text under it, and the
//! input goes where one with no range goes. The host's own inputs in
//! flight raise nothing, so back-to-back ones keep their ranges.
//!
//! **Cost.** A text input costs one compare against the barrier and a
//! prediction step; an ask, one query and one compare; a frame, one
//! compare per node a Build, Place, Paint, Props or Semantics pass ran,
//! against the owner loaded once a pass (none for Build and Semantics),
//! one each for the owner's Build and Measure stamps, a walk of the
//! owner's ancestors when anything moved, and one when a child offset
//! changed (a scroll). A steady frame with an idle focused field asks,
//! publishes and allocates nothing.

use std::any::Any;
use std::sync::Arc;
use std::time::Instant;

use kui_types::{ImeEdit, ImePrediction, ImeSnapshot, ImeSnapshotLocal, Point, Size, Utf16Range};

use super::super::measure::rect_size;
use super::{Hop, Phases, has};
use crate::input::{
    Event, Handled, Key, NamedKey, Stamp, TextCommand, TextEntry, TextEvent, TextInput,
};
use crate::node::{NodeFlags, NodeId};

/// The sequence's state ([`Phases::take_ime`]).
#[derive(Debug)]
pub(in crate::phase) struct ImeState {
    /// The last text input dispatched.
    seq: u64,
    /// `seq` at the last owner change or unmark the UI side made.
    barrier: u64,
    /// The changes to the owner's text the host did not send as applied.
    foreign: u32,
    /// Continuations of an ended composition, dropped.
    dead: u64,
    /// The owner's answer at the last ask, in its own coordinates.
    answer: Option<ImeSnapshotLocal>,
    /// The answer the host's inputs since that ask predict.
    expect: Option<ImePrediction>,
    /// Ask the owner at the next take.
    ask: bool,
    /// Something published changed, or a text input was dispatched, since
    /// the last take.
    owed: bool,
    /// The tree's child-offset epoch at the last frame.
    offsets: u64,
    /// The owner's window origin at the last take that published its rects.
    origin: Point,
    /// The asks made.
    asks: u64,
    /// The window's last clipboard write
    /// ([`super::super::Lease::write_clipboard`]), which the window keeps
    /// until a Paste that saw it, or the next write: a Paste whose host
    /// read the pasteboard before the write reached it pastes this
    /// instead. Here, boxed, since only a write or a Paste reads it; the
    /// flag that the host is owed it is inline.
    pub(super) clipboard: Option<Arc<str>>,
    /// The window's clipboard writes, wrapping: the last one's number
    /// ([`Phases::clipboard_writes`]). Not `seq`, which numbers text
    /// inputs.
    pub(super) clipboard_writes: u32,
}

impl ImeState {
    pub(in crate::phase) const fn new() -> Self {
        Self {
            seq: 0,
            barrier: 0,
            foreign: 0,
            dead: 0,
            answer: None,
            expect: None,
            ask: false,
            owed: false,
            offsets: 0,
            origin: Point::ZERO,
            asks: 0,
            clipboard: None,
            clipboard_writes: 0,
        }
    }

    /// The owner, while the prediction has it marked.
    fn marked(&self) -> bool {
        self.expect.is_some_and(|expect| expect.marked.is_some())
    }
}

/// `input` as the prediction applies it, with the replacement range the
/// owner honours (`replace`): none for a command, which changes what the
/// core cannot predict (its answer differs, and raises `foreign`, when it
/// changed anything).
fn edit_of(input: TextInput, text: &str, replace: Option<Utf16Range>) -> Option<ImeEdit> {
    let units = u32::try_from(text.encode_utf16().count()).unwrap_or(u32::MAX);
    match input {
        TextInput::Insert { .. } => Some(ImeEdit::Insert { units, replace }),
        TextInput::Mark { selected, .. } => Some(ImeEdit::Mark {
            units,
            selected,
            replace,
        }),
        TextInput::Unmark => Some(ImeEdit::Unmark),
        TextInput::Command(_) => None,
    }
}

/// What the text query reads ([`super::super::Body::text_input`]): the
/// node's size and its props.
#[derive(Clone, Copy)]
pub struct TextInputCx<'a> {
    size: Size,
    props: Option<&'a dyn Any>,
}

impl<'a> TextInputCx<'a> {
    /// A query of a node `size` big with no props: what the core passes a
    /// node no reconcile made. Public so a widget's tests can call its
    /// [`super::super::Body::text_input`] directly.
    #[must_use]
    pub const fn new(size: Size) -> Self {
        Self { size, props: None }
    }

    /// This query with `props`, as the core passes a reconcile's child the
    /// props it is bound to ([`super::super::Kids::child`]).
    pub fn with_props<'b>(&self, props: &'b dyn Any) -> TextInputCx<'b> {
        TextInputCx {
            size: self.size,
            props: Some(props),
        }
    }

    /// The node's size, as last laid out.
    #[must_use]
    pub const fn size(&self) -> Size {
        self.size
    }

    /// The node's props: what its parent's reconcile bound it to; `None`
    /// for a node a reconcile did not make. The read records nothing: a
    /// rebind to unequal props asks the query again through the lanes
    /// whose last run read them ([`super::super::Rd::props`]), so an
    /// answer that shows the props needs a lane that reads them too (the
    /// Paint that draws them, on a node that declared a segment: Paint runs
    /// on no other).
    ///
    /// # Panics
    ///
    /// In a debug build, when the node has props and they are not a `P`
    /// (a release build returns `None`), as [`super::CursorCx::props`]
    /// does: a query that names the wrong type would otherwise answer no
    /// text.
    #[must_use]
    pub fn props<P: 'static>(&self) -> Option<&'a P> {
        let props = self.props?;
        let typed = props.downcast_ref();
        debug_assert!(
            typed.is_some(),
            "the text query read its props as {}, which they are not",
            std::any::type_name::<P>()
        );
        typed
    }
}

impl std::fmt::Debug for TextInputCx<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TextInputCx")
            .field("size", &self.size)
            .field("props", &self.props.is_some())
            .finish()
    }
}

/// The key that typed `text`, when it is one character and not a control
/// character (a key's own text never is): Space by its name, any other by
/// its character.
fn typed_key(text: &str) -> Option<Key> {
    let mut chars = text.chars();
    let c = chars.next()?;
    if chars.next().is_some() || c.is_control() {
        return None;
    }
    Some(if c == ' ' {
        Key::Named(NamedKey::Space)
    } else {
        Key::Character(c)
    })
}

/// `node` as the host's opaque owner: its generation (never 0) over its
/// index.
fn pack(node: NodeId) -> u64 {
    (u64::from(node.generation()) << 32) | u64::from(node.index())
}

impl Phases {
    /// The focused node when it takes text.
    pub(super) fn text_owner(&self) -> Option<NodeId> {
        self.input
            .focus
            .filter(|&node| has(&self.tree.table, node, NodeFlags::TEXT_INPUT))
    }

    /// A text input from the host: its fate (see the module doc).
    #[inline(never)]
    pub(super) fn text_input(
        &mut self,
        input: TextInput,
        entry: TextEntry,
        arena: &str,
        stamp: Stamp,
        now: Instant,
    ) {
        let text = match input {
            TextInput::Insert { text, .. } | TextInput::Mark { text, .. } => text.of(arena),
            TextInput::Unmark | TextInput::Command(_) => "",
        };
        // Typed text, a composition and a command are keyboard use; an
        // unmark comes as often with a blur or a click.
        if !matches!(input, TextInput::Unmark) {
            self.input.key_modality = true;
        }
        // An owner change before this input ends the compositions before
        // it, not one this input starts. A marked owner is asked first:
        // anything since its last answer (Escape, a command, another
        // node's handler or a lease editing it) may have ended its
        // composition, and its unmark raises the barrier before this
        // input's fate. In a composition the last input reached it, so
        // this is the ask that input owed.
        // An input with a replacement range settles the owner's answer
        // first too: the range counts only against the `foreign` that
        // counts every change made before it.
        self.follow_owner();
        let replace = match input {
            TextInput::Insert { replace, .. } | TextInput::Mark { replace, .. } => replace,
            TextInput::Unmark | TextInput::Command(_) => None,
        };
        if self.input.ime.marked() || (replace.is_some() && self.input.ime.ask) {
            self.ask_text();
        }
        let ime = &mut self.input.ime;
        let replace = replace.and_then(|replace| replace.honoured(ime.foreign));
        debug_assert!(
            entry.seq > ime.seq,
            "text inputs come in the host's order: {entry:?} after {}",
            ime.seq
        );
        ime.seq = ime.seq.max(entry.seq);
        ime.owed = true;
        if entry.ended_by(ime.barrier) {
            ime.dead += 1;
            return;
        }
        if let Some(owner) = self.input.ime_owner {
            if let (Some(expect), Some(edit)) =
                (&mut self.input.ime.expect, edit_of(input, text, replace))
            {
                expect.apply(edit);
            }
            let event = match input {
                TextInput::Insert { .. } => TextEvent::Insert { text, replace },
                TextInput::Mark { selected, .. } => TextEvent::Mark {
                    text,
                    selected,
                    replace,
                },
                TextInput::Unmark => TextEvent::Unmark,
                TextInput::Command(command) => TextEvent::Command(command),
            };
            self.deliver_to_owner(owner, &Event::Text(&event), stamp, now);
            return;
        }
        if let TextInput::Insert {
            typed: Some(modifiers),
            ..
        } = input
            && let Some(key) = typed_key(text)
        {
            // A typed single character on a non-text focus goes as a fresh
            // press followed by its release to the holder (F-494), skipping
            // the release if the press unmounted the holder or nobody
            // handled the press. The press takes the passes a key's fresh
            // press takes (the hotkey node's too, MT-D2 §3.1); it is never
            // held (its release comes at once, so it takes no entry), and
            // the release counts as a key's (`last_key_up`).
            let press = Event::Key {
                key,
                pressed: true,
                repeat: false,
                modifiers,
                text,
                command: None,
            };
            self.input.key_modality = true;
            let by = if self.tree.table.has_hotkeys() {
                self.route_with_hotkeys(&press, None, stamp, now)
            } else {
                self.key_route(&press, None, stamp, now)
            };
            self.input.keys.note_key_up(stamp.os);
            if let Some(holder) = by
                && self.tree.table.contains(holder)
            {
                let release = Event::Key {
                    key,
                    pressed: false,
                    repeat: false,
                    modifiers,
                    text: "",
                    command: None,
                };
                self.deliver_held(holder, &release, None, stamp, now);
            }
            return;
        }
        self.input.text_dropped += 1;
    }

    /// A text command no text input carries (a menu's Select All) to the
    /// owner, as a text input's command goes, but with no number: the
    /// barrier, which ends the host's own inputs, never drops it, and with
    /// no fate to settle, the owner is not asked before it (the ask after
    /// it sees any change). The prediction does not apply it, so a change
    /// it makes raises `foreign`. Returns the owner when it handled it.
    pub(super) fn owner_command(
        &mut self,
        command: TextCommand,
        stamp: Stamp,
        now: Instant,
    ) -> Option<NodeId> {
        self.follow_owner();
        let owner = self.input.ime_owner?;
        let event = TextEvent::Command(command);
        let handled = self.deliver_to_owner(owner, &Event::Text(&event), stamp, now);
        (handled == Handled::Yes).then_some(owner)
    }

    /// `event` to the owner, which must be asked again: whether it handled
    /// it.
    fn deliver_to_owner(
        &mut self,
        owner: NodeId,
        event: &Event<'_>,
        stamp: Stamp,
        now: Instant,
    ) -> Handled {
        debug_assert_eq!(self.input.focus, Some(owner));
        self.ensure_focus_origins();
        let handled = match self.input.focus_path.first() {
            Some(&hop) => self.deliver(hop, event, stamp, now, false).0,
            None => Handled::No,
        };
        self.input.ime.ask = true;
        handled
    }

    /// An input reached `node`: when it is the owner, it is asked at the
    /// next take. A pointer's entering and leaving, and its moves with no
    /// button held, change no text; a drag's moves may select. Inlined
    /// whole, with no call: an event to any other node costs one compare,
    /// and its caller saves no more registers. The hover chain's enters and
    /// leaves skip it, and its pointer events check once for the chain
    /// ([`Phases::deliver_plain`]).
    #[allow(
        clippy::inline_always,
        reason = "a call here costs every delivered event saved registers"
    )]
    #[inline(always)]
    pub(super) fn text_reached(&mut self, node: NodeId, event: &Event<'_>) {
        if self.input.ime_owner != Some(node) {
            return;
        }
        let idle = match event {
            Event::Move { .. } => self.input.buttons == 0,
            Event::Enter | Event::Leave => true,
            _ => false,
        };
        if !idle {
            self.input.ime.ask = true;
        }
    }

    /// The framework's unmark of the owner while it is marked, before a
    /// focus move takes the text from it or at a window blur: the
    /// composition is kept as typed, and the barrier rises. A marked owner
    /// is asked first, so an unmark it made since its last answer (Escape
    /// earlier in the dispatch) is not sent again, and counts as foreign.
    /// The prediction takes the framework's unmark, so it raises no
    /// `foreign`.
    pub(super) fn unmark_owner(&mut self, stamp: Stamp, now: Instant) {
        self.follow_owner();
        if self.input.ime.marked() {
            self.ask_text();
        }
        let Some(owner) = self.input.ime_owner.filter(|_| self.input.ime.marked()) else {
            return;
        };
        let hop = Hop {
            node: owner,
            origin: self.origin_of(owner),
        };
        self.deliver(hop, &Event::Text(&TextEvent::Unmark), stamp, now, false);
        let ime = &mut self.input.ime;
        if let Some(expect) = &mut ime.expect {
            expect.apply(ImeEdit::Unmark);
        }
        ime.barrier = ime.seq;
        ime.ask = true;
        ime.owed = true;
    }

    /// Follow the owner: when it changed (a focus move, an unmount, the
    /// flag's change), the barrier rises, `foreign` with it, and the new
    /// owner is asked for its answer, the prediction's start.
    pub(super) fn follow_owner(&mut self) {
        let owner = self.text_owner();
        if owner == self.input.ime_owner {
            return;
        }
        self.input.ime_owner = owner;
        let ime = &mut self.input.ime;
        ime.barrier = ime.seq;
        ime.foreign = ime.foreign.wrapping_add(1);
        ime.answer = None;
        ime.expect = None;
        ime.owed = true;
        self.ask_text();
    }

    /// Ask the owner for its answer, check it against the prediction, and
    /// keep it.
    fn ask_text(&mut self) {
        self.input.ime.ask = false;
        let Some(owner) = self.input.ime_owner else {
            return;
        };
        debug_assert!(
            self.tree.table.contains(owner),
            "the owner is followed before it is asked: {owner:?} is gone"
        );
        self.input.ime.asks += 1;
        let index = owner.index() as usize;
        // A password's text is hidden here, before it is kept or
        // published: it never leaves the owner.
        let answer = self.tree.bodies[index].as_ref().and_then(|body| {
            let cx = TextInputCx::new(rect_size(&self.tree.rects[index]));
            body.text_input(&cx).map(ImeSnapshotLocal::hide)
        });
        let ime = &mut self.input.ime;
        let got = answer.as_ref().map(ImePrediction::of);
        if let Some(expect) = ime.expect
            && got != Some(expect)
        {
            ime.foreign = ime.foreign.wrapping_add(1);
            ime.owed = true;
            if expect.marked.is_some() && got.is_none_or(|got| got.marked.is_none()) {
                ime.barrier = ime.seq;
            }
        }
        ime.expect = got;
        if answer != ime.answer {
            ime.answer = answer;
            ime.owed = true;
        }
    }

    /// A lease took `node`'s body to change: when it is the owner, it is
    /// asked at the next take.
    pub(in crate::phase) fn text_leased(&mut self, node: NodeId) {
        if self.input.ime_owner == Some(node) {
            self.input.ime.ask = true;
        }
    }

    /// The text owner as last followed, which no pass changes: a Place,
    /// Paint or Props pass loads it once and compares each node it runs
    /// against it ([`Self::ask_owner`]).
    #[inline]
    pub(in crate::phase) const fn ime_owner(&self) -> Option<NodeId> {
        self.input.ime_owner
    }

    /// A pass ran the owner: it is asked at the next take.
    #[inline]
    pub(in crate::phase) const fn ask_owner(&mut self) {
        self.input.ime.ask = true;
    }

    /// After a frame: when the owner's Build or Measure ran (by their
    /// stamps; a Measure that kept its size runs no other pass), it is
    /// asked; when it or an ancestor moved, its
    /// window coordinates changed, so it is asked and published again.
    /// An ancestor's child offset (a scroll's, set in Props) moves it with
    /// no layout move: when an offset changed and the owner's window origin
    /// is not the one last published, its rects are published again.
    #[inline]
    pub(in crate::phase) fn text_after_frame(&mut self) {
        if self.input.focus.is_some()
            && (!self.layout.moved.is_empty() || self.tree.offset_epoch != self.input.offset_epoch)
        {
            self.input.flags |= super::INPUT_FOCUS_ORIGINS_STALE;
        }
        if let Some(owner) = self.input.ime_owner {
            self.owner_after_frame(owner);
        }
    }

    #[inline(never)]
    fn owner_after_frame(&mut self, owner: NodeId) {
        let frame = self.number;
        let entries = &self.tree.entries;
        // A stale owner's slot may be another node's: the take follows the
        // owner first, so that only asks the new one.
        let index = owner.index() as usize;
        if entries[index].touched == frame || self.tree.dry[index].built.frame == frame {
            self.input.ime.ask = true;
        }
        if self.tree.offset_epoch != self.input.ime.offsets {
            self.input.ime.offsets = self.tree.offset_epoch;
            if self.tree.table.contains(owner) && self.origin_of(owner) != self.input.ime.origin {
                self.input.ime.owed = true;
            }
        }
        if self.layout.moved.is_empty() {
            return;
        }
        if self
            .tree
            .table
            .ancestors(owner)
            .any(|node| entries[node.index() as usize].moved == frame)
        {
            self.input.ime.ask = true;
            self.input.ime.owed = true;
        }
    }

    /// What the host's text client answers from, when it changed since
    /// the last take or a text input was dispatched since (then even with
    /// nothing changed, so the host learns how far the core has read).
    /// Take it after each frame, and at the end of a dispatch no frame
    /// follows (an occluded window). The owner is asked first when a
    /// trigger fired (see the module doc); with none, a take costs a few
    /// loads. The rects are in window coordinates; `geometry_ok` is the
    /// host's to set.
    pub fn take_ime(&mut self) -> Option<ImeSnapshot> {
        self.follow_owner();
        if self.input.ime.ask {
            self.ask_text();
        }
        if !self.input.ime.owed {
            return None;
        }
        let ime = &self.input.ime;
        let (text, origin) = match (ime.answer, self.input.ime_owner) {
            (Some(answer), Some(owner)) => {
                let origin = self.origin_of(owner);
                (Some(answer.offset(origin.x, origin.y)), origin)
            }
            _ => (None, ime.origin),
        };
        let ime = &mut self.input.ime;
        ime.owed = false;
        ime.origin = origin;
        Some(ImeSnapshot {
            text,
            owner: self.input.ime_owner.map_or(0, pack),
            seq: ime.seq,
            barrier: ime.barrier,
            foreign: ime.foreign,
            geometry_ok: true,
        })
    }

    /// Owe a publish: the next take asks the owner and publishes, changed
    /// or not. For a host that could not use its last take (one made while
    /// its window was covered, with no measured rects).
    pub fn owe_ime(&mut self) {
        self.input.ime.ask = true;
        self.input.ime.owed = true;
    }

    /// Text inputs dropped because they continued a composition that had
    /// ended (see the module doc).
    pub const fn ime_dead(&self) -> u64 {
        self.input.ime.dead
    }

    /// How many times the owner was asked for its answer.
    #[cfg(test)]
    pub(in crate::phase) const fn ime_asks(&self) -> u64 {
        self.input.ime.asks
    }
}
