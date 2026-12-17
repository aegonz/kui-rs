//! The rows' node: draws every label and separator once, and is the one
//! node of a menu with input and focus.
//!
//! **Input.** A move puts the pointer in charge at its place in the port
//! (its `at` plus the port's offset as the last frame drew it, so a wheel
//! earlier in the same batch does not shift it); beside the rows' width it
//! highlights nothing, and a leave hands the highlight back to nobody. A
//! primary press on the rows takes the pointer: its moves highlight as
//! moves do, and its release picks the row under it (none beside or past
//! the port). A release with no press on the rows picks nothing: a press
//! that began elsewhere (a menu opened under the pointer at a press) leaves
//! the menu open, and a pop-up button that hands its press over will say
//! so (E2b).
//!
//! The arrow keys, Home, End, Page Up and Page Down put the keys in charge
//! on the next row that can be picked, and reveal it. Enter and Space pick
//! the highlighted row where the port shows it; the keys' row scrolled
//! away (by the bar), they bring it back instead. A letter, with Shift or
//! nothing held, is typed ahead: the keys go to the first row that can be
//! picked whose label starts with the word, from the key stamps alone (no
//! timer); a held letter types once, and while a word is being typed Space
//! is a letter, not a pick. A menu-bar command or a
//! Command or Control chord closes the menu and is not handled, so it goes
//! on to the window's hotkeys; a modifier key's own press or release, and a
//! held command's repeat, close nothing. A modifier already held when the
//! menu took the keys (a Control-click's Control) is no part of a key:
//! with it still held, the arrows move and Enter picks; pressed again, it
//! makes a chord. A key the rows leave while a Command or a Control held
//! from the opening is down is still a chord to the person holding it: it
//! closes the menu and goes on. A menu-bar command still closes the menu,
//! whatever was held at the opening. A hotkey node that preempts
//! (`MountSpec::hotkeys_preempt`) hears a chord first: one it handles never
//! reaches the menu, which stays open (a limit).

use std::marker::PhantomData;

use kui_core::input::{Button, Event, Handled, Key, Modifiers, NamedKey, Point};
use kui_core::layout::{Align2, Size};
use kui_core::node::{MountSpec, NodeFlags, NodeId, SegmentSpec};
use kui_core::overlay::Reason;
use kui_core::phase::{Action, Body, EventCx, MeasureCx, PaintCx, PlaceCx, Rd, StateId, lane};
use kui_text::StyleId;

use super::items::MenuRows;
use super::layout::Step;
use super::list::{PortView, Sizing, highlighted};
use super::shortcut::{KeyRules, shortcut_text};
use super::typeahead::{TypeAhead, Typed};
use super::{
    CHECK_COLUMN, END_PADDING, INSET, InCharge, MenuItems, MenuState, RowKind, RowMask, TRAIL,
};
use crate::kinds;
use crate::look::{Look, WidgetInput, WidgetProps};
use crate::theme::{Token, Tone};
use crate::widget::Widget;

/// The rows' props.
pub(crate) struct Rows<S, M, T> {
    pub(crate) st: StateId<MenuState>,
    pub(crate) items: MenuItems<T>,
    pub(crate) pick: Action<S, M, T>,
    pub(crate) size: Sizing,
    pub(crate) enabled: RowMask,
    pub(crate) checked: RowMask,
}

impl<S, M: PartialEq, T: PartialEq> PartialEq for Rows<S, M, T> {
    fn eq(&self, other: &Self) -> bool {
        self.st == other.st
            && self.items == other.items
            && self.pick == other.pick
            && self.size == other.size
            && self.enabled == other.enabled
            && self.checked == other.checked
    }
}

impl<S, M, T> Widget for Rows<S, M, T>
where
    S: Send + 'static,
    M: Copy + PartialEq + Send + 'static,
    T: Copy + PartialEq + Send + Sync + 'static,
{
    type Body = RowsBody<S, M, T>;

    fn spec(&self) -> MountSpec {
        MountSpec {
            flags: NodeFlags::FOCUSABLE
                | NodeFlags::KEYS
                | NodeFlags::POINTER
                | NodeFlags::TEXT_ENTRY,
            reserve: self.items.rows.reserve,
            ..MountSpec::new(kinds::MENU_ROWS).segment(SegmentSpec::default())
        }
    }

    fn make() -> RowsBody<S, M, T> {
        RowsBody {
            seen: None,
            pressed: false,
            stale: Modifiers::NONE,
            ahead: TypeAhead::default(),
            _props: PhantomData,
        }
    }
}

/// The rows' body: the list its Place last saw, to follow the keys' row
/// to its value when the list changes while the menu is open, whether a
/// primary press on the rows waits for its release, the modifiers held
/// since before the rows took the keys, and the word typed ahead.
pub(crate) struct RowsBody<S, M, T> {
    seen: Option<MenuItems<T>>,
    pressed: bool,
    stale: Modifiers,
    /// The word typed ahead so far.
    ahead: TypeAhead,
    _props: PhantomData<fn() -> (S, M)>,
}

impl<S, M, T> Body for RowsBody<S, M, T>
where
    S: Send + 'static,
    M: Copy + PartialEq + Send + 'static,
    T: Copy + PartialEq + Send + Sync + 'static,
{
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let rows = rd.widget::<Rows<S, M, T>>();
        let width = rows.size.width(&rows.items.rows, cx);
        Size::new(width, rows.items.rows.layout.height())
    }

    fn place(&mut self, rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        let rows = rd.widget::<Rows<S, M, T>>();
        let items = &rows.items;
        let Some(seen) = self.seen.replace(items.clone()) else {
            return;
        };
        if seen == *items {
            return;
        }
        let now = items.clone();
        // The keys' row follows its value into the new list, or the keys
        // let go; a pointer's place stays.
        cx.update(rows.st, move |state: &mut MenuState, marks| {
            let next = match *state.in_charge.current() {
                InCharge::Keys(row) => seen
                    .value(row)
                    .and_then(|value| now.position(value))
                    .map_or(InCharge::Nobody, InCharge::Keys),
                other => other,
            };
            state.in_charge.set(marks, next);
        });
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let rows = rd.widget::<Rows<S, M, T>>();
        let draw = Draw {
            look: rows.look,
            style: rows.size.style,
            enabled: rows.enabled,
            checked: rows.checked,
        };
        paint_rows(cx, &rows.items.rows, draw);
    }

    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        let Some(rows) = cx.widget::<Rows<S, M, T>>() else {
            return Handled::No;
        };
        let rows = &rows.widget;
        match *event {
            Event::Move { at } => {
                point(cx, rows, at);
                Handled::Yes
            }
            Event::Wheel { at, delta, .. } => {
                // A still wheel (a gesture's start) is no move of the
                // pointer's; the scroll goes on as ever.
                if delta.y != 0.0 || delta.x != 0.0 {
                    point(cx, rows, at);
                }
                Handled::No
            }
            Event::Leave => {
                let _ = cx.update(rows.st, |state, marks| {
                    if matches!(*state.in_charge.current(), InCharge::Pointer(_)) {
                        state.in_charge.set(marks, InCharge::Nobody);
                    }
                });
                Handled::Yes
            }
            Event::Down { button, .. } => {
                if button == Button::Primary {
                    // The rows track the press: its moves and its up come
                    // here wherever the pointer goes.
                    self.pressed = true;
                    cx.capture();
                    Handled::Yes
                } else {
                    Handled::No
                }
            }
            Event::Up { button, at, .. } => {
                if button != Button::Primary {
                    return Handled::No;
                }
                let pressed = std::mem::take(&mut self.pressed);
                point(cx, rows, at);
                if pressed && let Some(row) = current(cx, rows) {
                    pick(cx, rows, row);
                }
                Handled::Yes
            }
            Event::Cancel => {
                self.pressed = false;
                Handled::No
            }
            Event::Command { repeat, .. } => {
                // A held chord's repeat closes nothing: the menu opened
                // after its press.
                if !repeat {
                    let _ = cx.dismiss(Reason::Key);
                }
                Handled::No
            }
            // A modifier's own press or release asks nothing of the rows.
            // A press makes it part of a key again; a key whose modifiers
            // lack one held from before tells it was let go. Its own flag
            // may be in `modifiers` or not, as the host sends it.
            Event::Key {
                key,
                pressed,
                modifiers,
                ..
            } if is_modifier(key) => {
                self.stale = both(self.stale, modifiers);
                if pressed {
                    self.stale = without(self.stale, modifier_of(key));
                }
                Handled::No
            }
            Event::Key {
                key,
                pressed: true,
                repeat,
                modifiers,
                text,
                ..
            } => {
                self.stale = both(self.stale, modifiers);
                let chord = is_chord(modifiers);
                let modifiers = without(modifiers, self.stale);
                let at = cx.stamp().os;
                let handled = match typed_char(key, text, modifiers, self.ahead.typing(at)) {
                    // A held letter types it once.
                    Some(_) if repeat => Handled::Yes,
                    Some(c) => {
                        type_ahead(cx, rows, &mut self.ahead, c, at);
                        Handled::Yes
                    }
                    None => {
                        self.ahead.clear();
                        key_down(cx, rows, key, repeat, modifiers)
                    }
                };
                // A key the rows leave, with a Command or a Control held
                // from before they took the keys (a Command-click, then
                // K), is a chord to the person holding it: as any chord,
                // it closes the menu before it goes on. A chord pressed
                // fresh was closed by `key_down` already.
                if chord && !is_chord(modifiers) && handled == Handled::No {
                    let _ = cx.dismiss(Reason::Key);
                }
                handled
            }
            Event::FocusGained { .. } => {
                // What is held now was pressed before the rows took the
                // keys: no part of a key while it stays held.
                self.stale = cx.held_modifiers();
                // The focus's reveal is the highlighted row, or else what
                // the port shows now: never the whole list, which would
                // scroll a menu opened scrolled back to its top.
                if let Some(row) = current(cx, rows) {
                    reveal(cx, &rows.items.rows, row);
                } else if let Some(port) =
                    cx.update(rows.st, |state, _| PortView::current(&mut state.scroll))
                    && port.height > 0.0
                {
                    let width = cx.size().width;
                    cx.reveal(Point::new(0.0, port.offset), Size::new(width, port.height));
                }
                Handled::No
            }
            _ => Handled::No,
        }
    }
}

/// A key pressed while the list has the focus.
fn key_down<S, M, T>(
    cx: &mut EventCx<'_>,
    rows: &Rows<S, M, T>,
    key: Key,
    repeat: bool,
    modifiers: Modifiers,
) -> Handled
where
    S: Send + 'static,
    M: Copy + PartialEq + Send + 'static,
    T: Copy + PartialEq + Send + Sync + 'static,
{
    if is_chord(modifiers) {
        // A chord no menu bar owns: as a menu-bar command. Its repeats
        // never come here: the core sends a repeat only to the node that
        // handled its press, and the rows handle no chord.
        let _ = cx.dismiss(Reason::Key);
        return Handled::No;
    }
    let Key::Named(named) = key else {
        return Handled::No;
    };
    let step = match named {
        NamedKey::ArrowDown => Step::Next,
        NamedKey::ArrowUp => Step::Back,
        NamedKey::Home => Step::First,
        NamedKey::End => Step::Last,
        NamedKey::PageDown => Step::PageDown,
        NamedKey::PageUp => Step::PageUp,
        NamedKey::Enter | NamedKey::Space if modifiers.is_empty() => {
            // A held key picks once: the menu closes at the first. The
            // keys' row picks where the port shows it; scrolled away, the
            // key brings it back.
            if !repeat && let Some((row, shown)) = current_shown(cx, rows) {
                if shown {
                    pick(cx, rows, row);
                } else {
                    reveal(cx, &rows.items.rows, row);
                }
            }
            return Handled::Yes;
        }
        _ => return Handled::No,
    };
    if !modifiers.is_empty() {
        return Handled::No;
    }
    let layout = &rows.items.rows.layout;
    let enabled = rows.enabled;
    let to = cx
        .update(rows.st, |state, marks| {
            let port = PortView::current(&mut state.scroll);
            let from = highlighted(*state.in_charge.current(), port, layout, enabled);
            let to = layout.step(from, step, enabled, port.height)?;
            state.in_charge.set(marks, InCharge::Keys(to));
            Some(to)
        })
        .flatten();
    if let Some(row) = to {
        reveal(cx, &rows.items.rows, row);
    }
    Handled::Yes
}

/// The letter a key types ahead (§5.5), if any: what it typed, one
/// character that is no control, with no modifier but Shift. A space is a
/// letter only while a word is being typed (`typing`); else it picks.
fn typed_char(key: Key, text: &str, modifiers: Modifiers, typing: bool) -> Option<char> {
    if !without(modifiers, Modifiers::SHIFT).is_empty() {
        return None;
    }
    let mut chars = text.chars();
    let c = chars.next().filter(|c| !c.is_control())?;
    if chars.next().is_some() || (matches!(key, Key::Named(NamedKey::Space)) && !typing) {
        return None;
    }
    (c != ' ' || typing).then_some(c)
}

/// The letter `c`, typed at `at`: the keys' row goes to the label the word
/// finds, if any.
fn type_ahead<S, M, T>(
    cx: &mut EventCx<'_>,
    rows: &Rows<S, M, T>,
    ahead: &mut TypeAhead,
    c: char,
    at: std::time::Instant,
) where
    S: Send + 'static,
    M: Copy + PartialEq + Send + 'static,
    T: Copy + PartialEq + Send + Sync + 'static,
{
    let list = &rows.items.rows;
    let from = current(cx, rows);
    let found = ahead.typed(
        c,
        at,
        from,
        list.labels.len(),
        |row| list.labels[row].as_str(),
        |row| list.layout.selectable(row, rows.enabled),
    );
    if let Typed::Row(to) = found {
        let _ = cx.update(rows.st, |state, marks| {
            state.in_charge.set(marks, InCharge::Keys(to));
        });
        reveal(cx, list, to);
    }
}

/// Whether `modifiers` make a chord of a key: Command or Control held.
const fn is_chord(modifiers: Modifiers) -> bool {
    modifiers.contains(Modifiers::SUPER) || modifiers.contains(Modifiers::CONTROL)
}

/// A modifier or lock key: pressed or released alone, it asks nothing of
/// the menu (as the core's own test, `phase/dispatch.rs`).
const fn is_modifier(key: Key) -> bool {
    matches!(
        key,
        Key::Named(
            NamedKey::Shift
                | NamedKey::Control
                | NamedKey::Alt
                | NamedKey::Super
                | NamedKey::CapsLock
                | NamedKey::NumLock
                | NamedKey::ScrollLock
        )
    )
}

/// The four modifiers, each with its key.
const MODIFIERS: [(NamedKey, Modifiers); 4] = [
    (NamedKey::Shift, Modifiers::SHIFT),
    (NamedKey::Control, Modifiers::CONTROL),
    (NamedKey::Alt, Modifiers::ALT),
    (NamedKey::Super, Modifiers::SUPER),
];

/// The modifier `key` is; none for a lock key.
fn modifier_of(key: Key) -> Modifiers {
    MODIFIERS
        .iter()
        .find_map(|&(named, bit)| (key == Key::Named(named)).then_some(bit))
        .unwrap_or(Modifiers::NONE)
}

/// The modifiers in both `a` and `b`.
fn both(a: Modifiers, b: Modifiers) -> Modifiers {
    let mut out = Modifiers::NONE;
    for (_, bit) in MODIFIERS {
        if a.contains(bit) && b.contains(bit) {
            out |= bit;
        }
    }
    out
}

/// The modifiers in `a` and not in `b`: a key's, less those held from
/// before the rows took the keys.
fn without(a: Modifiers, b: Modifiers) -> Modifiers {
    let mut out = Modifiers::NONE;
    for (_, bit) in MODIFIERS {
        if a.contains(bit) && !b.contains(bit) {
            out |= bit;
        }
    }
    out
}

/// The pointer's place beside the rows' width: no row is under it.
const BESIDE: f32 = -1.0;

/// Put the pointer in charge at `at`, in the rows' points: its place in
/// the port, from the port's offset as the last frame drew it (the one
/// `at` was hit-tested under); beside the rows' width (a release under a
/// capture), a place no row is under. Readers are marked only when the
/// highlighted row changes, or when the pointer takes charge.
fn point<S, M, T>(cx: &mut EventCx<'_>, rows: &Rows<S, M, T>, at: Point)
where
    S: Send + 'static,
    M: Copy + PartialEq + Send + 'static,
    T: Copy + PartialEq + Send + Sync + 'static,
{
    let node = cx.node();
    let port = port_of(cx, node);
    let [_, dy] = port.map_or([0.0, 0.0], |port| cx.lease().child_offset(port));
    let beside = !(at.x >= 0.0 && at.x < cx.size().width);
    let port_y = if beside { BESIDE } else { at.y + dy };
    let layout = &rows.items.rows.layout;
    let enabled = rows.enabled;
    let _ = cx.update(rows.st, |state, marks| {
        let port = PortView::current(&mut state.scroll);
        let before = *state.in_charge.current();
        let after = InCharge::Pointer(port_y);
        let changed = !matches!(before, InCharge::Pointer(_))
            || highlighted(before, port, layout, enabled)
                != highlighted(after, port, layout, enabled);
        state.in_charge.edit_if(marks, |cur| {
            *cur = after;
            ((), changed)
        });
    });
}

/// The port the rows sit in: their parent.
fn port_of(cx: &mut EventCx<'_>, node: NodeId) -> Option<NodeId> {
    cx.lease().nodes().ancestors(node).nth(1)
}

/// The highlighted row now, with the scroll as it is now.
fn current<S, M, T>(cx: &mut EventCx<'_>, rows: &Rows<S, M, T>) -> Option<usize>
where
    S: Send + 'static,
    M: Copy + PartialEq + Send + 'static,
    T: Copy + PartialEq + Send + Sync + 'static,
{
    current_shown(cx, rows).map(|(row, _)| row)
}

/// The highlighted row now, with the scroll as it is now, and whether the
/// port shows any of it.
fn current_shown<S, M, T>(cx: &mut EventCx<'_>, rows: &Rows<S, M, T>) -> Option<(usize, bool)>
where
    S: Send + 'static,
    M: Copy + PartialEq + Send + 'static,
    T: Copy + PartialEq + Send + Sync + 'static,
{
    let layout = &rows.items.rows.layout;
    let enabled = rows.enabled;
    cx.update(rows.st, |state, _marks| {
        let port = PortView::current(&mut state.scroll);
        let row = highlighted(*state.in_charge.current(), port, layout, enabled)?;
        let shown = layout
            .span(row)
            .is_some_and(|[top, bottom]| top < port.offset + port.height && bottom > port.offset);
        Some((row, shown))
    })
    .flatten()
}

/// Pick `row`: its value to the action, then the menu closes with
/// `Reason::Chosen`, in this event. Once: before the next input of the
/// batch the core hands the keys back to the focus the menu took them
/// from and cancels the rows' press, so no second Enter or release reaches
/// the rows.
fn pick<S, M, T>(cx: &mut EventCx<'_>, rows: &Rows<S, M, T>, row: usize)
where
    S: Send + 'static,
    M: Copy + PartialEq + Send + 'static,
    T: Copy + PartialEq + Send + Sync + 'static,
{
    if let Some(&value) = rows.items.value(row) {
        cx.lease().fire(&rows.pick, value);
    }
    let _ = cx.dismiss(Reason::Chosen);
}

/// Ask the scroll to show `row` with the end padding or a little of its
/// neighbours around it.
fn reveal(cx: &mut EventCx<'_>, rows: &MenuRows, row: usize) {
    let Some([top, bottom]) = rows.layout.span(row) else {
        return;
    };
    let top = (top - END_PADDING).max(0.0);
    let bottom = (bottom + END_PADDING).min(rows.layout.height());
    let width = cx.size().width;
    cx.reveal(Point::new(0.0, top), Size::new(width, bottom - top));
}

/// What the rows are drawn with, beside the list.
#[derive(Clone, Copy)]
struct Draw {
    look: Look,
    style: StyleId,
    enabled: RowMask,
    checked: RowMask,
}

/// Every row of `rows`: labels after the check column, in their tone (a
/// heading muted, a row that cannot be picked dimmed), an item's shortcut
/// muted and ending [`TRAIL`] before the highlight's right edge, separators
/// as a hairline. The checked rows' column is kept empty until the check
/// glyph exists (the glyph roles' PR).
fn paint_rows(cx: &mut PaintCx<'_>, rows: &MenuRows, draw: Draw) {
    let width = cx.size().width;
    let _checked = draw.checked;
    for row in 0..rows.layout.len() {
        let (Some(kind), Some([top, bottom])) = (rows.layout.kind(row), rows.layout.span(row))
        else {
            continue;
        };
        let middle = 0.5 * (top + bottom);
        match kind {
            RowKind::Separator => {
                let line = [
                    INSET,
                    middle - 0.5,
                    (width - INSET).max(INSET),
                    middle + 0.5,
                ];
                cx.fill_rect(line, draw.look.paint(Token::Hairline));
            }
            RowKind::Item | RowKind::Heading => {
                let label = rows.labels[row].as_str();
                if label.is_empty() {
                    continue;
                }
                let token = if kind == RowKind::Item && !draw.enabled.get(row) {
                    Token::MutedDim
                } else {
                    let tone = if kind == RowKind::Heading {
                        Tone::Muted
                    } else {
                        rows.tones[row]
                    };
                    tone.ink()
                };
                cx.text_str_within(
                    [INSET + CHECK_COLUMN, middle],
                    label,
                    draw.style,
                    f32::INFINITY,
                    Align2::LEFT_CENTER,
                    draw.look.paint(token),
                );
                if kind == RowKind::Item
                    && let Some(&Some(shortcut)) = rows.shortcuts.get(row)
                {
                    let ink = if draw.enabled.get(row) {
                        Tone::Muted.ink()
                    } else {
                        Token::MutedDim
                    };
                    cx.text_str_within(
                        [width - INSET - TRAIL, middle],
                        shortcut_text(shortcut, KeyRules::HERE).as_str(),
                        draw.style,
                        f32::INFINITY,
                        Align2::RIGHT_CENTER,
                        draw.look.paint(ink),
                    );
                }
            }
        }
    }
}
