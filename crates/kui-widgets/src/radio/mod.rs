//! [`RadioList`]: one choice of a few, all of them in sight.

use std::marker::PhantomData;
use std::sync::Arc;

use kui_core::cells::{ByPtr, Local};
use kui_core::input::{
    Button as PointerButton, CursorIcon, Event, Handled, Key, Modifiers, NamedKey, Point,
};
use kui_core::layout::{Align2, Size};
use kui_core::node::{LaneBits, MountSpec};
use kui_core::paint::CornerRadii;
use kui_core::phase::{
    Body, CursorCx, EventCx, InitCx, Lease, MeasureCx, PAINT, PaintCx, Rd, StateId, lane,
};
use kui_text::StyleId;

use crate::change::{Bind, Change, OnChange, Put, ValueSource};
use crate::control::{control_cursor, control_spec};
use crate::feel::{Finish, Part, PartDraw, State, paint_part};
use crate::kinds;
use crate::look::{WidgetInput, WidgetProps};
use crate::text::Text;
use crate::theme::Token;
use crate::widget::Widget;

/// The Paint lane, marked when a row's look changes.
const PAINT_LANE: LaneBits = LaneBits::from_bits(1 << PAINT);
/// The most options a list takes: more belong in a pop-up button.
pub const MAX_RADIO_OPTIONS: usize = 16;
/// The smallest height of a row, in points: a control's hit target.
const MIN_ROW: f32 = 20.0;
/// The space between two rows, in points.
const ROW_GAP: f32 = 8.0;
/// The space between a circle's hit square and its label, in points.
const LABEL_GAP: f32 = 6.0;
/// What stands left of a label.
const LABEL_X: f32 = MIN_ROW + LABEL_GAP;
/// The side of the chosen row's dot, in points.
const DOT: f32 = 8.0;

/// The words of a [`RadioList`]'s options, top to bottom.
///
/// A list that never changes is a `&[..]` of constants. One made at run
/// time, or in the user's language, is made once in the app's state, as a
/// [`Text`] is, and handed on by pointer: `ByPtr::new(Arc::from(texts))`.
#[derive(Debug, PartialEq)]
pub enum RadioOptions {
    /// Constants, compared by value.
    Static(&'static [&'static str]),
    /// Made at run time, compared by pointer.
    Shared(ByPtr<Arc<[Text]>>),
}

// By hand: a shared pointer is handed on by name (`ByPtr::share`).
impl Clone for RadioOptions {
    fn clone(&self) -> Self {
        match self {
            Self::Static(options) => Self::Static(options),
            Self::Shared(options) => Self::Shared(options.share()),
        }
    }
}

impl RadioOptions {
    /// How many there are.
    #[must_use]
    pub fn len(&self) -> usize {
        match self {
            Self::Static(options) => options.len(),
            Self::Shared(options) => options.len(),
        }
    }

    /// Whether there is none.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Their words, in order.
    fn iter(&self) -> impl Iterator<Item = &str> {
        (0..self.len()).map(|row| match self {
            Self::Static(options) => options[row],
            Self::Shared(options) => options[row].as_str(),
        })
    }
}

impl From<&'static [&'static str]> for RadioOptions {
    fn from(options: &'static [&'static str]) -> Self {
        Self::Static(options)
    }
}

impl<const N: usize> From<&'static [&'static str; N]> for RadioOptions {
    fn from(options: &'static [&'static str; N]) -> Self {
        Self::Static(options)
    }
}

impl From<ByPtr<Arc<[Text]>>> for RadioOptions {
    fn from(options: ByPtr<Arc<[Text]>>) -> Self {
        Self::Shared(options)
    }
}

/// A list of radio buttons: one choice of a few (at most
/// [`MAX_RADIO_OPTIONS`]), each a circle and its label, all in sight.
///
/// The choice is an option's index, a `u8`. [`RadioList::bind`] reads and
/// writes a `Local<u8>` through a lens; [`RadioList::of`] reads any `u8`
/// source, and [`RadioList::then`] hands each [`Change`] to the app, which
/// decides. An index past the last option chooses none.
///
/// The list is one Tab stop, with Full Keyboard Access on, as a control
/// is. A click on a circle or its label chooses that
/// row, as the button comes up: a press that is cancelled, or leaves the
/// row, chooses nothing. The arrows choose the next or the previous row,
/// past any that is off, and stop at the ends; Home and End choose the
/// first and the last; Space, on its release, chooses the first when none
/// is chosen. Enter passes on to an ancestor that takes keys (a form's
/// submit). A click does not move the focus to it, as on macOS.
///
/// It takes the width it is offered, and a label that does not fit wraps or
/// is cut, as its style says (every row is then as tall as the tallest);
/// offered none (in a row), it is as wide as its widest label. A pop-up with
/// no width of its own offers it the window's: give that one a width. It
/// reads its choice in Paint, so a change costs one Paint and lays nothing
/// out.
///
/// ```
/// use kui_core::cells::Local;
/// use kui_core::phase::StateId;
/// use kui_text::StyleId;
/// use kui_widgets::{RadioList, Ui};
///
/// kui_core::state! {
///     struct Prefs {
///         sort: Local<u8>,
///     }
/// }
///
/// fn view(ui: &mut Ui<'_>, prefs: StateId<Prefs>, body: StyleId) {
///     ui.add(RadioList::bind(
///         Prefs::sort(prefs),
///         body,
///         &["Name", "Date", "Amount"],
///     ));
/// }
/// # let _ = view;
/// ```
#[derive(Debug, Clone, PartialEq)]
pub struct RadioList<V = u8, C = (), Off = ()> {
    value: V,
    on_change: C,
    off: Off,
    style: StyleId,
    options: RadioOptions,
    gap: f32,
    enabled: bool,
}

impl RadioList {
    /// A list showing `value` (a `u8`, or a lens on a `u8` cell) over
    /// `options` in `style`. It changes nothing itself: [`Self::then`]
    /// hands each change to the app.
    ///
    /// # Panics
    ///
    /// With more than [`MAX_RADIO_OPTIONS`] options.
    #[must_use]
    pub fn of<V: ValueSource<u8>>(
        value: V,
        style: StyleId,
        options: impl Into<RadioOptions>,
    ) -> RadioList<V> {
        Self::made(value, (), style, options.into())
    }

    fn made<V, C>(
        value: V,
        on_change: C,
        style: StyleId,
        options: RadioOptions,
    ) -> RadioList<V, C> {
        assert!(
            options.len() <= MAX_RADIO_OPTIONS,
            "a RadioList takes at most 16 options: more belong in a pop-up button"
        );
        RadioList {
            value,
            on_change,
            off: (),
            style,
            options,
            gap: ROW_GAP,
            enabled: true,
        }
    }

    /// A list bound to a `Local<u8>`: it reads the cell through `lens` and
    /// writes the index the user chose into it, in the input's own frame.
    ///
    /// # Panics
    ///
    /// As [`Self::of`].
    #[must_use]
    pub fn bind<B: Bind<u8>>(
        lens: B,
        style: StyleId,
        options: impl Into<RadioOptions>,
    ) -> RadioList<B::Read, Put<B>> {
        Self::made(lens.source(), Put(lens), style, options.into())
    }
}

impl<V: ValueSource<u8>, C: OnChange<u8>, Off: ValueSource<u32>> RadioList<V, C, Off> {
    /// Also runs `also` with each change, after what the list does already
    /// (for a bound list, after the cell is written).
    #[must_use]
    pub fn then<A: OnChange<u8>>(self, also: A) -> RadioList<V, (C, A), Off> {
        RadioList {
            value: self.value,
            on_change: (self.on_change, also),
            off: self.off,
            style: self.style,
            options: self.options,
            gap: self.gap,
            enabled: self.enabled,
        }
    }

    /// The options that are off, a mask read in Paint and at each input:
    /// bit `i` turns option `i` off. A row that is off is drawn disabled
    /// and cannot be chosen; one chosen before it went off stays chosen.
    #[must_use]
    pub fn disabled<Y: ValueSource<u32>>(self, off: Y) -> RadioList<V, C, Y> {
        RadioList {
            value: self.value,
            on_change: self.on_change,
            off,
            style: self.style,
            options: self.options,
            gap: self.gap,
            enabled: self.enabled,
        }
    }

    /// The space between two rows, in points: 8 unless set.
    #[must_use]
    pub const fn gap(mut self, gap: f32) -> Self {
        self.gap = gap;
        self
    }

    /// Enabled or not: a disabled list draws every row disabled and asks
    /// for nothing.
    #[must_use]
    pub const fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    /// What the list says of itself: the one place its choice and its
    /// options' states are read for its look. Each row's name is its label.
    fn facts(&self, rd: &Rd<'_, lane::Paint>) -> Facts {
        Facts {
            count: self.options.len(),
            chosen: usize::from(self.value.read_value(rd)),
            off: if self.enabled {
                self.off.read_value(rd)
            } else {
                u32::MAX
            },
        }
    }
}

/// A list's choice and which of its options are off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Facts {
    count: usize,
    /// Past the last option, none is chosen.
    chosen: usize,
    off: u32,
}

impl Facts {
    const fn on(self, row: usize) -> bool {
        row < self.count && self.off & (1 << row) == 0
    }

    /// The first enabled row of `rows`, if any.
    fn first(self, mut rows: impl Iterator<Item = usize>) -> Option<usize> {
        rows.find(|&row| self.on(row))
    }

    /// The row `key` chooses: the next or previous enabled one with no
    /// wrap, or the first or last. With none chosen, the arrows choose the
    /// first enabled row.
    fn by_key(self, key: NamedKey) -> Option<usize> {
        let none = self.chosen >= self.count;
        match key {
            NamedKey::ArrowDown
            | NamedKey::ArrowRight
            | NamedKey::ArrowUp
            | NamedKey::ArrowLeft
                if none =>
            {
                self.first(0..self.count)
            }
            NamedKey::ArrowDown | NamedKey::ArrowRight => self.first(self.chosen + 1..self.count),
            NamedKey::ArrowUp | NamedKey::ArrowLeft => self.first((0..self.chosen).rev()),
            NamedKey::Home => self.first(0..self.count),
            NamedKey::End => self.first((0..self.count).rev()),
            _ => None,
        }
    }

    /// The row the focus ring stands on: the chosen one, else the first
    /// that can be chosen.
    fn focused(self) -> Option<usize> {
        if self.chosen < self.count {
            Some(self.chosen)
        } else {
            self.first(0..self.count)
        }
    }
}

kui_core::state! {
    /// Where a list's rows lie, in a state its node owns: Measure's
    /// committed run writes it. A parent may also ask the list's size at
    /// another width and not commit it; the core drops that run's write,
    /// which a plain `Cell` would keep.
    struct Laid {
        rows: Local<Rows>,
    }
}

/// Where the rows lie, as Measure found it: an input finds its row by it.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Rows {
    /// A row's height, and the distance from one row to the next.
    height: f32,
    pitch: f32,
    /// Each row's target ends here: its label's right edge.
    ends: [f32; MAX_RADIO_OPTIONS],
}

impl Rows {
    const NONE: Self = Self {
        height: 0.0,
        pitch: 0.0,
        ends: [0.0; MAX_RADIO_OPTIONS],
    };

    /// The row `at` is on: over its circle or its label.
    fn at(&self, at: Point, count: usize) -> Option<usize> {
        (0..count).find(|&row| {
            let top = row as f32 * self.pitch;
            (0.0..self.ends[row]).contains(&at.x) && (top..top + self.height).contains(&at.y)
        })
    }
}

impl<V: ValueSource<u8>, C: OnChange<u8>, Off: ValueSource<u32>> Widget for RadioList<V, C, Off> {
    type Body = RadioListBody<V, C, Off>;

    fn spec(&self) -> MountSpec {
        // A row's circle and its dot; the chassis' own reserve holds one
        // circle and the ring.
        let rows = u32::try_from(self.options.len()).unwrap_or(0);
        let mut spec = control_spec(
            kinds::RADIO_LIST,
            Part::RADIO.chassis(),
            rows * (Part::RADIO.cap() + 1),
            self.enabled,
            None,
        );
        for option in self.options.iter() {
            let glyphs = u32::try_from(option.len()).unwrap_or(u32::MAX);
            spec.reserve = spec.reserve.glyph_run(glyphs);
        }
        spec.init()
    }

    fn make() -> RadioListBody<V, C, Off> {
        RadioListBody {
            laid: None,
            over: None,
            pressed: None,
            taken: false,
            released: false,
            space: false,
            ring: false,
            off: 0,
            widget: PhantomData,
        }
    }
}

/// [`RadioList`]'s body: which row the pointer is over and holds, and where
/// its rows lie.
pub struct RadioListBody<V, C, Off> {
    /// Its node's own state, from its first Build on.
    laid: Option<StateId<Laid>>,
    over: Option<usize>,
    /// The row a primary press began on, until it leaves it.
    pressed: Option<usize>,
    /// The primary press held now began on a row: the list's, wherever it
    /// goes, so no ancestor acts on it.
    taken: bool,
    /// The press that just ended was the list's, and so is its click.
    released: bool,
    /// Space is held.
    space: bool,
    /// Focused by the keyboard.
    ring: bool,
    /// The options that were off as last drawn.
    off: u32,
    widget: PhantomData<Holds<V, C, Off>>,
}

/// What a [`RadioListBody`] stands for: its widget's type parameters, held
/// as a function's output so the body is `Send` and covariant whatever
/// they are.
type Holds<V, C, Off> = fn() -> (V, C, Off);

impl<V, C, Off> RadioListBody<V, C, Off> {
    /// Row `row`'s look: off beats all, then chosen, then the pointer.
    fn state(&self, facts: Facts, row: usize) -> State {
        if !facts.on(row) {
            State::Disabled
        } else if facts.chosen == row {
            State::Selected
        } else if self.pressed == Some(row) {
            State::Pressed
        } else if self.over == Some(row) {
            State::Hover
        } else {
            State::Idle
        }
    }

    /// Let every press go, choosing nothing.
    const fn release(&mut self) {
        self.pressed = None;
        self.space = false;
    }

    /// Take a key: whether it was the list's, and the row it chooses.
    fn key(&mut self, event: &Event<'_>, facts: Facts, enabled: bool) -> (Handled, Option<usize>) {
        let Event::Key {
            key: Key::Named(key),
            pressed,
            repeat,
            modifiers,
            ..
        } = *event
        else {
            return (Handled::No, None);
        };
        match key {
            // Space arms with no modifier held; its up chooses whatever is
            // held by then.
            NamedKey::Space if pressed && enabled => {
                self.space |= !repeat && modifiers == Modifiers::NONE;
                let handled = if self.space {
                    Handled::Yes
                } else {
                    Handled::No
                };
                (handled, None)
            }
            NamedKey::Space if !pressed && std::mem::take(&mut self.space) && enabled => {
                let none = facts.chosen >= facts.count;
                let first = none.then(|| facts.first(0..facts.count)).flatten();
                (Handled::Yes, first)
            }
            NamedKey::ArrowDown
            | NamedKey::ArrowRight
            | NamedKey::ArrowUp
            | NamedKey::ArrowLeft
            | NamedKey::Home
            | NamedKey::End
                if pressed && enabled && modifiers == Modifiers::NONE =>
            {
                self.ring = true;
                (Handled::Yes, facts.by_key(key))
            }
            _ => (Handled::No, None),
        }
    }

    /// Where the rows lie, for an input.
    fn rows(&self, lease: &Lease<'_>) -> Rows {
        let laid = self.laid.and_then(|laid| lease.state(laid));
        laid.map_or(Rows::NONE, |laid| *laid.rows.get(lease))
    }
}

impl<V: ValueSource<u8>, C: OnChange<u8>, Off: ValueSource<u32>> Body for RadioListBody<V, C, Off> {
    fn init(&mut self, cx: &mut InitCx<'_>) {
        self.laid = cx.state(|s| Laid {
            rows: s.local(Rows::NONE),
        });
    }

    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let list = rd.widget::<RadioList<V, C, Off>>();
        let offered = cx.constraints().max.width;
        let room = (offered - LABEL_X).max(0.0);
        let mut rows = Rows {
            height: MIN_ROW,
            ..Rows::NONE
        };
        let (mut widest, mut baseline) = (0.0_f32, None);
        for (option, end) in list.options.iter().zip(&mut rows.ends) {
            let label = cx.text_within(option, list.style, room);
            *end = LABEL_X + label.size.width;
            widest = widest.max(*end);
            rows.height = rows.height.max(label.size.height);
            baseline = baseline.or_else(|| {
                let first = label.first_baseline?;
                Some((first, label.size.height))
            });
        }
        // In whole device pixels, as every container's gap is.
        let scale = cx.scale();
        let gap = (list.gap * scale).round() / scale;
        rows.pitch = rows.height + gap;
        if let Some(laid) = self.laid {
            cx.update(laid, move |laid, marks| {
                let _ = laid.rows.set(marks, rows);
            });
        }
        if let Some((first, height)) = baseline {
            cx.set_baseline(0.5 * (rows.height - height) + first);
        }
        let count = list.options.len() as f32;
        let height = (count * rows.pitch - gap).max(0.0);
        let width = if offered.is_finite() { offered } else { widest };
        cx.constraints().constrain(Size::new(width, height))
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let list = rd.widget::<RadioList<V, C, Off>>();
        let look = list.look;
        let facts = list.facts(rd);
        // A recheck draws as Paint would and changes nothing.
        if !cx.is_recheck() {
            if !list.enabled {
                self.release();
            }
            self.off = facts.off;
        }
        let laid = self.laid.map(|laid| *rd.local(&rd.state(laid).rows));
        let (rows, scale) = (laid.unwrap_or(Rows::NONE), cx.scale());
        let snap = |v: f32| (v * scale).round() / scale;
        let layout = look.layout(rd, Part::RADIO);
        let side = layout.min.width.max(layout.min.height).min(MIN_ROW);
        let left = snap(0.5 * (MIN_ROW - side));
        let ring = Part::RADIO.ring().filter(|_| self.ring && list.enabled);
        let room = (cx.committed_max_width() - LABEL_X).max(0.0);
        for (row, option) in list.options.iter().enumerate() {
            let center = row as f32 * rows.pitch + 0.5 * rows.height;
            let top = snap(center - 0.5 * side);
            let (state, chosen) = (self.state(facts, row), facts.chosen == row);
            let finish = if chosen {
                Finish::Primary
            } else {
                Finish::Neutral
            };
            let recipe = look.recipe(rd, Part::RADIO, finish);
            let ring = ring
                .filter(|_| facts.focused() == Some(row))
                .map(|ring| look.recipe(rd, ring, Finish::Neutral));
            let circle = [left, top, left + side, top + side];
            let ink = paint_part(cx, look, PartDraw::new(recipe, state, circle).ring(ring));
            let on = facts.on(row);
            if chosen {
                // Off and chosen keeps its dot, muted, as a checkbox its
                // mark.
                let ink = if on { ink } else { Token::Muted };
                let inset = 0.5 * (side - DOT);
                let (x, y) = (left + inset, top + inset);
                let dot = CornerRadii::all(0.5 * DOT);
                cx.fill_rrect([x, y, x + DOT, y + DOT], dot, look.paint(ink));
            }
            let ink = if on { Token::Text } else { Token::Muted };
            cx.text_str_within(
                [LABEL_X, center],
                option,
                list.style,
                room,
                Align2::LEFT_CENTER,
                look.paint(ink),
            );
        }
    }

    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        let Some(list) = cx.widget::<RadioList<V, C, Off>>() else {
            return Handled::No;
        };
        let (value, on_change, enabled) = (list.value, list.on_change, list.enabled);
        let (off, count) = (list.off, list.options.len());
        // A list whose choice's state is gone asks for nothing.
        let Some(from) = value.peek_value(cx.lease()) else {
            return Handled::No;
        };
        let facts = Facts {
            count,
            chosen: usize::from(from),
            off: if enabled {
                off.peek_value(cx.lease()).unwrap_or(0)
            } else {
                u32::MAX
            },
        };
        let looks = |body: &Self| {
            let row = |row: Option<usize>| row.map(|row| (row, body.state(facts, row)));
            (row(body.over), row(body.pressed), body.ring)
        };
        let before = looks(self);
        let rows = self.rows(cx.lease());
        let under = |at: Point| rows.at(at, count);
        let mut choose = None;
        let mut handled = Handled::No;
        match *event {
            Event::Move { at } => {
                self.over = under(at);
                // Off its row, the press is let go and will choose nothing.
                self.pressed = self.pressed.filter(|&row| self.over == Some(row));
            }
            Event::Leave => {
                self.over = None;
                self.taken = false;
            }
            Event::Down { button, at, .. } => {
                self.over = under(at);
                self.ring = false;
                if button == PointerButton::Primary {
                    self.released = false;
                    self.taken = self.over.is_some();
                    self.pressed = self.over.filter(|&row| facts.on(row));
                    if self.taken {
                        handled = Handled::Yes;
                        cx.capture();
                    }
                }
            }
            Event::Up { button, at, .. } => {
                self.over = under(at);
                if button == PointerButton::Primary {
                    let held = self.pressed.take();
                    choose = held.filter(|&row| self.over == Some(row) && facts.on(row));
                    self.released = std::mem::take(&mut self.taken);
                    if self.released {
                        handled = Handled::Yes;
                    }
                }
            }
            // The gestures of a press that began on a row are its own,
            // wherever it ended, so a clickable ancestor never acts on a
            // choice. One that began beside the labels goes on up.
            Event::Click { button, .. } if button == PointerButton::Primary && self.released => {
                handled = Handled::Yes;
            }
            Event::DragStart { button, .. } | Event::LongPress { button, .. }
                if button == PointerButton::Primary && self.taken =>
            {
                handled = Handled::Yes;
            }
            Event::Cancel => {
                self.release();
                self.taken = false;
            }
            Event::FocusGained { visible, .. } => self.ring = visible,
            Event::FocusLost => {
                self.ring = false;
                self.space = false;
            }
            Event::Key { .. } => (handled, choose) = self.key(event, facts, enabled),
            _ => {}
        }
        if looks(self) != before {
            let node = cx.node();
            cx.lease().dirty(node, PAINT_LANE);
        }
        if let Some(to) = choose.and_then(|row| u8::try_from(row).ok())
            && to != from
        {
            on_change.change(cx.lease(), Change { from, to });
        }
        handled
    }

    fn cursor(&self, cx: &CursorCx<'_>) -> Option<CursorIcon> {
        let list = cx.widget::<RadioList<V, C, Off>>()?;
        let row = self.over?;
        Some(control_cursor(list.enabled && self.off & (1 << row) == 0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOWN: NamedKey = NamedKey::ArrowDown;
    const UP: NamedKey = NamedKey::ArrowUp;

    /// Four options, `chosen` chosen, `off` off.
    const fn four(chosen: usize, off: u32) -> Facts {
        Facts {
            count: 4,
            chosen,
            off,
        }
    }

    /// The arrows pass a row that is off, and stop at the ends.
    #[test]
    fn the_arrows_pass_rows_that_are_off_and_never_wrap() {
        assert_eq!(four(0, 0).by_key(DOWN), Some(1));
        assert_eq!(four(0, 0b0010).by_key(DOWN), Some(2), "past the second");
        assert_eq!(four(3, 0b0100).by_key(UP), Some(1), "past the third");
        assert_eq!(four(3, 0).by_key(DOWN), None, "no wrap at the end");
        assert_eq!(four(0, 0).by_key(UP), None, "nor at the start");
        assert_eq!(four(2, 0b1000).by_key(DOWN), None, "only a row that is off");
        assert_eq!(four(1, 0).by_key(NamedKey::ArrowRight), Some(2));
        assert_eq!(four(1, 0).by_key(NamedKey::ArrowLeft), Some(0));
    }

    /// Home and End go to the ends that can be chosen; with none chosen the
    /// arrows start at the first.
    #[test]
    fn the_ends_and_a_list_with_none_chosen() {
        assert_eq!(four(2, 0b0001).by_key(NamedKey::Home), Some(1));
        assert_eq!(four(0, 0b1000).by_key(NamedKey::End), Some(2));
        assert_eq!(four(200, 0b0001).by_key(DOWN), Some(1));
        assert_eq!(four(200, 0b0001).by_key(UP), Some(1));
        assert_eq!(four(200, 0b0001).focused(), Some(1));
        assert_eq!(four(2, 0b0100).focused(), Some(2), "the chosen, though off");
        assert_eq!(four(200, 0b1111).by_key(DOWN), None, "all are off");
    }
}
