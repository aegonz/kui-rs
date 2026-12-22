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
//! the plot ends, centred on the bars' far end from zero, and is kept
//! inside the plot. Where it fits beside the slot on neither side it sits
//! along the value axis, past the bars' far end or before them. Where that
//! has no room either, it lists fewer stacks, counts the rest under `+n` and
//! still sums every shown one: an upright chart's card to fit past the bars,
//! a horizontal one's to fit beside the slot. It keeps at least half its
//! stacks and its total ([`Lines::halves`]): with less room than that it
//! stays whole, over the end of the bars. A short plot lists as many as it
//! holds, one shorter than a row lights its slot and shows no card, and a
//! category with no bar has its card over its slot.
//! It is laid out by sums: the names' column, the held category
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
use crate::hover::{Stamp, counts};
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
    /// The hover is the app's cell, which other charts may write.
    pub(crate) shared: bool,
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
            && self.shared == other.shared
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
        // The plot that made the hover, as it is now: on the app's cell
        // another chart's too, through its state; else this one.
        let plot = if props.shared {
            hover
                .writer()
                .and_then(|st| Some(rd.try_state(st)?.plot_stamp(rd, st)))
        } else {
            Some(Stamp::of(props.st, size, data))
        };
        let Some(hit) = hover.current(counts(data), plot) else {
            return;
        };
        let cat = hit.index as usize;
        let look = props.look;
        let loc = rd.locale();
        let metrics = self.metrics.get_mut();
        let [label, line] = metrics.head(self.unheld.get(), &data.cats()[cat]);
        let stacked = props.stack == Stack::Stacked;
        let hidden = hidden_of::<S, _>(rd, props.st).over(data.stacks());
        let over_under = (props.over_under)
            .map(|target| OverUnder::new(rd.local(rd.field(target)), data.stacks().len(), hidden));
        let insets = look.layout(rd, READOUT).insets;
        let place = Place::new(size, props.horizontal, cx.scale());
        let slot = place.slot(cat, data.cats().len());
        let ticks = *rd
            .memo(state.tick_sets(props.stack))
            .for_axis(place.along, props.horizontal);
        let how = Bars {
            stacked,
            hidden,
            horizontal: props.horizontal,
        };
        let span = Map::new(&ticks, data.scale(), place.along, place.px)
            .map(|map| {
                if props.horizontal {
                    map.rightward()
                } else {
                    map
                }
            })
            .and_then(|map| place.bars_span(data, how, &map, cat));
        let lit = with_alpha(paint(look, Role::Crosshair), SLOT_ALPHA);
        let sheet = Sheet {
            row: data.row(cat),
            scale: data.scale(),
            hidden,
            stacked,
            unit: props.unit,
            loc,
            metrics,
            insets,
            head: [label, line],
            place,
        };
        // The whole card first: at nearly every hover it fits, and pays for no
        // shorter one.
        let mut lines = sheet.whole();
        let mut card = sheet.size(&lines);
        let one_row = place.snap(line + insets.top + insets.bottom);
        if card[1] > size.height {
            // A plot shorter than a card of one row lights the slot alone.
            if one_row > size.height {
                cx.fill_rect(place.lit(slot), lit);
                return;
            }
            lines = sheet.fitted(size.height);
            card = sheet.size(&lines);
        }
        let [x, y] = place.place_card(
            slot,
            span,
            &mut card,
            |room| {
                let short = sheet.fitted(room);
                if short.rows() >= lines.rows() || !lines.halves(&short) {
                    return None;
                }
                lines = short;
                Some(sheet.size(&lines))
            },
            one_row,
        );
        let rect = [x, y, x + card[0], y + card[1]];
        #[cfg(any(test, feature = "testing"))]
        {
            self.card = Some(rect);
        }

        // The lit slot and the card, then its swatches, rule and text.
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

/// What one hover's card is made from, whole or in fewer rows: a category's
/// amounts, how they are written, and what measures them.
struct Sheet<'a> {
    /// The category's `row` of amounts at `scale` decimals.
    row: &'a [i64],
    scale: u8,
    hidden: u16,
    stacked: bool,
    unit: Unit,
    loc: &'a Locale,
    metrics: &'a Metrics,
    insets: EdgeInsets,
    /// The label column's width and a line's height ([`Metrics::head`]).
    head: [f32; 2],
    place: Place,
}

impl Sheet<'_> {
    /// The card's lines with none given up.
    #[inline]
    fn whole(&self) -> Lines {
        self.lines(WHOLE)
    }

    /// The card's lines in as many rows as stand in `avail_h`. Out of line:
    /// the card that fits, nearly every one, is made in place.
    #[cold]
    #[inline(never)]
    fn fitted(&self, avail_h: f32) -> Lines {
        self.lines(max_rows_for(avail_h, self.insets, self.head[1], self.place))
    }

    #[inline]
    fn lines(&self, max_rows: usize) -> Lines {
        Lines::of(
            self.row,
            self.scale,
            self.hidden,
            self.stacked,
            self.unit,
            self.loc,
            max_rows,
        )
    }

    /// The card of `lines`, on whole device pixels.
    fn size(&self, lines: &Lines) -> [f32; 2] {
        (self.metrics.card(lines, self.insets, self.head)).map(|v| self.place.snap(v))
    }
}

/// The rows of a card that gives up none: its label, [`MAX_LINES`] lines,
/// `+n` and the total.
const WHOLE: usize = MAX_LINES + 3;

/// How many total card rows fit inside `avail_h` (padding, gaps and pixel
/// snapping included); always at least 1, at most [`WHOLE`].
fn max_rows_for(avail_h: f32, insets: EdgeInsets, line: f32, place: Place) -> usize {
    let pad = insets.top + insets.bottom;
    let step = line + LINE_GAP;
    if !avail_h.is_finite() || step <= 0.0 {
        return WHOLE;
    }
    // One more than the height divides into: a card's height is rounded to
    // the device pixel, so it may take less than its rows add up to.
    let est = ((avail_h - pad + LINE_GAP) / step).floor().max(0.0) as usize + 1;
    let mut rows = est.min(WHOLE);
    while rows > 1 {
        let h = place.snap(rows as f32 * line + (rows - 1) as f32 * LINE_GAP + pad);
        if h <= avail_h {
            break;
        }
        rows -= 1;
    }
    rows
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
    /// the stacks `hidden` hides left out, fitted to at most `max_rows` total
    /// rows (label, lines, `+n` and total together; always at least 1); a
    /// total of every shown stack when `stacked` and more than one shows
    /// (dropped only when `max_rows < 2`).
    #[inline]
    fn of(
        row: &[i64],
        scale: u8,
        hidden: u16,
        stacked: bool,
        unit: Unit,
        loc: &Locale,
        max_rows: usize,
    ) -> Self {
        let mut lines = Self {
            amounts: [(0, Split::EMPTY); MAX_LINES],
            count: 0,
            more: None,
            total: None,
        };
        let max_rows = max_rows.max(1);
        let (mut shown_n, mut sum) = (0_usize, 0_i128);
        for (k, &minor) in row.iter().enumerate() {
            if !shown(k, hidden) {
                continue;
            }
            shown_n += 1;
            sum += i128::from(minor);
        }
        let has_total = stacked && shown_n > 1;
        let (limit, show_total, show_more) = match max_rows {
            1 => (0, false, false),
            2 if shown_n <= 1 => (shown_n, false, false),
            2 if has_total => (0, true, false),
            2 => (0, false, true),
            _ => {
                let fixed = 1 + usize::from(has_total);
                if shown_n <= MAX_LINES && fixed + shown_n <= max_rows {
                    (shown_n, has_total, false)
                } else {
                    (
                        max_rows.saturating_sub(fixed + 1).min(MAX_LINES),
                        has_total,
                        true,
                    )
                }
            }
        };
        if limit > 0 {
            for (k, &minor) in row.iter().enumerate() {
                if !shown(k, hidden) {
                    continue;
                }
                if lines.count == limit {
                    break;
                }
                let v = Fixed::new(minor, scale);
                lines.amounts[lines.count] = (k, Split::of(&labels::exact(v, unit, loc)));
                lines.count += 1;
            }
        }
        let rest = shown_n.saturating_sub(lines.count);
        lines.total = show_total.then(|| {
            let held = i64::try_from(sum).unwrap_or(if sum < 0 { i64::MIN } else { i64::MAX });
            Split::of(&labels::exact(Fixed::new(held, scale), unit, loc))
        });
        lines.more = (show_more && rest > 0).then(|| more(rest)).flatten();
        lines
    }

    /// Whether `short`, the same category's lines in fewer rows, keeps at
    /// least half the stacks these list, and the total when they show one.
    /// The bar's end that a whole card covers shows only that total; the
    /// amounts a shorter card leaves out are shown nowhere else.
    const fn halves(&self, short: &Self) -> bool {
        2 * short.count >= self.count && (short.total.is_some() || self.total.is_none())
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

/// Category `cat`'s bar extent along the value axis: its `[lo, hi]` bounds
/// (top..bottom upright, left..right horizontal) and `far`, the end farthest
/// from zero (ties toward the positive end).
#[derive(Clone, Copy, Debug, PartialEq)]
struct BarSpan {
    lo: f32,
    hi: f32,
    far: f32,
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

    /// Where category `cat`'s bars span along the value axis and their far
    /// end from zero, `None` with no bar drawn.
    fn bars_span(self, data: &Cats, how: Bars, map: &Map, cat: usize) -> Option<BarSpan> {
        let mut span: Option<(f32, f32)> = None;
        each_bar_in(data, how, map, (self.cross, self.px), cat..cat + 1, |bar| {
            let [left, top, right, bottom] = bar.rect;
            let (a, b) = if self.horizontal {
                (left, right)
            } else {
                (top, bottom)
            };
            span = Some(match span {
                None => (a, b),
                Some((lo, hi)) => (lo.min(a), hi.max(b)),
            });
        });
        let (lo, hi) = span?;
        let zero = map.at(0);
        let lo_dist = (lo - zero).abs();
        let hi_dist = (hi - zero).abs();
        let far = if self.horizontal {
            if hi_dist >= lo_dist { hi } else { lo }
        } else if lo_dist >= hi_dist {
            lo
        } else {
            hi
        };
        Some(BarSpan { lo, hi, far })
    }

    /// The room across the plot before `slot` and past it, less
    /// [`CARD_GAP`].
    fn side_rooms(self, slot: (f32, f32)) -> [f32; 2] {
        [slot.0 - CARD_GAP, self.cross - slot.1 - CARD_GAP]
    }

    /// Where a card of `cross_long` fits beside `slot` on either side, if
    /// anywhere.
    fn beside(self, slot: (f32, f32), cross_long: f32) -> Option<f32> {
        let [before, past] = self.side_rooms(slot);
        if cross_long <= past {
            Some(self.keep(slot.1 + CARD_GAP, cross_long, self.cross))
        } else if cross_long <= before {
            Some(self.keep(slot.0 - CARD_GAP - cross_long, cross_long, self.cross))
        } else {
            None
        }
    }

    /// Room along the value axis on the `lo` and `hi` sides of `span` (past
    /// [`CARD_GAP`]), and whether the far end sits at `lo`.
    fn along_rooms(self, span: BarSpan) -> (bool, f32, f32) {
        let room_lo = (span.lo - CARD_GAP).max(0.0);
        let room_hi = (self.along - span.hi - CARD_GAP).max(0.0);
        let past_is_lo = (span.far - span.lo).abs() <= (span.hi - span.far).abs();
        (past_is_lo, room_lo, room_hi)
    }

    /// `card`'s length across the categories and along the value axis, or
    /// back from them.
    const fn turn(self, [w, h]: [f32; 2]) -> [f32; 2] {
        if self.horizontal { [h, w] } else { [w, h] }
    }

    /// Where a card of `card`'s size sits beside `slot`, centred on `far`
    /// along the value axis; `None` where neither side has room for it.
    fn card_beside(self, slot: (f32, f32), far: f32, card: [f32; 2]) -> Option<[f32; 2]> {
        let [across, along] = self.turn(card);
        let at = self.beside(slot, across)?;
        Some(self.turn([at, self.keep(far - along / 2.0, along, self.along)]))
    }

    /// Places a card of `card`'s size. Beside `slot` when either side fits,
    /// centred on the bars' far end along the value axis; otherwise along
    /// the value axis, clearing `span` (past its far end, or before it where
    /// the plot ends). Where neither holds it, `refit_height` may shorten it,
    /// when at least `min_card_h` is free: an upright chart's to the room
    /// past or before the bars, a horizontal one's to the room beside the
    /// slot. Not shortened, it covers the end of the bars that has more room
    /// past it. A category with no bar (`span` is `None`) has nothing to
    /// clear: its card stands over its slot, in the middle.
    fn place_card(
        self,
        slot: (f32, f32),
        span: Option<BarSpan>,
        card: &mut [f32; 2],
        refit_height: impl FnOnce(f32) -> Option<[f32; 2]>,
        min_card_h: f32,
    ) -> [f32; 2] {
        let far = span.map_or(self.along / 2.0, |span| span.far);
        if let Some(beside) = self.card_beside(slot, far, *card) {
            return beside;
        }
        let Some(span) = span else {
            let [across, along] = self.turn(*card);
            return self.turn([
                self.keep(
                    f32::midpoint(slot.0, slot.1) - across / 2.0,
                    across,
                    self.cross,
                ),
                self.keep(far - along / 2.0, along, self.along),
            ]);
        };
        let (_, room_lo, room_hi) = self.along_rooms(span);
        if self.turn(*card)[1] > room_lo.max(room_hi) {
            let room = if self.horizontal {
                let [before, past] = self.side_rooms(slot);
                before.max(past)
            } else {
                room_lo.max(room_hi)
            };
            if room >= min_card_h
                && let Some(shorter) = refit_height(room)
            {
                *card = shorter;
                if self.horizontal
                    && let Some(beside) = self.card_beside(slot, far, *card)
                {
                    return beside;
                }
            }
        }
        self.card_along(slot, span, *card)
    }

    /// A card placed along the value axis clearing `span` (past its far end,
    /// or before it where the plot ends), centred across `slot` and kept
    /// inside the plot.
    fn card_along(self, slot: (f32, f32), span: BarSpan, card: [f32; 2]) -> [f32; 2] {
        let [cross_long, along_long] = if self.horizontal {
            [card[1], card[0]]
        } else {
            card
        };
        let (past_is_lo, room_lo, room_hi) = self.along_rooms(span);
        let at_lo = self.keep(span.lo - CARD_GAP - along_long, along_long, self.along);
        let at_hi = self.keep(span.hi + CARD_GAP, along_long, self.along);
        let along = if past_is_lo {
            if along_long <= room_lo {
                at_lo
            } else if along_long <= room_hi {
                at_hi
            } else if room_lo >= room_hi {
                at_lo
            } else {
                at_hi
            }
        } else if along_long <= room_hi {
            at_hi
        } else if along_long <= room_lo {
            at_lo
        } else if room_hi >= room_lo {
            at_hi
        } else {
            at_lo
        };
        let cross = self.keep(
            (slot.0 + slot.1) / 2.0 - cross_long / 2.0,
            cross_long,
            self.cross,
        );
        if self.horizontal {
            [along, cross]
        } else {
            [cross, along]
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
        let lines = Lines::of(&row, 2, 0, true, unit, &loc, MAX_LINES + 3);
        assert_eq!(lines.count, 8);
        let shown: Vec<usize> = lines.shown().iter().map(|&(k, _)| k).collect();
        assert_eq!(shown, (0..8).collect::<Vec<_>>());
        assert_eq!(lines.more, more(2));
        let total = lines.total.expect("a total");
        assert_eq!(pieces(&total), pieces(&exact(5_500)));
        assert_eq!(lines.rows(), 1 + 8 + 1 + 1);
        assert!(lines.more_row() < lines.total_row(), "`+2` over the total");
        // The first two hidden.
        let lines = Lines::of(&row, 2, 0b11, true, unit, &loc, MAX_LINES + 3);
        let shown: Vec<usize> = lines.shown().iter().map(|&(k, _)| k).collect();
        assert_eq!(shown, (2..10).collect::<Vec<_>>());
        assert_eq!(lines.more, None);
        let total = lines.total.expect("a total");
        assert_eq!(pieces(&total), pieces(&exact(5_200)));
    }

    /// Tight row budgets from 1 to 10 are never passed, and are filled: from
    /// 3 rows, each row the label, the total and `+n` leave holds a stack.
    /// Two rows hold the label and the total, one the label alone, and the
    /// total is every stack's.
    #[test]
    fn lines_respect_every_row_cap_from_one_to_ten() {
        let loc = crate::ab::locale("en_US");
        let unit = Unit::Money(Currency::code(*b"USD"));
        let exact = |minor: i64| Split::of(&labels::exact(Fixed::new(minor, 2), unit, &loc));
        let row: Vec<i64> = (1..=8).map(|k| 100 * k).collect();
        for max_rows in 1..=10 {
            let stacked = Lines::of(&row, 2, 0, true, unit, &loc, max_rows);
            assert!(
                stacked.rows() <= max_rows,
                "stacked max_rows={max_rows}: rows={}",
                stacked.rows()
            );
            let grouped = Lines::of(&row, 2, 0, false, unit, &loc, max_rows);
            assert!(
                grouped.rows() <= max_rows,
                "grouped max_rows={max_rows}: rows={}",
                grouped.rows()
            );
            if max_rows >= 2 {
                let total = stacked.total.expect("total shown from 2 rows");
                assert_eq!(pieces(&total), pieces(&exact(3_600)));
            }
            if (3..10).contains(&max_rows) {
                assert_eq!(stacked.count, max_rows - 3, "each free row a stack");
                if max_rows < 9 {
                    assert_eq!(grouped.count, max_rows - 2, "each free row a stack");
                }
                assert_eq!(stacked.more, more(8 - stacked.count));
                assert!(stacked.more_row() < stacked.total_row());
            }
        }
        assert_eq!(Lines::of(&row, 2, 0, true, unit, &loc, 10).more, None);
        assert_eq!(Lines::of(&row, 2, 0, true, unit, &loc, 10).count, 8);
    }

    /// All-negative bars put `far` at their bottom (upright) or left
    /// (horizontal), away from zero; mixed-sign bars pick the farther side.
    #[test]
    fn bars_span_picks_the_far_end_away_from_zero() {
        let cats = [
            CatLabel::text("Neg"),
            CatLabel::text("Pos"),
            CatLabel::text("MixNeg"),
        ];
        let stacks = [CatLabel::text("A"), CatLabel::text("B")];
        let minor = [-20_000, -10_000, 15_000, 5_000, 5_000, -25_000];
        let mut data = Cats::with_capacity(3, 2);
        data.set_from(&cats, &stacks, &minor, 2);
        let (lo, hi) = data.extent(true);
        let ticks = crate::ticks::nice(lo, hi, crate::ticks::target_for(200.0), true);

        for horizontal in [false, true] {
            let size = if horizontal {
                Size::new(300.0, 120.0)
            } else {
                Size::new(120.0, 200.0)
            };
            let place = Place::new(size, horizontal, 1.0);
            let map = Map::new(&ticks, data.scale(), place.along, place.px)
                .map(|m| if horizontal { m.rightward() } else { m })
                .expect("a map");
            let zero = map.at(0);
            let how = Bars {
                stacked: true,
                hidden: 0,
                horizontal,
            };
            let neg = place.bars_span(&data, how, &map, 0).expect("neg span");
            let pos = place.bars_span(&data, how, &map, 1).expect("pos span");
            let mix = place.bars_span(&data, how, &map, 2).expect("mix span");
            if horizontal {
                assert!(neg.lo < zero && (neg.hi - zero).abs() <= 1.0);
                assert_eq!(neg.far, neg.lo, "horizontal negative far is left");
                assert_eq!(pos.far, pos.hi, "horizontal positive far is right");
                assert_eq!(mix.far, mix.lo, "mixed deeper negative picks left");
            } else {
                assert!((neg.lo - zero).abs() <= 1.0 && neg.hi > zero);
                assert_eq!(neg.far, neg.hi, "upright negative far is bottom");
                assert_eq!(pos.far, pos.lo, "upright positive far is top");
                assert_eq!(mix.far, mix.hi, "mixed deeper negative picks bottom");
            }
        }
    }

    /// A card is shortened down to half its stacks and no further, and never
    /// loses its total: four of eight, not three; not to a one-stack
    /// category's label; not to two rows, the label and `+n`.
    #[test]
    fn a_shortened_card_keeps_half_its_stacks_and_its_total() {
        let loc = crate::ab::locale("en_US");
        let of = |stacks: usize, stacked: bool, rows: usize| {
            let row = vec![100; stacks];
            Lines::of(&row, 2, 0, stacked, Unit::Number, &loc, rows)
        };
        let whole = of(8, true, MAX_LINES + 3);
        assert_eq!((whole.count, whole.total.is_some()), (8, true));
        for (rows, count, keeps) in [(7, 4, true), (6, 3, false), (2, 0, false)] {
            let short = of(8, true, rows);
            assert_eq!(short.count, count);
            assert_eq!(whole.halves(&short), keeps, "{count} of 8");
        }
        let one = of(1, false, MAX_LINES + 3);
        assert!(!one.halves(&of(1, false, 1)), "the label alone");
        let two = of(2, true, MAX_LINES + 3);
        let mut lost = two;
        lost.total = None;
        assert!(!two.halves(&lost), "both stacks, no total");
    }

    /// As many rows as a height holds, and one more would not fit: the
    /// height of a card of `n` rows is where `n` starts.
    #[test]
    fn a_height_holds_the_rows_that_fit() {
        let insets = EdgeInsets::symmetric(8.0, 6.0);
        let cases = [1.0, 1.5, 2.0].map(|px| [15.0, 15.3, 14.6].map(|line| (px, line)));
        for (px, line) in cases.into_iter().flatten() {
            let place = Place::new(Size::new(300.0, 300.0), false, px);
            for n in 1..=MAX_LINES + 3 {
                let gaps = (n - 1) as f32 * LINE_GAP;
                let tall = place.snap(n as f32 * line + gaps + insets.top + insets.bottom);
                assert_eq!(max_rows_for(tall, insets, line, place), n, "{n} at {px}x");
                let less = max_rows_for(tall - 1.0 / px, insets, line, place);
                assert_eq!(less, (n - 1).max(1), "a pixel under {n} at {px}x");
            }
        }
    }

    /// A horizontal plot where the card fits neither beside the slot nor
    /// along the bar: it is shortened to the larger room beside the slot,
    /// and placed there. With no bar it keeps its height, over its slot.
    #[test]
    fn a_long_horizontal_bar_shortens_the_card_beside_it() {
        let place = Place::new(Size::new(360.0, 200.0), true, 1.0);
        let (slot, tall) = ((60.0, 80.0), [160.0, 180.0]);
        let span = BarSpan {
            lo: 0.0,
            hi: 340.0,
            far: 340.0,
        };
        let (mut card, mut room) = (tall, 0.0);
        let [x, y] = place.place_card(
            slot,
            Some(span),
            &mut card,
            |free| {
                room = free;
                Some([160.0, 90.0])
            },
            24.0,
        );
        assert_eq!(room, 200.0 - 80.0 - CARD_GAP, "under the slot");
        assert_eq!(card, [160.0, 90.0]);
        assert_eq!(
            [x, y],
            [200.0, 88.0],
            "under the slot, kept inside the plot"
        );
        // Not shortened: whole, over the bar's end, across its slot.
        let mut card = tall;
        let at = place.place_card(slot, Some(span), &mut card, |_| None, 24.0);
        assert_eq!((card, at), (tall, [200.0, 0.0]));
        let mut card = tall;
        let at = place.place_card(slot, None, &mut card, |_| unreachable!(), 24.0);
        assert_eq!((card, at), (tall, [100.0, 0.0]), "no bar to clear");
    }

    /// A card shortened to the whole room beside its slot stands there, at
    /// every scale: the room and the test of what fits are the same sums.
    #[test]
    fn a_card_as_tall_as_the_room_beside_its_slot_fits_there() {
        for px in [1.0, 1.25, 1.5, 2.0] {
            for tall in 60..900 {
                let height = tall as f32 / px;
                let place = Place::new(Size::new(360.0, height), true, px);
                for (cats, cat) in (2..=24).flat_map(|n| (0..n).map(move |cat| (n, cat))) {
                    let slot = place.slot(cat, cats);
                    let [before, past] = place.side_rooms(slot);
                    let room = before.max(past);
                    if room > 0.0 {
                        let at = place.card_beside(slot, 300.0, [100.0, room]);
                        assert!(at.is_some(), "{tall} px at {px}x, {cat} of {cats}");
                    }
                }
            }
        }
    }

    /// A horizontal short plot where the card fits neither above nor below
    /// the slot clears the bar along the value axis (right or left), at its
    /// full height.
    #[test]
    fn horizontal_narrow_plot_places_card_along_value_axis() {
        let place = Place::new(Size::new(360.0, 110.0), true, 1.0);
        let slot = (40.0, 70.0);
        let span = BarSpan {
            lo: 0.0,
            hi: 150.0,
            far: 150.0,
        };
        let mut card = [120.0, 90.0];
        let mut refit_called = false;
        let [x, y] = place.place_card(
            slot,
            Some(span),
            &mut card,
            |_| {
                refit_called = true;
                Some([120.0, 40.0])
            },
            24.0,
        );
        assert!(!refit_called, "it fits right of the bar as it is");
        assert!(x >= span.hi + CARD_GAP - 1.0, "right of bar: x={x}");
        assert!(x + card[0] <= 360.0 && y >= 0.0 && y + card[1] <= 110.0);
    }
}
