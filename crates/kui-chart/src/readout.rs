//! The hover readout: the hovered category's card, in the overlay band over
//! the plot.
//!
//! One node, a root in the overlay band, as big as the plot and laid over
//! it; it takes no pointer. Its Paint reads the chart's memo of the hover
//! it draws ([`crate::hover::Hover::shown`]: the category, not the stack under the
//! pointer, so a move from one segment of a bar to the next repaints
//! nothing). While no hover is held it reads nothing else and draws
//! nothing, so a chart under no pointer adds nothing to the band. Over a
//! category it also reads the data, the ticks, the stacks the legend
//! hides, the target (with over and under) and the locale, so a value that
//! changes under a still pointer shows in that frame, and draws:
//! - the category's slot, lit across the plot;
//! - the card (the chart catalog's [`READOUT`] part, the tooltip's look by
//!   default): the category's label, then a line for each shown stack (the
//!   colour its bar is drawn in, its name and its exact amount), at most
//!   [`MAX_LINES`] and then `+n` for the rest, then the total of every
//!   shown stack under a rule on a stacked chart.
//!
//! The card sits beside the slot, past its end or before its start where
//! the plot ends, centred on the bars' far end, and is kept inside the
//! plot. It is laid out by sums: the names' column, the held category
//! labels' width and the figures' advances are measured in its Measure.
//! The Measure reads first whether a hover is held, and measures nothing
//! while none is: a chart not hovered measures no text at its mount, a
//! locale switch or a new category list, and measures in the frame the
//! pointer comes. While a hover is held it measures again only for a stack
//! list, a category list, a locale, a style or a scale; a move runs the
//! Paint alone, and the amounts draw from the numeric table, so a sweep
//! across up to [`MAX_X_LABELS`] categories that are not days shapes
//! nothing once the names have been drawn.
//!
//! **Past [`MAX_X_LABELS`] categories (an interim).** The category axis
//! holds one label in every few, so the Measure has not measured every
//! label a card may show. A card over a label the axis does not hold runs
//! the Measure in that frame too, which measures that label alone (shaping
//! it once, as a name is): the card is as wide as the label needs, and as
//! wide as a fresh mount draws it, whatever was hovered before. A day's
//! label is one shaped text, so a first sweep across a year of days shapes
//! about 340 texts, and allocates; a second shapes and allocates nothing
//! (`chart/hover_days_365`). Charts design 1.14 has dates drawn by parts,
//! shaping nothing; this stays until kui-locale's date parts land.

use std::cell::Cell as StdCell;
use std::marker::PhantomData;

use kui_core::cells::Local;
use kui_core::layout::{Align, Align2, EdgeInsets, Size};
use kui_core::node::{MountSpec, SegmentSpec};
use kui_core::numeric::{Num, NumBuf};
use kui_core::phase::{Body, Lens, MeasureCx, PaintCx, Rd, State, StateId, lane};
use kui_locale::{CivilDate, DateForm, DateText, Fixed, Locale};
use kui_records::{KindId, Paint};
use kui_text::StyleId;
use kui_widgets::{Finish, PartDraw, Themed, Widget, WidgetProps, paint_part};

use crate::axis::MAX_X_LABELS;
use crate::bars::{Bars, Map, each_bar_in};
use crate::chart::{CatAxis, ChartState, Stack, StackNames, hidden_of};
use crate::data::shown;
use crate::hover::Stamp;
use crate::labels::{self, Advances, Split, Unit};
use crate::legend::SWATCH_GAP;
use crate::parts::READOUT;
use crate::plot::{OverUnder, bar_ink};
use crate::roles::{Role, paint, with_alpha};
use crate::{CatLabel, Cats, LABEL_MAX, Month, kinds};

/// The most stacks a card lists; past them it shows how many more.
pub(crate) const MAX_LINES: usize = 8;

/// The side of a card line's swatch, in points.
const SWATCH: f32 = 8.0;

/// The space between the names and the amounts, in points.
const COLUMN_GAP: f32 = 16.0;

/// The space between two lines, in points.
const LINE_GAP: f32 = 2.0;

/// The space between the slot and the card, in points.
const CARD_GAP: f32 = 8.0;

/// The alpha the hovered slot is lit at, out of 255.
pub(crate) const SLOT_ALPHA: u8 = 36;

/// The bytes of text a card draws at most: its label, and each line's name
/// and amount.
const TEXT_BYTES: u32 = (32 + (MAX_LINES + 2) * (LABEL_MAX + 40)) as u32;

/// The readout's node.
pub(crate) struct Readout<S> {
    pub(crate) data: Lens<S, Local<Cats>>,
    pub(crate) st: StateId<ChartState>,
    /// The target, with over and under: the swatches take the bars'
    /// colours.
    pub(crate) over_under: Option<Lens<S, Local<Cats>>>,
    pub(crate) stack: Stack,
    pub(crate) unit: Unit,
    pub(crate) horizontal: bool,
    pub(crate) figures: StyleId,
    pub(crate) text: StyleId,
}

impl<S> PartialEq for Readout<S> {
    fn eq(&self, other: &Self) -> bool {
        self.data == other.data
            && self.st == other.st
            && self.over_under == other.over_under
            && self.stack == other.stack
            && self.unit == other.unit
            && self.horizontal == other.horizontal
            && self.figures == other.figures
            && self.text == other.text
    }
}

impl<S: State> Widget for Readout<S> {
    type Body = ReadoutBody<S>;

    fn spec(&self) -> MountSpec {
        let lines = MAX_LINES as u32;
        MountSpec {
            reserve: READOUT
                .chassis()
                .reserve
                .records(KindId::Quad, 1 + lines)
                .records(KindId::Line, 1)
                .glyph_run(TEXT_BYTES),
            ..MountSpec::new(kinds::READOUT).segment(SegmentSpec {
                overlay: true,
                root: true,
            })
        }
    }

    fn make() -> ReadoutBody<S> {
        ReadoutBody {
            metrics: StdCell::new(Metrics::NONE),
            unheld: StdCell::new(None),
            #[cfg(any(test, feature = "testing"))]
            card: None,
            #[cfg(any(test, feature = "testing"))]
            measures: StdCell::new(0),
            _data: PhantomData,
        }
    }
}

/// What the card's Measure measured, for its Paint's sums.
#[derive(Clone, Copy)]
struct Metrics {
    /// What they were measured for.
    key: Option<Key>,
    /// The figures' advances.
    figures: Advances,
    /// A line's height: the figures', the names' and the held labels'.
    line: f32,
    /// The names' column: the widest stack name.
    names: f32,
    /// The widest category label the axis holds, and dates as wide as any
    /// it does not.
    label: f32,
}

impl Metrics {
    const NONE: Self = Self {
        key: None,
        figures: Advances::NONE,
        line: 0.0,
        names: 0.0,
        label: 0.0,
    };

    /// The label column's width and a line's height on a card headed by
    /// `label`: the held labels', and `label`'s own when it is the
    /// `unheld` one measured. So a card is as wide as its own label needs,
    /// whatever the pointer showed before.
    fn head(&self, unheld: Option<Unheld>, label: &CatLabel) -> [f32; 2] {
        match unheld {
            Some((measured, [w, h])) if measured == *label => [self.label.max(w), self.line.max(h)],
            _ => [self.label, self.line],
        }
    }
}

/// A category label the axis does not hold, and its size.
type Unheld = (CatLabel, [f32; 2]);

/// What the card's measures depend on.
#[derive(Clone, Copy, PartialEq)]
struct Key {
    locale: u64,
    unit: Unit,
    figures: StyleId,
    text: StyleId,
    scale: f32,
    names: StackNames,
    cats: CatAxis,
}

/// The readout's body.
pub(crate) struct ReadoutBody<S> {
    metrics: StdCell<Metrics>,
    /// The last label the axis does not hold that the Measure measured,
    /// for the metrics' key.
    unheld: StdCell<Option<Unheld>>,
    /// The card its last Paint drew, `[x0, y0, x1, y1]` in the plot (for
    /// the tests only).
    #[cfg(any(test, feature = "testing"))]
    pub(crate) card: Option<[f32; 4]>,
    /// How many times its Measure has measured text (for the tests only).
    #[cfg(any(test, feature = "testing"))]
    measures: StdCell<u32>,
    _data: PhantomData<fn(&S)>,
}

/// A category's label on the card: a day with its year.
fn label_text(label: &CatLabel, loc: &Locale) -> DateText {
    match label {
        CatLabel::Day(day) => labels::date(*day, DateForm::Medium, loc),
        _ => labels::cat(label, loc),
    }
}

/// Dates as wide as any the axis does not hold: each month of the first and
/// last held labels' years (on its 28th, for days). The axis holds one
/// label in every few of many categories; a card shows any.
fn date_samples(held: &[CatLabel]) -> impl Iterator<Item = CatLabel> {
    let year = |label: Option<&CatLabel>| match label {
        Some(CatLabel::Month(month)) => Some(month.year()),
        Some(CatLabel::Day(day)) => Some(day.year()),
        _ => None,
    };
    let (first, last) = (year(held.first()), year(held.last()));
    let days = matches!(held.first(), Some(CatLabel::Day(_)));
    let years = [first, last.filter(|&y| Some(y) != first)];
    years.into_iter().flatten().flat_map(move |year| {
        (1..=12).filter_map(move |month| {
            if days {
                CivilDate::new(year, month, 28).map(CatLabel::Day)
            } else {
                Month::new(year, month).map(CatLabel::Month)
            }
        })
    })
}

/// `n` as `+n`, in the numeric alphabet.
fn more(n: usize) -> Option<Num> {
    let mut bytes = [0_u8; 12];
    let mut at = bytes.len();
    let mut n = n;
    loop {
        at -= 1;
        bytes[at] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 || at == 1 {
            break;
        }
    }
    at -= 1;
    bytes[at] = b'+';
    NumBuf::from_ascii(&bytes[at..]).map(Num::from_buf)
}

impl<S> ReadoutBody<S> {
    /// How many times its Measure has measured text: the card's names,
    /// labels and figures, or a label the axis does not hold.
    #[cfg(any(test, feature = "testing"))]
    pub(crate) fn measures(&self) -> u32 {
        self.measures.get()
    }

    /// Counts a Measure that measured text.
    fn measured(&self) {
        #[cfg(any(test, feature = "testing"))]
        self.measures.set(self.measures.get() + 1);
    }
}

impl<S: State> Body for ReadoutBody<S> {
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let r = rd.widget::<Readout<S>>();
        let c = cx.constraints();
        let size = c.constrain(c.max);
        let state = rd.state(r.st);
        // Nothing is measured while no hover is held: no card is shown. The
        // memo changes only as a hover comes and goes.
        if !*rd.memo(state.hover_held()) {
            return size;
        }
        let loc = rd.locale();
        let key = Key {
            locale: loc.epoch(),
            unit: r.unit,
            figures: r.figures,
            text: r.text,
            scale: cx.scale(),
            names: *rd.memo(state.stack_names()),
            cats: *rd.memo(state.cat_axis()),
        };
        // A resize alone keeps what was measured.
        if self.metrics.get().key != Some(key) {
            let samples = [-123_456_789, 123_456_789]
                .map(|raw| Split::of(&labels::exact(Fixed::new(raw, 2), r.unit, loc)));
            let figures = Advances::measure(cx, r.figures, &samples);
            let mut m = Metrics {
                key: Some(key),
                figures,
                line: figures.height(),
                ..Metrics::NONE
            };
            for label in key.names.labels() {
                let size = cx.text(labels::cat(label, loc).as_str(), r.text).size;
                m.names = m.names.max(size.width);
                m.line = m.line.max(size.height);
            }
            let held = key.cats.held();
            for label in held.iter().copied().chain(date_samples(held)) {
                let size = cx.text(label_text(&label, loc).as_str(), r.text).size;
                m.label = m.label.max(size.width);
                m.line = m.line.max(size.height);
            }
            self.metrics.set(m);
            self.unheld.set(None);
            self.measured();
        }
        // A label the axis does not hold is measured in the frame the
        // pointer comes over it, so the card holds every label it shows.
        if key.cats.count() > MAX_X_LABELS
            && let Some(label) = *rd.memo(state.unheld_label())
            && self
                .unheld
                .get()
                .is_none_or(|(measured, _)| measured != label)
        {
            let size = cx.text(label_text(&label, loc).as_str(), r.text).size;
            self.unheld.set(Some((label, [size.width, size.height])));
            self.measured();
        }
        size
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        #[cfg(any(test, feature = "testing"))]
        {
            self.card = None;
        }
        let props = rd.widget::<Readout<S>>();
        let state = rd.state(props.st);
        let hover = *rd.memo(state.hover_shown());
        // An empty cell reads nothing else and draws nothing.
        if hover.at.is_none() {
            return;
        }
        let size = cx.size();
        let data = rd.local(rd.field(props.data));
        let now = Stamp::of(
            props.st.erased(),
            size,
            data.cats().len(),
            data.stacks().len(),
        );
        let Some(hit) = hover.current(now) else {
            return;
        };
        let cat = hit.index as usize;
        let look = props.look;
        let loc = rd.locale();
        let metrics = self.metrics.get_mut();
        let [label, line] = metrics.head(self.unheld.get(), &data.cats()[cat]);
        let stacked = props.stack == Stack::Stacked;
        let hidden = hidden_of::<S, _>(rd, props.st).over(data.stacks());
        let lines = Lines::of(
            data.row(cat),
            data.scale(),
            hidden,
            stacked,
            props.unit,
            loc,
        );
        let over_under = (props.over_under)
            .map(|target| OverUnder::new(rd.local(rd.field(target)), data.stacks().len(), hidden));
        let insets = look.layout(rd, READOUT).insets;
        let place = Place::new(size, props.horizontal, cx.scale());
        let card = metrics
            .card(&lines, insets, [label, line])
            .map(|v| place.snap(v));
        let slot = place.slot(cat, data.cats().len());
        let ticks = *rd
            .memo(state.tick_sets(props.stack))
            .for_axis(place.along, props.horizontal);
        let how = Bars {
            stacked,
            hidden,
            horizontal: props.horizontal,
        };
        let far = Map::new(&ticks, data.scale(), place.along, place.px)
            .map(|map| {
                if props.horizontal {
                    map.rightward()
                } else {
                    map
                }
            })
            .and_then(|map| place.far_end(data, how, &map, cat))
            .unwrap_or(place.along / 2.0);
        let [x, y] = place.card(slot, far, card);
        let rect = [x, y, x + card[0], y + card[1]];
        #[cfg(any(test, feature = "testing"))]
        {
            self.card = Some(rect);
        }

        // The lit slot and the card, then its swatches, rule and text.
        let lit = with_alpha(paint(look, Role::Crosshair), SLOT_ALPHA);
        cx.fill_rect(place.lit(slot), lit);
        let recipe = look.recipe(rd, READOUT, Finish::Neutral);
        let part = PartDraw::new(recipe, kui_widgets::State::Idle, rect);
        let ink = look.paint(paint_part(cx, look, part));
        let text = Text {
            props,
            metrics,
            line,
            ink,
            over_under,
            inner: [x + insets.left, y + insets.top, x + card[0] - insets.right],
        };
        text.draw(cx, &lines, (data, cat), loc, place);
    }
}

/// What a card shows: the shown stacks' exact amounts, at most
/// [`MAX_LINES`], how many more there are, and their total.
#[derive(Clone, Copy)]
struct Lines {
    amounts: [(usize, Split); MAX_LINES],
    count: usize,
    more: Option<Num>,
    total: Option<Split>,
}

impl Lines {
    /// A category's lines, from its `row` of amounts at `scale` decimals,
    /// the stacks `hidden` hides left out; a total when `stacked` and more
    /// than one shows.
    fn of(row: &[i64], scale: u8, hidden: u16, stacked: bool, unit: Unit, loc: &Locale) -> Self {
        let mut lines = Self {
            amounts: [(0, Split::EMPTY); MAX_LINES],
            count: 0,
            more: None,
            total: None,
        };
        let (mut rest, mut shown_n, mut sum) = (0_usize, 0_usize, 0_i128);
        for (k, &minor) in row.iter().enumerate() {
            if !shown(k, hidden) {
                continue;
            }
            shown_n += 1;
            sum += i128::from(minor);
            if lines.count == MAX_LINES {
                rest += 1;
                continue;
            }
            let v = Fixed::new(minor, scale);
            lines.amounts[lines.count] = (k, Split::of(&labels::exact(v, unit, loc)));
            lines.count += 1;
        }
        lines.total = (stacked && shown_n > 1).then(|| {
            let held = i64::try_from(sum).unwrap_or(if sum < 0 { i64::MIN } else { i64::MAX });
            Split::of(&labels::exact(Fixed::new(held, scale), unit, loc))
        });
        lines.more = (rest > 0).then(|| more(rest)).flatten();
        lines
    }

    /// The shown amounts, each with its stack.
    fn shown(&self) -> &[(usize, Split)] {
        &self.amounts[..self.count]
    }

    /// The row `+n` is drawn on, under the lines.
    const fn more_row(&self) -> usize {
        1 + self.count
    }

    /// The row the total is drawn on, under the lines and `+n`.
    fn total_row(&self) -> usize {
        1 + self.count + usize::from(self.more.is_some())
    }

    /// The card's rows: the label, the lines, how many more and the total.
    fn rows(&self) -> usize {
        1 + self.count + usize::from(self.more.is_some()) + usize::from(self.total.is_some())
    }
}

impl Metrics {
    /// A card's size for `lines`, its padding `insets` included, unsnapped,
    /// with its label column and a line's height `[label, line]`
    /// ([`Self::head`]).
    fn card(&self, lines: &Lines, insets: EdgeInsets, [label, line]: [f32; 2]) -> [f32; 2] {
        let widest = (lines.shown().iter().map(|(_, split)| split))
            .chain(&lines.total)
            .map(|split| self.figures.lay(split).width)
            .fold(0.0_f32, f32::max);
        let rows = lines.rows();
        let inner_w = label.max(SWATCH + SWATCH_GAP + self.names + COLUMN_GAP + widest);
        let inner_h = rows as f32 * line + (rows - 1) as f32 * LINE_GAP;
        [
            inner_w + insets.left + insets.right,
            inner_h + insets.top + insets.bottom,
        ]
    }
}

/// The plot a card is placed in: its length along the value axis and
/// across the categories, and the device pixel.
#[derive(Clone, Copy)]
struct Place {
    horizontal: bool,
    along: f32,
    cross: f32,
    px: f32,
}

impl Place {
    fn new(size: Size, horizontal: bool, scale: f32) -> Self {
        let (along, cross) = if horizontal {
            (size.width, size.height)
        } else {
            (size.height, size.width)
        };
        Self {
            horizontal,
            along,
            cross,
            px: scale.max(f32::MIN_POSITIVE),
        }
    }

    /// `v` on the nearest device pixel.
    fn snap(self, v: f32) -> f32 {
        (v * self.px).round() / self.px
    }

    /// Category `cat`'s slot across the plot, of `cats`: its start and end.
    fn slot(self, cat: usize, cats: usize) -> (f32, f32) {
        let pitch = self.cross / cats.max(1) as f32;
        (
            self.snap(cat as f32 * pitch),
            self.snap((cat + 1) as f32 * pitch),
        )
    }

    /// Where category `cat`'s bars end along the value axis: the far end
    /// from the base, `None` with no bar drawn.
    fn far_end(self, data: &Cats, how: Bars, map: &Map, cat: usize) -> Option<f32> {
        let mut far: Option<f32> = None;
        each_bar_in(data, how, map, (self.cross, self.px), cat..cat + 1, |bar| {
            let [_, top, right, _] = bar.rect;
            far = Some(match (far, self.horizontal) {
                (None, true) => right,
                (None, false) => top,
                (Some(f), true) => f.max(right),
                (Some(f), false) => f.min(top),
            });
        });
        far
    }

    /// A card of `card`'s size: beside `slot` (past its end, or before its
    /// start where the plot ends), centred on `far` along the value axis,
    /// and kept inside the plot. Its top-left corner.
    fn card(self, slot: (f32, f32), far: f32, card: [f32; 2]) -> [f32; 2] {
        let [cross_long, along_long] = if self.horizontal {
            [card[1], card[0]]
        } else {
            card
        };
        let beside = if slot.1 + CARD_GAP + cross_long <= self.cross {
            slot.1 + CARD_GAP
        } else {
            slot.0 - CARD_GAP - cross_long
        };
        let beside = self.keep(beside, cross_long, self.cross);
        let centred = self.keep(far - along_long / 2.0, along_long, self.along);
        if self.horizontal {
            [centred, beside]
        } else {
            [beside, centred]
        }
    }

    /// `at`, snapped and kept inside `room` for a length of `long`: pulled
    /// back a whole pixel at the far end.
    fn keep(self, at: f32, long: f32, room: f32) -> f32 {
        let last = ((room - long) * self.px).floor() / self.px;
        self.snap(at).min(last).max(0.0)
    }

    /// The slot lit across the whole plot.
    fn lit(self, slot: (f32, f32)) -> [f32; 4] {
        if self.horizontal {
            [0.0, slot.0, self.along, slot.1]
        } else {
            [slot.0, 0.0, slot.1, self.along]
        }
    }
}

/// A card's text, drawn over its part.
struct Text<'a, S> {
    props: &'a Themed<Readout<S>>,
    metrics: &'a Metrics,
    /// A line's height ([`Metrics::head`]).
    line: f32,
    ink: Paint,
    /// The target, with over and under ([`bar_ink`]).
    over_under: Option<OverUnder<'a>>,
    /// The card's inside: its left, top and right.
    inner: [f32; 3],
}

impl<S> Text<'_, S> {
    /// Draws the label of `data`'s category `cat`, then each line's swatch
    /// (in its bar's colour), name and amount, how many more, and the rule
    /// and the total.
    fn draw(
        &self,
        cx: &mut PaintCx<'_>,
        lines: &Lines,
        (data, cat): (&Cats, usize),
        loc: &Locale,
        place: Place,
    ) {
        let [left, top, right] = self.inner;
        let (m, props, ink, line) = (self.metrics, self.props, self.ink, self.line);
        let look = props.look;
        let mid = |row: usize| top + row as f32 * (line + LINE_GAP) + line / 2.0;
        for (row, &(k, _)) in lines.shown().iter().enumerate() {
            let at = mid(row + 1);
            let swatch = [left, at - SWATCH / 2.0, left + SWATCH, at + SWATCH / 2.0];
            cx.fill_rect(swatch, bar_ink(look, data, (cat, k), self.over_under));
        }
        if lines.total.is_some() {
            let at = place.snap(mid(lines.total_row()) - line / 2.0 - LINE_GAP / 2.0);
            cx.draw_hairline([left, at], [right, at], ink);
        }
        let start = Align2::new(Align::Min, Align::Center);
        let header = label_text(&data.cats()[cat], loc);
        cx.text_str_unbounded([left, mid(0)], header.as_str(), props.text, start, ink);
        let name_at = left + SWATCH + SWATCH_GAP;
        for (row, (k, split)) in lines.shown().iter().enumerate() {
            let at = mid(row + 1);
            let name = labels::cat(&data.stacks()[*k], loc);
            cx.text_str_unbounded([name_at, at], name.as_str(), props.text, start, ink);
            labels::draw(
                cx,
                split,
                &m.figures.lay(split),
                [right, at],
                props.figures,
                ink,
            );
        }
        if let Some(num) = lines.more {
            cx.numeric(
                [name_at, mid(lines.more_row())],
                num,
                props.figures,
                start,
                ink,
            );
        }
        if let Some(split) = &lines.total {
            let at = mid(lines.total_row());
            labels::draw(
                cx,
                split,
                &m.figures.lay(split),
                [right, at],
                props.figures,
                ink,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use kui_locale::Currency;

    use super::*;
    use crate::labels::Piece;

    /// `split`'s pieces.
    fn pieces(split: &Split) -> Vec<Piece<'_>> {
        split.iter().collect()
    }

    /// Ten stacks shown: eight lines, `+2`, and the total of all ten; two
    /// hidden: eight lines, no more, and the total of the eight shown.
    #[test]
    fn lines_count_the_stacks_past_eight() {
        let loc = crate::ab::locale("en_US");
        let unit = Unit::Money(Currency::code(*b"USD"));
        let exact = |minor: i64| Split::of(&labels::exact(Fixed::new(minor, 2), unit, &loc));
        let row: Vec<i64> = (1..=10).map(|k| 100 * k).collect();
        let lines = Lines::of(&row, 2, 0, true, unit, &loc);
        assert_eq!(lines.count, 8);
        let shown: Vec<usize> = lines.shown().iter().map(|&(k, _)| k).collect();
        assert_eq!(shown, (0..8).collect::<Vec<_>>());
        assert_eq!(lines.more, more(2));
        let total = lines.total.expect("a total");
        assert_eq!(pieces(&total), pieces(&exact(5_500)));
        assert_eq!(lines.rows(), 1 + 8 + 1 + 1);
        assert!(lines.more_row() < lines.total_row(), "`+2` over the total");
        // The first two hidden.
        let lines = Lines::of(&row, 2, 0b11, true, unit, &loc);
        let shown: Vec<usize> = lines.shown().iter().map(|&(k, _)| k).collect();
        assert_eq!(shown, (2..10).collect::<Vec<_>>());
        assert_eq!(lines.more, None);
        let total = lines.total.expect("a total");
        assert_eq!(pieces(&total), pieces(&exact(5_200)));
    }
}
