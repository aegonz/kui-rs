//! Shared fixture for the incremental-against-fresh oracle (KUI v2 A5) and
//! the tests beside it: the model, the representative tree, the operations,
//! the driven harness with its damage check, the canonical T0 frame and the
//! fresh build. See `docs/superpowers/plans/2026-10-17-kui-v2-a5-oracle.md`.
//!
//! The model is plain data and is the only state. Each harness gets its own
//! [`Live`] observables built from it, so the fresh harness never shares a
//! subscription, a theme controller or a text system with the incremental
//! one. Interaction state that the model does not hold (the scroll offset,
//! the pointer position) is copied across when the fresh harness is built.
//!
//! Dead code: the oracle (`incremental_frame_matches_fresh_build.rs`)
//! includes this module with the lint on, so a helper it does not use fails
//! the build unless the item says which sibling test reads it. The sibling
//! tests use parts of the module and include it with `dead_code` allowed.

use std::fmt::Write as _;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use kui::component::layout::HStackElement;
use kui::component::{BuildContext, RebuildOutcome};
use kui::damage::DamageRegion;
use kui::frame::Lane;
use kui::incremental_oracle::{self, FrameDamage, PrimitiveDamage};
use kui::layout::VerticalAlignment;
use kui::prelude::*;
use kui::render::{Primitive, RecordedPrimitives};
use kui::text::TextMeasurer;
use kui::{DynView, Reactive, ReactiveContext, ScrollViewElement};
use kui_test::Harness;

/// Logical pixels within which two coordinates of the canonical frame match.
pub const TOLERANCE: f64 = incremental_oracle::COORDINATE_TOLERANCE;

// ---------------------------------------------------------------------------
// Seeded randomness

/// SplitMix64: small, seedable and stable across platforms and Rust
/// versions, so a seed printed by a failure replays the same operations.
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self(seed ^ 0x5DEE_CE66_D1CE_4E5B)
    }

    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Uniform in `0..n` (`n > 0`).
    pub fn below(&mut self, n: usize) -> usize {
        (self.next_u64() % n as u64) as usize
    }

    /// Uniform in `low..=high`.
    pub fn range_i64(&mut self, low: i64, high: i64) -> i64 {
        low + (self.next_u64() % (high - low + 1) as u64) as i64
    }

    /// Uniform in `low..high`.
    pub fn range_f32(&mut self, low: f32, high: f32) -> f32 {
        let unit = (self.next_u64() >> 40) as f32 / (1u64 << 24) as f32;
        low + (high - low) * unit
    }

    pub fn chance(&mut self, percent: u64) -> bool {
        self.next_u64() % 100 < percent
    }
}

// ---------------------------------------------------------------------------
// Theme

/// The app theme the scopes read through the window `ThemeController`. The
/// two variants differ in colour and in two sizes, so a theme switch moves
/// layout as well as paint.
#[derive(Clone, Debug, PartialEq)]
pub struct OracleTheme {
    pub panel: Color,
    pub row: Color,
    pub text: Color,
    pub up: Color,
    pub down: Color,
    pub title_size: f32,
    pub gap: f32,
}

impl OracleTheme {
    pub fn light() -> Self {
        Self {
            panel: Color::rgb(0xee, 0xee, 0xf2),
            row: Color::rgb(0xff, 0xff, 0xff),
            text: Color::rgb(0x20, 0x20, 0x28),
            up: Color::rgb(0x10, 0x80, 0x30),
            down: Color::rgb(0xc0, 0x20, 0x20),
            title_size: 18.0,
            gap: 8.0,
        }
    }

    pub fn dark() -> Self {
        Self {
            panel: Color::rgb(0x18, 0x18, 0x22),
            row: Color::rgb(0x24, 0x24, 0x30),
            text: Color::rgb(0xe0, 0xe0, 0xea),
            up: Color::rgb(0x40, 0xd0, 0x70),
            down: Color::rgb(0xf0, 0x50, 0x50),
            title_size: 21.0,
            gap: 5.0,
        }
    }
}

pub type Theme = ThemeController<(), OracleTheme>;

fn theme_controller(dark: bool) -> Theme {
    let mode = if dark {
        ThemeMode::Dark
    } else {
        ThemeMode::Light
    };
    ThemeController::new(
        ThemeSelection::new(mode, ()),
        SystemColorScheme::Dark,
        |selection, system| match selection.mode.resolve(system) {
            SystemColorScheme::Light => OracleTheme::light(),
            SystemColorScheme::Dark => OracleTheme::dark(),
        },
    )
}

fn theme_of(cx: &ReactiveContext<'_>) -> OracleTheme {
    cx.env::<OracleTheme>()
        .cloned()
        .unwrap_or_else(OracleTheme::light)
}

// ---------------------------------------------------------------------------
// Model

#[derive(Clone, Debug, PartialEq)]
pub struct RowModel {
    pub id: u64,
    pub label: String,
    /// Price in cents; the sign picks the colour.
    pub price: i64,
}

/// The whole state of the oracle's app, as plain data.
#[derive(Clone, Debug)]
pub struct Model {
    pub title: String,
    pub counter: i64,
    pub rows: Vec<RowModel>,
    pub next_row_id: u64,
    pub sidebar_width: f32,
    pub show_details: bool,
    pub dark: bool,
    pub window: (f32, f32),
}

impl Model {
    pub fn initial(rng: &mut Rng) -> Self {
        let rows = (1..=12)
            .map(|id| RowModel {
                id,
                label: format!("SYM{id}"),
                price: rng.range_i64(-5_000, 50_000),
            })
            .collect();
        Self {
            title: "Watchlist".to_owned(),
            counter: 0,
            rows,
            next_row_id: 13,
            sidebar_width: 140.0,
            show_details: true,
            dark: true,
            window: (720.0, 480.0),
        }
    }
}

/// A row as the list scope sees it: identity, label and the row's own price
/// observable (stable for the row's life, so a price write dirties only the
/// row's leaf scope).
#[derive(Clone)]
pub struct RowHandle {
    pub id: u64,
    pub label: String,
    pub price: Observable<i64>,
}

impl PartialEq for RowHandle {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id && self.label == other.label
    }
}

/// One harness's observables for the model.
#[derive(Clone)]
pub struct Live {
    pub title: Observable<String>,
    pub counter: Observable<i64>,
    pub rows: Observable<Vec<RowHandle>>,
    pub sidebar_width: Observable<f32>,
    pub show_details: Observable<bool>,
    pub theme: Theme,
}

impl Live {
    pub fn from_model(model: &Model) -> Self {
        Self {
            title: Observable::new(model.title.clone()),
            counter: Observable::new(model.counter),
            rows: Observable::new(
                model
                    .rows
                    .iter()
                    .map(|row| RowHandle {
                        id: row.id,
                        label: row.label.clone(),
                        price: Observable::new(row.price),
                    })
                    .collect(),
            ),
            sidebar_width: Observable::new(model.sidebar_width),
            show_details: Observable::new(model.show_details),
            theme: theme_controller(model.dark),
        }
    }

    /// Republish the row list from the model, keeping each surviving row's
    /// price observable.
    fn publish_rows(&self, model: &Model) {
        let current = self.rows.peek();
        let rows = model
            .rows
            .iter()
            .map(|row| {
                let price = current
                    .iter()
                    .find(|handle| handle.id == row.id)
                    .map_or_else(|| Observable::new(row.price), |handle| handle.price.clone());
                RowHandle {
                    id: row.id,
                    label: row.label.clone(),
                    price,
                }
            })
            .collect();
        self.rows.set(rows);
    }
}

// ---------------------------------------------------------------------------
// The representative tree

/// The oracle's app: a header scope, then a sidebar whose width is model
/// state, a keyed watchlist in a `ScrollView`, and a details panel that is
/// shown and hidden, then a status line hidden with the panel.
pub fn oracle_view(live: Live) -> impl View {
    VStack::new((
        header(live.clone()),
        HStack::new((
            sidebar(live.clone()),
            watchlist(live.clone()),
            details(live.clone()),
        ))
        .alignment(VerticalAlignment::Top)
        .fill_width()
        .fill_height(),
        status(live),
    ))
}

fn header(live: Live) -> impl View {
    Reactive::scope(move |cx: &mut ReactiveContext<'_>| {
        let theme = theme_of(cx);
        let title = cx.read(&live.title);
        let counter = cx.read(&live.counter);
        HStack::new((
            TextView::new(title)
                .font_size(theme.title_size)
                .color(theme.text),
            Spacer::new(),
            TextView::new(format!("count {counter}")).color(theme.text),
        ))
        .spacing(theme.gap)
        .padding(theme.gap)
        .fill_width()
        .background(RectView::filled(theme.panel))
    })
}

fn sidebar(live: Live) -> impl View {
    Reactive::scope(move |cx: &mut ReactiveContext<'_>| {
        let theme = theme_of(cx);
        let width = cx.read(&live.sidebar_width);
        VStack::new((
            TextView::new("Watchlists").color(theme.text),
            TextView::new("Positions").color(theme.text),
            // A static badge: its Memo compares equal on every rebuild.
            RectView::filled(Color::rgb(0x50, 0x70, 0xd0))
                .size(24.0, 6.0)
                .memo(),
        ))
        .spacing(theme.gap)
        .padding(8.0)
        .frame_width(width)
        .fill_height()
        .background(RectView::filled(theme.panel))
    })
}

fn watchlist(live: Live) -> impl View {
    ScrollView::new(Reactive::scope(move |cx: &mut ReactiveContext<'_>| {
        let theme = theme_of(cx);
        let rows = cx.read(&live.rows);
        VStack::new((ForEach::new(
            rows,
            |row: &RowHandle| row.id,
            move |row: &RowHandle| row_view(row, &theme),
        ),))
        .spacing(2.0)
        .fill_width()
    }))
    .fill_width()
    .fill_height()
}

/// One watchlist row: label, a memoized quote cell (the row's own price
/// scope and a memoized badge), and a hoverable button. Every third row is a
/// repaint boundary.
fn row_view(row: &RowHandle, theme: &OracleTheme) -> DynView {
    let id = row.id;
    let content = HStack::new((
        TextView::new(row.label.clone()).color(theme.text),
        Spacer::new(),
        Quote {
            id,
            price: row.price.clone(),
        }
        .memo(),
        Button::text("Buy"),
    ))
    .spacing(6.0)
    .padding(4.0)
    .fill_width()
    .background(RectView::filled(theme.row));
    if id.is_multiple_of(3) {
        DynView::new(Box::new(content.repaint_boundary()))
    } else {
        DynView::new(Box::new(content))
    }
}

/// A row's quote cell: its price scope and its badge, in a `.memo()`.
///
/// Equal by row id: a row keeps its price observable for life, and the
/// badge depends on the id alone. A price write marks only the price scope,
/// so the reconciler reaches the `Memo` through a dirty path under an equal
/// view: the memo's equal skip with a dirty inner, which reconciles the
/// price and dirty-skips the badge. That is the skip a real app reaches most
/// (a reactive leaf inside a memoized row); with the recompute-on-hit checks
/// on, `Memo::recompute_skip` forces the whole cell through reconcile after
/// it (A5).
#[derive(Clone)]
struct Quote {
    id: u64,
    price: Observable<i64>,
}

impl PartialEq for Quote {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

impl Quote {
    fn stack(&self) -> HStack<(impl View, Memo<RectView>)> {
        let price = self.price.clone();
        HStack::new((
            Reactive::scope(move |cx: &mut ReactiveContext<'_>| {
                let theme = theme_of(cx);
                let cents = cx.read(&price);
                let color = if cents >= 0 { theme.up } else { theme.down };
                TextView::new(format_price(cents)).color(color)
            }),
            RectView::filled(badge_color(self.id))
                .size(8.0 + (self.id % 3) as f32 * 4.0, 8.0)
                .memo(),
        ))
        .spacing(6.0)
    }
}

impl View for Quote {
    type Element = HStackElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        self.stack().build(ctx)
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.stack().rebuild(element, ctx)
    }

    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        ctx: &mut BuildContext,
    ) -> RebuildOutcome {
        self.stack().rebuild_outcome(element, ctx)
    }
}

fn details(live: Live) -> impl View {
    Reactive::scope(move |cx: &mut ReactiveContext<'_>| {
        let theme = theme_of(cx);
        let show = cx.read(&live.show_details);
        let counter = cx.read(&live.counter);
        if show {
            DynView::new(Box::new(
                VStack::new((
                    TextView::new("Details").color(theme.text),
                    TextView::new(format!("orders {}", counter * 3)).color(theme.text),
                ))
                .spacing(theme.gap)
                .padding(8.0)
                .frame_width(150.0)
                .fill_height()
                .background(RectView::filled(theme.panel)),
            ))
        } else {
            DynView::new(Box::new(Empty))
        }
    })
}

/// The status line. Its repaint boundary sits outside every clip under fixed
/// constraints (the frame around it), so a window resize moves it by a pure
/// translation: it replays its capture with a `replay_delta`, the
/// translate-only replay path, instead of recording again.
fn status(live: Live) -> impl View {
    Reactive::scope(move |cx: &mut ReactiveContext<'_>| {
        let theme = theme_of(cx);
        let show = cx.read(&live.show_details);
        TextView::new("connected")
            .color(theme.text)
            .padding(4.0)
            .repaint_boundary()
            .frame_size(96.0, 28.0)
            .hidden(!show)
    })
}

fn format_price(cents: i64) -> String {
    let sign = if cents < 0 { "-" } else { "" };
    let abs = cents.unsigned_abs();
    format!("{sign}{}.{:02}", abs / 100, abs % 100)
}

fn badge_color(id: u64) -> Color {
    match id % 3 {
        0 => Color::rgb(0xd0, 0x90, 0x20),
        1 => Color::rgb(0x30, 0x90, 0xd0),
        _ => Color::rgb(0x90, 0x30, 0xd0),
    }
}

// ---------------------------------------------------------------------------
// Harnesses

/// Build a harness for `model` with its own observables and theme controller,
/// settled.
pub fn build_harness(model: &Model) -> (Harness, Live) {
    let (mut h, live) = build_unsettled_harness(model);
    settle(&mut h);
    (h, live)
}

/// The instant every oracle harness's virtual clock starts at: one per
/// process, so every harness of a run, incremental or fresh, starts its
/// clock at the same instant rather than at the wall-clock time it was
/// built. Only durations from it then reach a frame, and a replay of a
/// seed drives the same clock readings as the run that failed.
///
/// It is read after the FrameTimings epoch is pinned: the frame loop's
/// clock must not start before that epoch (`HeadlessLoop::new`).
pub fn clock_anchor() -> Instant {
    static ANCHOR: OnceLock<Instant> = OnceLock::new();
    *ANCHOR.get_or_init(|| {
        let _ = kui_frame::timings::timing_epoch();
        Instant::now()
    })
}

fn build_unsettled_harness(model: &Model) -> (Harness, Live) {
    let live = Live::from_model(model);
    let view_live = live.clone();
    let mut h = Harness::builder()
        .size(model.window.0, model.window.1)
        .deterministic_font()
        .record_dispatch(false)
        .clock_start(clock_anchor())
        .build(move || Box::new(oracle_view(view_live)));
    h.container_mut().set_theme_controller(live.theme.erased());
    (h, live)
}

/// How long the settle rounds jump the clock: past every deadline the tree
/// arms (the scrollbar's 700 ms idle fade and its 250 ms fade-out).
const SETTLE_JUMP: Duration = Duration::from_secs(3);

/// Pump to idle, let the timers that hide transient chrome (the scrollbar's
/// idle fade) fire, and pump to idle again, so a frame depends on state, not
/// on how long ago the last input came.
///
/// `pump_until_idle` does not wait for a registration parked on a deadline,
/// even one the advanced clock has passed (a host wakes for it), so each
/// round pumps one slot after the jump, which fires what came due. Two
/// rounds cover a deadline armed by the first round's frames.
pub fn settle(h: &mut Harness) {
    h.pump_until_idle();
    for _ in 0..2 {
        h.advance_time(SETTLE_JUMP);
        h.pump();
        h.pump_until_idle();
    }
}

fn find_scroll_view(element: &dyn AnyElement) -> Option<&ScrollViewElement> {
    if let Some(found) = element.as_any().downcast_ref::<ScrollViewElement>() {
        return Some(found);
    }
    element
        .children()
        .iter()
        .find_map(|child| find_scroll_view(child.as_element()))
}

fn find_scroll_view_mut(element: &mut dyn AnyElement) -> Option<&mut ScrollViewElement> {
    if element.as_any().is::<ScrollViewElement>() {
        return element.as_any_mut().downcast_mut::<ScrollViewElement>();
    }
    element
        .children_mut()
        .iter_mut()
        .find_map(|child| find_scroll_view_mut(child.as_element_mut()))
}

/// The watchlist's scroll offset.
pub fn scroll_offset(h: &mut Harness) -> ScrollOffset {
    let root = h
        .container_mut()
        .reconciler()
        .root()
        .expect("the oracle tree is mounted");
    find_scroll_view(root)
        .expect("the oracle tree has a ScrollView")
        .scroll_offset()
}

/// About where the watchlist lies for `model`, from the model alone: right
/// of the sidebar, left of the details panel when it shows, below the
/// header (about 40 px) and above the status line (28 px). Wheel scrolls
/// and most pointer moves aim here. It need not be exact; what matters is
/// that it reads no harness, so a seed names one operation sequence however
/// many harnesses run and whatever their layouts.
pub fn scroll_area(model: &Model) -> Rect {
    const HEADER: f32 = 40.0;
    const STATUS: f32 = 28.0;
    const DETAILS: f32 = 150.0;
    let left = model.sidebar_width;
    let right = model.window.0 - if model.show_details { DETAILS } else { 0.0 };
    let top = HEADER;
    let bottom = model.window.1 - STATUS;
    Rect::new(
        Point::new(left, top),
        Size::new((right - left).max(1.0), (bottom - top).max(1.0)),
    )
}

// ---------------------------------------------------------------------------
// Operations

/// One step of a random sequence. Ids and positions are resolved when the
/// operation is generated, so a printed sequence replays as written.
#[derive(Clone, Debug)]
pub enum Op {
    Price {
        id: u64,
        cents: i64,
    },
    Counter(i64),
    Title(String),
    Insert {
        at: usize,
        id: u64,
        label: String,
        cents: i64,
    },
    Remove {
        at: usize,
    },
    Move {
        from: usize,
        to: usize,
    },
    Relabel {
        at: usize,
        label: String,
    },
    SidebarWidth(f32),
    Resize {
        width: f32,
        height: f32,
    },
    /// A wheel sample of `dy` px at `(x, y)`.
    Scroll {
        dy: f64,
        x: f32,
        y: f32,
    },
    Pointer {
        x: f32,
        y: f32,
    },
    Theme {
        dark: bool,
    },
    Details {
        show: bool,
    },
}

impl Op {
    /// A random operation that is valid for `model`. A wheel lands at the
    /// centre of [`scroll_area`] and most pointer moves go inside it, so they
    /// meet the rows. Only the model and `rng` are read, so a seed names one
    /// sequence whichever harnesses run.
    ///
    /// `with_sidebar` adds sidebar-width changes to the mix. They trigger F-9
    /// (a stale placement under a layout-cache hit, see
    /// `layout_spare_entry_hit_keeps_stale_placement.rs`), so the default
    /// runs leave them out until that is fixed: most seeds would otherwise
    /// stop at their first width change and test nothing after it.
    pub fn random(model: &Model, with_sidebar: bool, rng: &mut Rng) -> Self {
        let scroll_area = scroll_area(model);
        let weights: [(u8, usize); 13] = [
            (0, 18),
            (1, 6),
            (2, 4),
            (3, 8),
            (4, 6),
            (5, 6),
            (6, 5),
            (7, if with_sidebar { 5 } else { 0 }),
            (8, 4),
            (9, 10),
            (10, 14),
            (11, 4),
            (12, 5),
        ];
        let total: usize = weights.iter().map(|(_, weight)| weight).sum();
        let mut pick = rng.below(total);
        let mut kind = 0;
        for (candidate, weight) in weights {
            if pick < weight {
                kind = candidate;
                break;
            }
            pick -= weight;
        }
        let rows = model.rows.len();
        match kind {
            0 if rows > 0 => Self::Price {
                id: model.rows[rng.below(rows)].id,
                cents: rng.range_i64(-99_999, 999_999),
            },
            1 => Self::Counter(model.counter + rng.range_i64(-3, 120)),
            2 => Self::Title(
                [
                    "Watchlist",
                    "Tech",
                    "Energy — intraday",
                    "Crypto majors",
                    "W",
                ][rng.below(5)]
                .to_owned(),
            ),
            3 if rows < 24 => Self::Insert {
                at: rng.below(rows + 1),
                id: model.next_row_id,
                label: format!("NEW{}", model.next_row_id),
                cents: rng.range_i64(-5_000, 90_000),
            },
            4 if rows > 4 => Self::Remove {
                at: rng.below(rows),
            },
            5 if rows > 1 => Self::Move {
                from: rng.below(rows),
                to: rng.below(rows),
            },
            6 if rows > 0 => Self::Relabel {
                at: rng.below(rows),
                label: ["AAPL", "MSFT", "BRK.B", "X", "LONGNAMECO"][rng.below(5)].to_owned(),
            },
            7 => Self::SidebarWidth(rng.range_f32(96.0, 220.0).round()),
            // One resize in three keeps the width: rows keep their
            // constraints and transform, so a row boundary replays under the
            // scroll view's new, narrower or wider clip.
            8 => Self::Resize {
                width: if rng.chance(33) {
                    model.window.0
                } else {
                    rng.range_f32(560.0, 900.0).round()
                },
                height: rng.range_f32(360.0, 640.0).round(),
            },
            9 => Self::Scroll {
                dy: f64::from(rng.range_f32(-260.0, 260.0).round()),
                x: scroll_area.center().x.round(),
                y: scroll_area.center().y.round(),
            },
            10 => {
                let (x, y) = if rng.chance(75) {
                    (
                        rng.range_f32(scroll_area.left(), scroll_area.max_x()),
                        rng.range_f32(scroll_area.top(), scroll_area.max_y()),
                    )
                } else {
                    (
                        rng.range_f32(0.0, model.window.0),
                        rng.range_f32(0.0, model.window.1),
                    )
                };
                Self::Pointer {
                    x: x.round(),
                    y: y.round(),
                }
            }
            11 => Self::Theme { dark: !model.dark },
            12 => Self::Details {
                show: !model.show_details,
            },
            // The weighted kind does not fit this model (an empty list, a
            // full list): fall back to a price or counter write.
            _ if rows > 0 => Self::Price {
                id: model.rows[0].id,
                cents: rng.range_i64(-99_999, 999_999),
            },
            _ => Self::Counter(model.counter + 1),
        }
    }

    /// Whether the frame that applies this operation must already be the
    /// final one. These operations start no animation and arm no timer, so a
    /// window presents that frame and, being idle, nothing after it: it must
    /// equal a fresh build and leave no work for a next frame. A theme
    /// switch is one of them: `ThemeController::set_mode` asks for a
    /// `Rebuild` frame, whose `ViewContainer::rebuild` installs the theme,
    /// reconciles the whole tree and lays it all out in that frame. A wheel
    /// scroll (the scrollbar fades in and out) and a pointer move (the
    /// scrollbar's hover expansion and fade) are compared once they settle;
    /// a wheel scroll also gets the weaker first-frame check of
    /// [`Self::scroll_first_frame`].
    pub fn final_in_one_frame(&self) -> bool {
        !matches!(self, Self::Scroll { .. } | Self::Pointer { .. })
    }

    /// Whether the frame that applies this operation gets the wheel
    /// scroll's first-frame check: that frame already shows the scroll
    /// offset the operation settles at, lays everything out as a fresh
    /// build at that offset does, and draws what the fresh build draws
    /// except inside the scroll view's scrollbars (which fade in) and the
    /// rects of the elements that lost hover under the still pointer and
    /// ease back from it.
    pub fn scroll_first_frame(&self) -> bool {
        matches!(self, Self::Scroll { .. })
    }

    /// Apply this operation to `model` (the plain-data state).
    fn apply_to_model(&self, model: &mut Model) {
        match self {
            Self::Price { id, cents } => {
                if let Some(row) = model.rows.iter_mut().find(|row| row.id == *id) {
                    row.price = *cents;
                }
            }
            Self::Counter(value) => model.counter = *value,
            Self::Title(title) => model.title.clone_from(title),
            Self::Insert {
                at,
                id,
                label,
                cents,
            } => {
                model.rows.insert(
                    *at,
                    RowModel {
                        id: *id,
                        label: label.clone(),
                        price: *cents,
                    },
                );
                model.next_row_id = model.next_row_id.max(id + 1);
            }
            Self::Remove { at } => {
                model.rows.remove(*at);
            }
            Self::Move { from, to } => {
                let row = model.rows.remove(*from);
                model.rows.insert(*to, row);
            }
            Self::Relabel { at, label } => model.rows[*at].label.clone_from(label),
            Self::SidebarWidth(width) => model.sidebar_width = *width,
            Self::Resize { width, height } => model.window = (*width, *height),
            Self::Scroll { .. } | Self::Pointer { .. } => {}
            Self::Theme { dark } => model.dark = *dark,
            Self::Details { show } => model.show_details = *show,
        }
    }

    /// Write this operation into one harness and its observables. `model`
    /// is the state after the operation.
    fn write(&self, model: &Model, live: &Live, h: &mut Harness) {
        match self {
            Self::Price { id, cents } => {
                if let Some(handle) = live.rows.peek().iter().find(|handle| handle.id == *id) {
                    handle.price.set(*cents);
                }
            }
            Self::Counter(value) => live.counter.set(*value),
            Self::Title(title) => live.title.set(title.clone()),
            Self::Insert { .. }
            | Self::Remove { .. }
            | Self::Move { .. }
            | Self::Relabel { .. } => {
                live.publish_rows(model);
            }
            Self::SidebarWidth(width) => live.sidebar_width.set(*width),
            Self::Resize { width, height } => h.resize(*width, *height),
            // Input is dispatched without the harness's own pumps: the
            // oracle renders every frame the input causes through
            // `Driven::pump`, so each one has its damage checked.
            Self::Scroll { dy, x, y } => {
                let _ = h.scroll_unpumped(0.0, *dy, *x, *y);
            }
            Self::Pointer { x, y } => {
                let _ = h.move_mouse_unpumped(*x, *y);
            }
            // The controller asks for a `Rebuild` frame through its redraw
            // signal, and the frame that fires it installs the theme.
            Self::Theme { dark } => live.theme.set_mode(if *dark {
                ThemeMode::Dark
            } else {
                ThemeMode::Light
            }),
            Self::Details { show } => live.show_details.set(*show),
        }
    }
}

// ---------------------------------------------------------------------------
// Frames

/// What one rendered frame draws: the display list in draw order, each
/// replayed slice moved by its `replay_delta` (the renderer draws a
/// replayed capture that far from where it was captured), and the canonical
/// text of each entry (`incremental_oracle::canonical_debug`).
#[derive(Clone, Debug)]
pub struct Drawn {
    pub primitives: Vec<Primitive>,
    pub display: Vec<String>,
    /// Boundary slices this frame replayed with a translate-only delta.
    pub moved_replays: u64,
}

impl Drawn {
    /// The frame `recorded` holds: each boundary slice's replay delta
    /// applied, then each primitive in the visible form
    /// (`incremental_oracle::visible_primitive`, text measured with
    /// `measurer`), so equivalent clip nesting compares equal.
    pub fn from_recorded(recorded: RecordedPrimitives<'_>, measurer: &TextMeasurer) -> Self {
        // The oracle's own text measuring is not kui's work: keep its shape
        // cache hits out of the recompute checks and their counts.
        let checks = incremental_oracle::recompute_on_hit();
        incremental_oracle::set_recompute_on_hit(false);
        let drawn = Self::from_recorded_unchecked(recorded, measurer);
        incremental_oracle::set_recompute_on_hit(checks);
        drawn
    }

    fn from_recorded_unchecked(recorded: RecordedPrimitives<'_>, measurer: &TextMeasurer) -> Self {
        let primitives = recorded.primitives();
        let mut deltas = vec![None; primitives.len()];
        let mut moved_replays = 0;
        for slice in recorded.boundary_slices() {
            if let Some(delta) = slice.replay_delta {
                // The delta moves every primitive of the slice, clip groups
                // included, as the renderer draws a moved slice (PF-8 in
                // `render/gpu/unified/boundary_slice.rs`: under a delta a
                // lone clip group is the boundary's own content and its
                // clip moves with it). That holds because kui sends a delta
                // for a root-level boundary only (audit C-020): under an
                // open clip a drifted boundary captures again, so no moved
                // slice is a `clipped_group` wrapper carrying the clip of
                // the replay, which must not move. kui asserts that at the
                // replay under the `incremental-oracle` feature
                // (`RepaintBoundaryElement::render`), so an oracle run
                // stops if it changes.
                moved_replays += 1;
                for entry in deltas.iter_mut().take(slice.end).skip(slice.start) {
                    *entry = Some(delta);
                }
            }
        }
        let primitives: Vec<Primitive> = primitives
            .iter()
            .zip(&deltas)
            .filter_map(|(primitive, delta)| {
                let placed = match delta {
                    Some(delta) => primitive.pre_transformed(delta),
                    None => primitive.clone(),
                };
                incremental_oracle::visible_primitive(&placed, None, Some(measurer))
            })
            .collect();
        let display = primitives
            .iter()
            .map(incremental_oracle::canonical_debug)
            .collect();
        Self {
            primitives,
            display,
            moved_replays,
        }
    }
}

/// The canonical T0 frame: the display list a frame drew, and one row per
/// element of the tree after it (pre-order: depth, short type name, window
/// rect).
#[derive(Clone, Debug)]
pub struct CanonicalFrame {
    pub display: Vec<String>,
    pub layout: Vec<String>,
    /// The primitives behind `display`, for bounds; not compared.
    pub primitives: Vec<Primitive>,
}

impl CanonicalFrame {
    fn new(drawn: &Drawn, h: &mut Harness) -> Self {
        Self {
            display: drawn.display.clone(),
            layout: layout_rows_of(h),
            primitives: drawn.primitives.clone(),
        }
    }
}

/// Pump `h` once and return the frame on screen after it: the frame that
/// pump published, or, after a clean slot (a settled harness), the frame
/// before it, which a window keeps showing.
pub fn pumped_frame(h: &mut Harness) -> CanonicalFrame {
    let measurer = measurer_of(h);
    h.pump();
    let drawn = h.inspect_frame(|recorded| Drawn::from_recorded(recorded, &measurer));
    CanonicalFrame::new(&drawn, h)
}

fn layout_rows_of(h: &mut Harness) -> Vec<String> {
    let container = h.container_mut();
    let size = container.size();
    let mut layout = Vec::new();
    if let Some(root) = container.reconciler().root() {
        layout_rows(root, 0, Rect::new(Point::ZERO, size), &mut layout);
    }
    layout
}

fn layout_rows(element: &dyn AnyElement, depth: usize, rect: Rect, rows: &mut Vec<String>) {
    rows.push(format!(
        "{:indent$}{} [x: {:?}, y: {:?}, width: {:?}, height: {:?}]",
        "",
        short_type_name(element.oracle_type_name()),
        rect.origin.x,
        rect.origin.y,
        rect.size.width,
        rect.size.height,
        indent = depth * 2,
    ));
    let bounds = element.cached_child_bounds();
    for (index, child) in element.children().iter().enumerate() {
        let local = bounds.get(index).copied().unwrap_or(Rect::ZERO);
        let child_rect = Rect::new(
            Point::new(
                rect.origin.x + local.origin.x,
                rect.origin.y + local.origin.y,
            ),
            local.size,
        );
        layout_rows(child.as_element(), depth + 1, child_rect, rows);
    }
}

/// `kui::component::layout::stack::StackElement<kui::x::Y>` →
/// `StackElement<Y>`: drop every module path, keep the type names.
pub fn short_type_name(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut segment = String::new();
    for ch in name.chars() {
        if ch.is_alphanumeric() || ch == '_' || ch == ':' {
            segment.push(ch);
        } else {
            out.push_str(segment.rsplit("::").next().unwrap_or(""));
            segment.clear();
            out.push(ch);
        }
    }
    out.push_str(segment.rsplit("::").next().unwrap_or(""));
    out
}

/// A mismatch between two canonical frames, ready to print.
pub struct FrameDiff {
    pub summary: String,
}

/// Compare `incremental` with `fresh`; `None` when they match.
pub fn diff_frames(incremental: &CanonicalFrame, fresh: &CanonicalFrame) -> Option<FrameDiff> {
    let display = diff_lists("display list", &incremental.display, &fresh.display);
    let layout = diff_lists("layout rects", &incremental.layout, &fresh.layout);
    if display.is_none() && layout.is_none() {
        return None;
    }
    let mut summary = String::new();
    for part in [display, layout].into_iter().flatten() {
        summary.push_str(&part);
    }
    Some(FrameDiff { summary })
}

fn lines_match(a: &str, b: &str) -> bool {
    a == b || incremental_oracle::debug_text_matches(a, b, TOLERANCE)
}

fn diff_lists(what: &str, incremental: &[String], fresh: &[String]) -> Option<String> {
    let longest = incremental.len().max(fresh.len());
    let differing: Vec<usize> = (0..longest)
        .filter(|&index| match (incremental.get(index), fresh.get(index)) {
            (Some(a), Some(b)) => !lines_match(a, b),
            _ => true,
        })
        .collect();
    let first = *differing.first()?;
    // Display entries run to kilobytes; show each around where the first
    // differing pair parts.
    let at = match (incremental.get(first), fresh.get(first)) {
        (Some(a), Some(b)) => a
            .char_indices()
            .zip(b.chars())
            .find(|((_, x), y)| x != y)
            .map_or(a.len().min(b.len()), |((index, _), _)| index),
        _ => 0,
    };
    let mut out = String::new();
    let _ = writeln!(
        out,
        "  {what}: incremental {} entries, fresh {}; {} index-aligned entries differ, first at {first}",
        incremental.len(),
        fresh.len(),
        differing.len(),
    );
    let from = first.saturating_sub(3);
    let to = (first + 4).min(longest);
    for (side, list) in [("incremental", incremental), ("fresh", fresh)] {
        let _ = writeln!(out, "    {side}:");
        for index in from..to {
            let marker = if index == first { ">" } else { " " };
            let line = list.get(index).map_or("<none>", String::as_str);
            let _ = writeln!(out, "    {marker}{index:5} {}", excerpt(line, at));
        }
    }
    Some(out)
}

/// `line` cut to a window around byte `at` when it is long, with `…` where it
/// was cut.
fn excerpt(line: &str, at: usize) -> String {
    const BEFORE: usize = 120;
    const AFTER: usize = 240;
    if line.len() <= BEFORE + AFTER {
        return line.to_owned();
    }
    let floor = |mut index: usize| {
        index = index.min(line.len());
        while !line.is_char_boundary(index) {
            index -= 1;
        }
        index
    };
    let start = floor(at.saturating_sub(BEFORE));
    let end = floor(at.saturating_add(AFTER));
    let head = if start > 0 { "…" } else { "" };
    let tail = if end < line.len() { "…" } else { "" };
    format!("{head}{}{tail}", &line[start..end])
}

// ---------------------------------------------------------------------------
// Damage

/// Check that `damage`, the damage the compositor computed for the frame
/// `current`, covers every primitive that differs between `previous` (the
/// frame before it) and `current`: the bounds of each primitive one frame
/// draws and the other does not, as a multiset of canonical entries, cut to
/// the window. Returns how many changed primitives were checked, or what the
/// damage missed.
///
/// A primitive that only moves in draw order is not a change here (the
/// tracker's reorder damage is not checked).
pub fn check_damage(
    previous: &Drawn,
    current: &Drawn,
    damage: &DamageRegion,
    viewport: Size,
    measurer: Option<&TextMeasurer>,
) -> Result<u64, String> {
    let changed = changed_primitives(
        (&previous.primitives, &previous.display),
        (&current.primitives, &current.display),
    );
    let window = Rect::from_xywh(0.0, 0.0, viewport.width, viewport.height);
    let mut checked = 0;
    for (when, primitive, entry) in changed {
        let needed = match incremental_oracle::primitive_damage(primitive, measurer) {
            PrimitiveDamage::Nothing => continue,
            PrimitiveDamage::Full => window,
            PrimitiveDamage::Rect(bounds) => match bounds.intersection(&window) {
                Some(visible) => visible,
                None => continue,
            },
        };
        checked += 1;
        let missed = incremental_oracle::uncovered(needed, damage);
        if !missed.is_empty() {
            return Err(format!(
                "the frame's damage misses a changed primitive ({when}): it needs {needed:?}, \
                 the damage is {:?}, uncovered {missed:?}\n    {}",
                damage.rects(),
                excerpt(entry, 0),
            ));
        }
    }
    Ok(checked)
}

/// The primitives `current` draws and `previous` does not ("drawn now"),
/// then those `previous` drew and `current` does not ("drawn before"),
/// comparing canonical entries as multisets, so a primitive that only moves
/// in draw order is no change.
fn changed_primitives<'a>(
    previous: (&'a [Primitive], &'a [String]),
    current: (&'a [Primitive], &'a [String]),
) -> Vec<(&'static str, &'a Primitive, &'a str)> {
    use std::collections::HashMap;

    let mut unmatched: HashMap<&str, Vec<usize>> = HashMap::new();
    for (index, entry) in previous.1.iter().enumerate() {
        unmatched.entry(entry.as_str()).or_default().push(index);
    }
    let mut changed = Vec::new();
    for (index, entry) in current.1.iter().enumerate() {
        if unmatched
            .get_mut(entry.as_str())
            .and_then(Vec::pop)
            .is_none()
        {
            changed.push(("drawn now", &current.0[index], entry.as_str()));
        }
    }
    let mut gone: Vec<usize> = unmatched.into_values().flatten().collect();
    gone.sort_unstable();
    for index in gone {
        changed.push((
            "drawn before",
            &previous.0[index],
            previous.1[index].as_str(),
        ));
    }
    changed
}

/// A harness the oracle drives, with the damage the compositor would compute
/// for every frame it publishes, checked against what the frame changed.
pub struct Driven {
    pub harness: Harness,
    damage: FrameDamage,
    pub measurer: TextMeasurer,
    /// The last frame the harness published, and the damage computed for it.
    pub last: Option<Drawn>,
    pub last_damage: Option<DamageRegion>,
    /// Frames the harness had published before it was handed to
    /// [`Driven::new`] (0 for the oracle's harnesses, which are built
    /// unsettled; a planted-defect test hands over a settled one).
    pub frames_before: u64,
    pub frames: u64,
    pub damage_checked: u64,
    /// Frames whose damage covered the whole window (the first frame, a
    /// resize, a full reconcile): on those the damage check cannot fail.
    pub full_damage_frames: u64,
    /// Of `damage_checked`, the changed primitives checked against a damage
    /// smaller than the window.
    pub damage_checked_partial: u64,
    pub moved_replays: u64,
    /// Frames a slot published before the newest one it published (an
    /// input frame, then a content frame at L(k)). The capture keeps the
    /// newest, so their changes were damage-checked together with its, as
    /// a render thread that found both in its mailbox composites them.
    pub merged_frames: u64,
}

/// The harness's text measurer: the deterministic font's, the one layout
/// shapes with, as a window's compositor measures with the window's.
pub fn measurer_of(h: &Harness) -> TextMeasurer {
    h.environment()
        .get::<TextMeasurer>()
        .cloned()
        .expect("the oracle harness installs the deterministic font's measurer")
}

impl Driven {
    pub fn new(harness: Harness) -> Self {
        let measurer = measurer_of(&harness);
        let damage = FrameDamage::new(measurer.clone());
        let frames_before = harness.frames_rendered();
        let mut driven = Self {
            harness,
            damage,
            measurer,
            last: None,
            last_damage: None,
            frames_before,
            frames: 0,
            damage_checked: 0,
            full_damage_frames: 0,
            damage_checked_partial: 0,
            moved_replays: 0,
            merged_frames: 0,
        };
        driven.settle();
        if driven.last.is_none() {
            // A settled harness was handed over: its frame is on screen and
            // every settle slot was clean.
            driven.adopt_retained_frame();
        }
        driven
    }

    /// Pump one native slot. When it published a frame, check that frame's
    /// damage and keep it as the last frame; a clean slot changes nothing,
    /// as a window draws nothing in it. Returns whether the slot published.
    /// Panics if the damage misses a change, or if the harness published a
    /// frame outside this method since the last one: every frame must go
    /// through here, so none escapes the damage check.
    pub fn pump(&mut self) -> bool {
        self.assert_every_frame_driven();
        let before = self.harness.frames_rendered();
        self.harness.pump();
        let published = self.harness.frames_rendered() - before;
        if published == 0 {
            return false;
        }
        // A resize's geometry is applied by the frame: read the viewport
        // after it.
        let viewport = self.harness.container_mut().size();
        let damage = &mut self.damage;
        let measurer = &self.measurer;
        // The recompute checks cover kui's frame, not the oracle's own
        // measuring of it: keep them off from the end of the frame to the
        // end of the damage check.
        let checks = incremental_oracle::recompute_on_hit();
        incremental_oracle::set_recompute_on_hit(false);
        let (drawn, region) = self.harness.inspect_frame(|recorded| {
            (
                Drawn::from_recorded(recorded, measurer),
                damage.diff(recorded, viewport),
            )
        });
        let window = Rect::from_xywh(0.0, 0.0, viewport.width, viewport.height);
        let full_window = incremental_oracle::uncovered(window, &region).is_empty();
        self.full_damage_frames += u64::from(full_window);
        if let Some(previous) = &self.last {
            match check_damage(previous, &drawn, &region, viewport, Some(&self.measurer)) {
                Ok(checked) => {
                    self.damage_checked += checked;
                    if !full_window {
                        self.damage_checked_partial += checked;
                    }
                }
                Err(problem) => panic!("A5 damage check, frame {}: {problem}", self.frames),
            }
        }
        incremental_oracle::set_recompute_on_hit(checks);
        self.frames += published;
        self.merged_frames += published - 1;
        self.moved_replays += drawn.moved_replays;
        self.last = Some(drawn);
        self.last_damage = Some(region);
        true
    }

    /// Take the frame on screen as the last frame, without a pump: the
    /// damage baseline for the next one.
    fn adopt_retained_frame(&mut self) {
        let viewport = self.harness.container_mut().size();
        let damage = &mut self.damage;
        let measurer = &self.measurer;
        let (drawn, region) = self.harness.inspect_frame(|recorded| {
            (
                Drawn::from_recorded(recorded, measurer),
                damage.diff(recorded, viewport),
            )
        });
        self.last = Some(drawn);
        self.last_damage = Some(region);
    }

    /// Panics unless every frame the harness published since [`Self::new`]
    /// went through [`Self::pump`] (a helper that pumps internally would
    /// publish frames the damage check never sees).
    pub fn assert_every_frame_driven(&self) {
        let rendered = self.harness.frames_rendered() - self.frames_before;
        assert_eq!(
            rendered, self.frames,
            "A5: the harness rendered {rendered} frames since the oracle took it over, the \
             oracle drove {}: a frame was rendered outside Driven::pump, so its damage was \
             never checked",
            self.frames,
        );
    }

    /// Work the container has left for a next frame: a rebuild, a layout,
    /// registry dirt, or a scheduler wake (a lane request such as an
    /// attributed relayout, or an animation or timer registration). `None`
    /// when a window would render nothing more.
    pub fn pending_work(&mut self) -> Option<PendingWork> {
        let container = self.harness.container_mut();
        let work = PendingWork {
            rebuild: container.needs_rebuild(),
            layout: container.needs_layout(),
            registry: container.dirty_registry().has_dirty(),
            wake: container.scheduler().next_wake().is_some(),
        };
        work.any().then_some(work)
    }

    /// `Harness::pump_until_idle`, with every frame through [`Self::pump`],
    /// and one more reason to pump: a registration wake due now, which a
    /// window takes in its next slot. So the frames published are the ones
    /// a window publishes, in order.
    pub fn pump_until_idle(&mut self) {
        const MAX_ITERATIONS: u32 = 256;
        let mut iterations = 0_u32;
        let mut silent = 0_u32;
        loop {
            let now = self.harness.now();
            let wake_due = self
                .harness
                .scheduler()
                .next_wake()
                .is_some_and(|at| at <= now);
            if self.harness.is_idle() && !wake_due {
                break;
            }
            silent = if self.pump() { 0 } else { silent + 1 };
            iterations += 1;
            assert!(
                silent < 2 || self.harness.is_idle(),
                "A5: the oracle tree left work that asked for no frame in two slots \
                 (a window would never draw it)"
            );
            assert!(
                iterations < MAX_ITERATIONS,
                "the oracle tree did not settle after {MAX_ITERATIONS} slots"
            );
        }
    }

    /// [`settle`], with every frame through [`Self::pump`]. Always pumps at
    /// least twice, so the last frame is one the settled tree drew.
    pub fn settle(&mut self) {
        self.pump_until_idle();
        for _ in 0..2 {
            self.harness.advance_time(SETTLE_JUMP);
            self.pump();
            self.pump_until_idle();
        }
    }

    /// The canonical form of the last frame and the tree after it.
    pub fn frame(&mut self) -> CanonicalFrame {
        let drawn = self.last.clone().expect("the harness has rendered");
        CanonicalFrame::new(&drawn, &mut self.harness)
    }
}

/// Work a container has left for a next frame ([`Driven::pending_work`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PendingWork {
    pub rebuild: bool,
    pub layout: bool,
    pub registry: bool,
    pub wake: bool,
}

impl PendingWork {
    pub fn any(self) -> bool {
        self.rebuild || self.layout || self.registry || self.wake
    }

    /// The work in `self` that `allowed` does not allow, if any.
    fn beyond(self, allowed: Self) -> Option<Self> {
        let rest = Self {
            rebuild: self.rebuild && !allowed.rebuild,
            layout: self.layout && !allowed.layout,
            registry: self.registry && !allowed.registry,
            wake: self.wake && !allowed.wake,
        };
        rest.any().then_some(rest)
    }
}

impl std::fmt::Display for PendingWork {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "needs_rebuild {}, needs_layout {}, registry dirt {}, scheduler wake {}",
            self.rebuild, self.layout, self.registry, self.wake
        )
    }
}

/// The work an element's hover reaction may leave for the frames after the
/// one that changed its hover, when that frame gave the element the hover
/// and when it took it away.
#[derive(Clone, Copy, Debug)]
struct HoverReaction {
    gained: PendingWork,
    lost: PendingWork,
}

/// The hover reaction of an element type, or `None` for a type whose
/// reaction the oracle does not know (which fails the run, naming it, so a
/// new hoverable element is described here before it is tolerated). The
/// `layout()` call that changes the hover under the still pointer also runs
/// the rebuild and the layout its reactions ask for, so a reaction leaves
/// only motion that runs over the next frames:
///
/// - a `ScrollbarElement` shows a gained hover at once and leaves nothing;
///   one the pointer left eases the strip and the track back through an
///   animation that marks the scroll view, and an `Auto` bar arms its idle
///   fade (registry dirt and a wake);
/// - a `Button` shows its hover in the frame and leaves nothing either way.
fn hover_reaction(type_name: &str) -> Option<HoverReaction> {
    if type_name.starts_with("Scrollbar") {
        Some(HoverReaction {
            gained: PendingWork::default(),
            lost: PendingWork {
                registry: true,
                wake: true,
                ..PendingWork::default()
            },
        })
    } else if type_name.starts_with("Button") {
        Some(HoverReaction {
            gained: PendingWork::default(),
            lost: PendingWork::default(),
        })
    } else {
        None
    }
}

/// One incremental harness of the oracle: plain, or with the
/// recompute-on-hit checks on while it is driven.
pub struct Side {
    pub checks: bool,
    pub driven: Driven,
    pub live: Live,
    /// The frame that applied the last operation, when that operation must
    /// be final in one frame or is a wheel scroll.
    pub first: Option<FirstFrame>,
    /// Counts over the first frames this side checked.
    pub first_counts: FirstFrameCounts,
    /// The `Memo` check on each price write this side applied with the
    /// recompute checks on.
    pub memo_writes: MemoWriteCounts,
    /// What the first-frame checks tolerated since the caller last took
    /// them (a hover reaction after the frame, a frame that changed
    /// nothing), one line each, for the run's log.
    pub notes: Vec<String>,
}

/// The frame that applied a one-frame operation, with what the oracle needs
/// to judge it.
///
/// Such a frame must already equal a fresh build of the state and leave no
/// work for a next frame, with one exception: when the operation
/// moved a different element under a stationary pointer, the post-layout
/// hover refresh hovers it inside the frame, and the same `layout()` call
/// runs the rebuild and the layout its hover reaction asks for; a reaction
/// that eases still takes more frames ([`hover_reaction`]: a scrollbar the
/// pointer left narrows and dims over the next frames). So when hover
/// moved, the frame may leave the work those reactions leave and no other,
/// and it and the frame after it may differ from the fresh build only
/// inside the rects of the elements that lost hover and ease back from it
/// ([`easing_lost_hover_rects`]: a gained hover, a button's lost hover and
/// a hover change onto an element with no reaction, such as a row
/// background, all show in the frame, so their rects tolerate nothing); the
/// layout and everything else must already be final. A theme switch gets no
/// exception: the frame it asks for installs the theme and reconciles the
/// whole tree, and asks for no frame after it
/// (`theme_switch_leaves_no_frame_behind.rs`).
///
/// The frame that applies a wheel scroll gets a weaker check
/// ([`Op::scroll_first_frame`]): its scroll offset and layout must be
/// final, and it may differ from the fresh build only inside the scroll
/// view's scrollbars (they fade in) and the hover rects; it may leave work.
pub struct FirstFrame {
    pub frame: CanonicalFrame,
    pub scroll: ScrollOffset,
    /// Window rects, after the frame, of the elements that lost hover in it
    /// and ease back from it ([`easing_lost_hover_rects`]), plus, after a
    /// wheel scroll, the scroll view's scrollbars: where the frame may
    /// differ from the fresh build.
    pub late_rects: Vec<Rect>,
    pub hover_moved: bool,
    /// Short type names of the elements that lost hover in the frame and
    /// are still in the tree.
    pub hover_lost: Vec<String>,
    /// Short type names of the elements that gained hover in the frame.
    pub hover_gained: Vec<String>,
    /// The frame applied a wheel scroll (the weaker check).
    pub scrolled: bool,
    /// Work the frame left for a next frame (`Driven::pending_work`).
    pub left_work: Option<PendingWork>,
    /// When a one-frame operation's frame left work: whether the next frame
    /// drew the same frame again.
    #[allow(dead_code, reason = "read by the frame-timing reproducers' messages")]
    pub next_frame_same: Option<bool>,
    /// That next frame, when it drew something else: compared with the
    /// fresh build too.
    pub next_frame: Option<CanonicalFrame>,
}

impl FirstFrame {
    /// The work a one-frame operation's frame left that the hover reactions
    /// of the elements whose hover it changed do not explain, described;
    /// `None` when it left none, or when it applied a wheel scroll (which
    /// may leave work).
    fn unexplained_work(&self) -> Option<String> {
        let work = self.left_work.filter(|_| !self.scrolled)?;
        let mut allowed = PendingWork::default();
        let mut unknown = Vec::new();
        let lost = self.hover_lost.iter().map(|name| (name, true));
        let gained = self.hover_gained.iter().map(|name| (name, false));
        for (type_name, lost) in lost.chain(gained).filter(|_| self.hover_moved) {
            match hover_reaction(type_name) {
                Some(reaction) => {
                    let reaction = if lost { reaction.lost } else { reaction.gained };
                    allowed.rebuild |= reaction.rebuild;
                    allowed.layout |= reaction.layout;
                    allowed.registry |= reaction.registry;
                    allowed.wake |= reaction.wake;
                }
                None => unknown.push(type_name.as_str()),
            }
        }
        let rest = work.beyond(allowed)?;
        Some(format!(
            "the frame that applied the operation left work for a next frame ({work}); beyond \
             what {} explains: {rest}{}",
            if self.hover_moved {
                "the hover change"
            } else {
                "nothing"
            },
            if self.hover_moved {
                format!(
                    " (hover left {:?} and reached {:?}; no known hover reaction for \
                     {unknown:?})",
                    self.hover_lost, self.hover_gained
                )
            } else {
                String::new()
            },
        ))
    }
}

/// What the first frames of a run did, for the summary.
#[derive(Clone, Copy, Debug, Default)]
pub struct FirstFrameCounts {
    /// Frames that applied a one-frame operation.
    pub frames: u64,
    /// Of those, frames in which hover moved under a stationary pointer.
    pub hover_moved: u64,
    /// Of those, frames that differed from the fresh build inside the hover
    /// rects only (the hover reaction came later).
    pub hover_late: u64,
    /// Frames that left work whose next frame drew the same frame again: a
    /// window renders a frame that changes nothing.
    pub redundant_next_frames: u64,
    /// Frames that left work whose next frame drew something else; each
    /// such next frame is compared with the fresh build.
    pub next_frames_compared: u64,
    /// Of those, next frames that differed from the fresh build inside the
    /// hover rects only.
    pub next_frames_late: u64,
    /// Frames that applied a theme switch, and of those, frames whose next
    /// frame drew the same frame again (counted in `redundant_next_frames`
    /// too).
    pub theme_frames: u64,
    pub theme_redundant: u64,
    /// Frames that applied a wheel scroll.
    pub scroll_frames: u64,
    /// Of those, frames that differed from the fresh build (inside the
    /// scrollbars and hover rects only).
    pub scroll_late: u64,
}

impl FirstFrameCounts {
    pub fn add(&mut self, other: &Self) {
        self.frames += other.frames;
        self.hover_moved += other.hover_moved;
        self.hover_late += other.hover_late;
        self.redundant_next_frames += other.redundant_next_frames;
        self.next_frames_compared += other.next_frames_compared;
        self.next_frames_late += other.next_frames_late;
        self.theme_frames += other.theme_frames;
        self.theme_redundant += other.theme_redundant;
        self.scroll_frames += other.scroll_frames;
        self.scroll_late += other.scroll_late;
    }
}

/// The `Memo` check per price write: how many skips kui took on the
/// dirty-inner arm (`CheckedHits::memo_dirty_inner`) in the frame that
/// applied each write that changed a price, on a checked harness.
#[derive(Clone, Copy, Debug, Default)]
pub struct MemoWriteCounts {
    /// Price writes that changed a price, applied with the checks on.
    pub writes: u64,
    /// The fewest and most dirty-inner `Memo` checks one such write's frame
    /// made (`None` before the first write).
    pub min: Option<u64>,
    pub max: u64,
}

impl MemoWriteCounts {
    fn record(&mut self, dirty_inner_checks: u64) {
        self.writes += 1;
        self.min = Some(
            self.min
                .map_or(dirty_inner_checks, |min| min.min(dirty_inner_checks)),
        );
        self.max = self.max.max(dirty_inner_checks);
    }

    pub fn add(&mut self, other: &Self) {
        self.writes += other.writes;
        self.min = match (self.min, other.min) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        self.max = self.max.max(other.max);
    }
}

impl Side {
    pub fn label(&self) -> &'static str {
        if self.checks {
            "checked (recompute-on-hit on)"
        } else {
            "plain (recompute-on-hit off)"
        }
    }

    pub fn scroll_offset(&mut self) -> ScrollOffset {
        scroll_offset(&mut self.driven.harness)
    }
}

/// The window rects, as the current tree lays them out, of the elements
/// `lost` names (they lost hover in the frame) whose type eases back from a
/// lost hover: its [`hover_reaction`] leaves work when the pointer leaves it,
/// as a scrollbar's strip and track do. Ids no longer in the tree are
/// skipped. Only such an element still draws its hover change over the next
/// frames, so only its rect is a place a first frame may differ from the
/// fresh build. A gained hover shows in the frame that changes it (that
/// frame's `layout()` runs the reaction), and a lost hover that does not
/// ease (a button's) shows there too, so neither tolerates anything; nor
/// does a hover change onto a row background or a spacer.
fn easing_lost_hover_rects(h: &mut Harness, lost: &[kui::interaction::ElementId]) -> Vec<Rect> {
    element_rects_where(h, &|element| {
        lost.contains(&element.element_id())
            && hover_reaction(&short_type_name(element.oracle_type_name()))
                .is_some_and(|reaction| reaction.lost.any())
    })
}

/// The short type names of the elements `ids` names in the current tree;
/// ids no longer in the tree are skipped (an unmounted element reacts to
/// nothing).
fn element_types(h: &mut Harness, ids: &[kui::interaction::ElementId]) -> Vec<String> {
    element_names_where(h, &|element| ids.contains(&element.element_id()))
}

/// The short type names, in pre-order, of the elements of `h`'s tree that
/// `wanted` picks.
fn element_names_where(h: &mut Harness, wanted: &dyn Fn(&dyn AnyElement) -> bool) -> Vec<String> {
    elements_where(h, wanted, &|element| {
        short_type_name(element.oracle_type_name())
    })
}

/// The ids, in pre-order, of the elements of `h`'s tree that `wanted` picks.
fn element_ids_where(
    h: &mut Harness,
    wanted: &dyn Fn(&dyn AnyElement) -> bool,
) -> Vec<kui::interaction::ElementId> {
    elements_where(h, wanted, &|element| element.element_id())
}

/// `take` of each element of `h`'s tree that `wanted` picks, in pre-order.
fn elements_where<T>(
    h: &mut Harness,
    wanted: &dyn Fn(&dyn AnyElement) -> bool,
    take: &dyn Fn(&dyn AnyElement) -> T,
) -> Vec<T> {
    fn walk<T>(
        element: &dyn AnyElement,
        wanted: &dyn Fn(&dyn AnyElement) -> bool,
        take: &dyn Fn(&dyn AnyElement) -> T,
        out: &mut Vec<T>,
    ) {
        if wanted(element) {
            out.push(take(element));
        }
        for child in element.children() {
            walk(child.as_element(), wanted, take, out);
        }
    }
    let mut out = Vec::new();
    if let Some(root) = h.container_mut().reconciler().root() {
        walk(root, wanted, take, &mut out);
    }
    out
}

/// The `MemoElement<Quote>` of the row `id` in `model`: each row has one,
/// and the tree holds the rows in the model's order.
fn row_quote_memo(h: &mut Harness, model: &Model, id: u64) -> kui::interaction::ElementId {
    let memos = element_ids_where(h, &|element| {
        short_type_name(element.oracle_type_name()) == "MemoElement<Quote>"
    });
    assert_eq!(
        memos.len(),
        model.rows.len(),
        "A5: the tree must hold one Memo<Quote> per row of the model"
    );
    let index = model
        .rows
        .iter()
        .position(|row| row.id == id)
        .expect("the written row is in the model");
    memos[index]
}

/// The window rects of the scroll view's scrollbars, as the current tree
/// lays them out.
fn scrollbar_rects(h: &mut Harness) -> Vec<Rect> {
    element_rects_where(h, &|element| {
        short_type_name(element.oracle_type_name()).starts_with("Scrollbar")
    })
}

/// The window rects of the elements `wanted` picks, as the current tree
/// lays them out.
fn element_rects_where(h: &mut Harness, wanted: &dyn Fn(&dyn AnyElement) -> bool) -> Vec<Rect> {
    fn walk(
        element: &dyn AnyElement,
        rect: Rect,
        wanted: &dyn Fn(&dyn AnyElement) -> bool,
        out: &mut Vec<Rect>,
    ) {
        if wanted(element) {
            out.push(rect);
        }
        let bounds = element.cached_child_bounds();
        for (index, child) in element.children().iter().enumerate() {
            let local = bounds.get(index).copied().unwrap_or(Rect::ZERO);
            let child_rect = Rect::new(
                Point::new(
                    rect.origin.x + local.origin.x,
                    rect.origin.y + local.origin.y,
                ),
                local.size,
            );
            walk(child.as_element(), child_rect, wanted, out);
        }
    }
    let container = h.container_mut();
    let size = container.size();
    let mut out = Vec::new();
    if let Some(root) = container.reconciler().root() {
        walk(root, Rect::new(Point::ZERO, size), wanted, &mut out);
    }
    out
}

/// The incremental side of the oracle: one or two harnesses driven op by op
/// from one model. A plain harness gets the full-strength frame comparison
/// (a recompute check repairs what it recomputes, so it could hide a stale
/// entry from the comparison); a checked one runs every recompute-on-hit
/// check as it goes.
pub struct Incremental {
    pub model: Model,
    /// Where the last pointer move landed, if any.
    pub pointer: Option<Point>,
    pub sides: Vec<Side>,
}

impl Incremental {
    /// One harness per entry of `checks`, each with the recompute-on-hit
    /// checks on or off.
    pub fn new(model: Model, checks: &[bool]) -> Self {
        let sides = checks
            .iter()
            .map(|&checks| {
                incremental_oracle::set_recompute_on_hit(checks);
                let (harness, live) = build_unsettled_harness(&model);
                let driven = Driven::new(harness);
                incremental_oracle::set_recompute_on_hit(false);
                Side {
                    checks,
                    driven,
                    live,
                    first: None,
                    first_counts: FirstFrameCounts::default(),
                    memo_writes: MemoWriteCounts::default(),
                    notes: Vec::new(),
                }
            })
            .collect();
        Self {
            model,
            pointer: None,
            sides,
        }
    }

    /// Apply `op` to the model and to every side. An operation that must be
    /// final in one frame, and a wheel scroll, get exactly one pump first,
    /// whose frame, hover change and leftover work are kept for the
    /// comparison (and, when a one-frame operation's frame left work, one
    /// more frame shows whether that work changed anything); then every side
    /// settles. Every frame goes through `Driven::pump`.
    ///
    /// On a checked side, the frame that applies a price write that changes
    /// the price must check the skip kui took with a dirty inner
    /// (`CheckedHits::memo_dirty_inner`) on that row's own `Memo<Quote>`,
    /// found by id (`incremental_oracle::take_checked_memo_dirty_inner_ids`),
    /// not on any other memo of the frame: the write marks only the row's
    /// price scope, under the row's equal `Memo<Quote>`. It panics otherwise.
    pub fn apply(&mut self, op: &Op) {
        // `Observable::set` notifies only on a change, so only a write that
        // changes the price reaches the tree.
        let price_changes = match op {
            Op::Price { id, cents } => self
                .model
                .rows
                .iter()
                .any(|row| row.id == *id && row.price != *cents),
            _ => false,
        };
        op.apply_to_model(&mut self.model);
        if let Op::Pointer { x, y } = op {
            self.pointer = Some(Point::new(*x, *y));
        }
        for side in &mut self.sides {
            incremental_oracle::set_recompute_on_hit(side.checks);
            // The memo the write's frame must skip on the dirty-inner arm.
            let written_memo = match op {
                Op::Price { id, .. } if side.checks && price_changes => {
                    Some(row_quote_memo(&mut side.driven.harness, &self.model, *id))
                }
                _ => None,
            };
            let _ = incremental_oracle::take_checked_memo_dirty_inner_ids();
            op.write(&self.model, &side.live, &mut side.driven.harness);
            side.first = None;
            let one_frame = op.final_in_one_frame();
            if one_frame || op.scroll_first_frame() {
                let hovered = side.driven.harness.hovered();
                side.driven.pump();
                if let Some(memo) = written_memo {
                    let skipped = incremental_oracle::take_checked_memo_dirty_inner_ids();
                    side.memo_writes.record(skipped.len() as u64);
                    assert!(
                        skipped.contains(&memo),
                        "A5: the frame that applied {op:?} checked no Memo skip taken with a dirty \
                         inner on the row's Memo<Quote> {memo:?} (it checked that arm on \
                         {skipped:?}): the write marks only the row's price scope, so the \
                         reconciler should reach the row's equal Memo<Quote> through a dirty path"
                    );
                }
                let frame = side.driven.frame();
                let scroll = scroll_offset(&mut side.driven.harness);
                let hovered_now = side.driven.harness.hovered();
                let hover_moved = hovered_now != hovered;
                let (mut late_rects, hover_lost, hover_gained) = if hover_moved {
                    (
                        easing_lost_hover_rects(&mut side.driven.harness, hovered.as_slice()),
                        element_types(&mut side.driven.harness, hovered.as_slice()),
                        element_types(&mut side.driven.harness, hovered_now.as_slice()),
                    )
                } else {
                    (Vec::new(), Vec::new(), Vec::new())
                };
                if !one_frame {
                    late_rects.extend(scrollbar_rects(&mut side.driven.harness));
                }
                let left_work = side.driven.pending_work();
                let next = left_work.filter(|_| one_frame).map(|_| {
                    side.driven.pump();
                    side.driven.frame()
                });
                let next_frame_same = next
                    .as_ref()
                    .map(|next| diff_frames(next, &frame).is_none());
                let next_frame = next.filter(|_| next_frame_same == Some(false));
                let theme = matches!(op, Op::Theme { .. });
                let counts = &mut side.first_counts;
                if one_frame {
                    counts.frames += 1;
                    counts.hover_moved += u64::from(hover_moved);
                    counts.redundant_next_frames += u64::from(next_frame_same == Some(true));
                    counts.next_frames_compared += u64::from(next_frame.is_some());
                    if theme {
                        counts.theme_frames += 1;
                        counts.theme_redundant += u64::from(next_frame_same == Some(true));
                    }
                } else {
                    counts.scroll_frames += 1;
                }
                if let (Some(work), Some(same)) = (left_work, next_frame_same) {
                    side.notes.push(format!(
                        "the frame that applied it left work ({work}) whose next frame drew {}{}",
                        if same {
                            "the same frame again"
                        } else {
                            "a different frame (compared with the fresh build)"
                        },
                        if hover_moved {
                            format!(
                                "; hover moved under the still pointer, off {hover_lost:?} onto \
                                 {hover_gained:?}"
                            )
                        } else {
                            String::new()
                        },
                    ));
                }
                side.first = Some(FirstFrame {
                    frame,
                    scroll,
                    late_rects,
                    hover_moved,
                    hover_lost,
                    hover_gained,
                    scrolled: !one_frame,
                    left_work,
                    next_frame_same,
                    next_frame,
                });
            }
            side.driven.settle();
            incremental_oracle::set_recompute_on_hit(false);
        }
    }

    /// Compare `side`'s frames after the last operation with fresh builds:
    /// the frame that applied it, when it must be final in one frame (see
    /// [`FirstFrame`]), the frame after it when that one drew something
    /// else, and the settled frame. `None` when all hold.
    pub fn mismatch(&mut self, side: usize, fresh: &mut FreshFrames) -> Option<String> {
        let pointer = self.pointer;
        let side = &mut self.sides[side];
        let settled = side.driven.frame();
        let scroll = side.scroll_offset();
        let expected = fresh.get(&self.model, scroll, pointer);
        let measurer = side.driven.measurer.clone();
        let mut problems = String::new();
        if let Some(first) = &side.first {
            let may_differ = first.hover_moved || first.scrolled;
            if let Some(diff) = diff_frames(&first.frame, expected) {
                let inside = may_differ.then(|| {
                    differs_only_inside(&first.frame, expected, &first.late_rects, &measurer)
                });
                match inside {
                    Some(Ok(())) if first.scrolled => side.first_counts.scroll_late += 1,
                    Some(Ok(())) => {
                        side.first_counts.hover_late += 1;
                        side.notes.push(format!(
                            "hover moved under the still pointer and the frame that applied it \
                             differed from a fresh build inside the hover rects {:?} only (the \
                             hover reaction came a frame late)",
                            first.late_rects
                        ));
                    }
                    Some(Err(reach)) => {
                        let _ = write!(
                            problems,
                            "the frame that applied the operation differs from a fresh build of \
                             the state:\n{}",
                            diff.summary
                        );
                        let _ = writeln!(
                            problems,
                            "  it may differ only inside the {} rects {:?}; the difference \
                             reaches past them: {reach}",
                            if first.scrolled {
                                "scrollbar and hover"
                            } else {
                                "hover"
                            },
                            first.late_rects,
                        );
                    }
                    None => {
                        let _ = write!(
                            problems,
                            "the frame that applied the operation differs from a fresh build of \
                             the state:\n{}",
                            diff.summary
                        );
                    }
                }
            }
            if let Some(next) = &first.next_frame
                && let Some(diff) = diff_frames(next, expected)
            {
                let inside = first
                    .hover_moved
                    .then(|| differs_only_inside(next, expected, &first.late_rects, &measurer));
                match inside {
                    Some(Ok(())) => {
                        side.first_counts.next_frames_late += 1;
                        side.notes.push(format!(
                            "the frame after the one that applied it differed from a fresh \
                             build inside the hover rects {:?} only",
                            first.late_rects
                        ));
                    }
                    Some(Err(reach)) => {
                        let _ = write!(
                            problems,
                            "the frame after the one that applied the operation differs from a \
                             fresh build of the state:\n{}  it may differ only inside the hover \
                             rects {:?}; the difference reaches past them: {reach}\n",
                            diff.summary, first.late_rects,
                        );
                    }
                    None => {
                        let _ = write!(
                            problems,
                            "the frame after the one that applied the operation differs from a \
                             fresh build of the state:\n{}",
                            diff.summary
                        );
                    }
                }
            }
            if first.scroll != scroll {
                let _ = writeln!(
                    problems,
                    "the scroll offset moved after the frame that applied the operation: \
                     {:?} then {scroll:?}",
                    first.scroll
                );
            }
            if let Some(unexplained) = first.unexplained_work() {
                let _ = writeln!(problems, "{unexplained}");
            }
        }
        if let Some(diff) = diff_frames(&settled, expected) {
            let _ = write!(
                problems,
                "the settled frame differs from a fresh build of the state:\n{}",
                diff.summary
            );
        }
        (!problems.is_empty()).then_some(problems)
    }
}

/// Whether `frame` differs from `expected` only inside `rects` (grown by
/// 1 px): its layout rows match within the coordinate tolerance, and every
/// primitive one draws and the other does not lies inside one of `rects`.
/// `Err` says what reaches past them.
fn differs_only_inside(
    frame: &CanonicalFrame,
    expected: &CanonicalFrame,
    rects: &[Rect],
    measurer: &TextMeasurer,
) -> Result<(), String> {
    if let Some(layout) = diff_lists("layout rects", &frame.layout, &expected.layout) {
        return Err(format!("in the layout rows:\n{layout}"));
    }
    outside_rects(frame, expected, rects, measurer).map_or(Ok(()), Err)
}

/// The first primitive one of `a` and `b` draws and the other does not (as
/// a multiset of canonical entries) whose bounds reach outside every rect of
/// `rects` (grown by 1 px), described; `None` when every such primitive lies
/// inside one of them.
fn outside_rects(
    a: &CanonicalFrame,
    b: &CanonicalFrame,
    rects: &[Rect],
    measurer: &TextMeasurer,
) -> Option<String> {
    const SLACK: f32 = 1.0;
    let inside = |bounds: Rect| {
        rects.iter().any(|rect| {
            bounds.origin.x >= rect.origin.x - SLACK
                && bounds.origin.y >= rect.origin.y - SLACK
                && bounds.origin.x + bounds.size.width <= rect.origin.x + rect.size.width + SLACK
                && bounds.origin.y + bounds.size.height <= rect.origin.y + rect.size.height + SLACK
        })
    };
    for (when, primitive, entry) in
        changed_primitives((&a.primitives, &a.display), (&b.primitives, &b.display))
    {
        match incremental_oracle::primitive_damage(primitive, Some(measurer)) {
            PrimitiveDamage::Nothing => {}
            PrimitiveDamage::Rect(bounds) if inside(bounds) => {}
            other => {
                return Some(format!(
                    "{when}, bounds {other:?}\n    {}",
                    excerpt(entry, 0)
                ));
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// The fresh build

/// Bypasses kui's caches on this thread until dropped, and keeps the
/// recompute checks off meanwhile (a bypassed cache has no hit to check). It
/// also records which elements the layout and rebuild passes reach
/// (`incremental_oracle::visited_ids`), for [`fresh_frame`]'s checks.
pub struct FreshScope {
    recompute: bool,
    bypass: bool,
    record_ids: bool,
}

impl FreshScope {
    pub fn enter() -> Self {
        let recompute = incremental_oracle::recompute_on_hit();
        let bypass = incremental_oracle::bypass_caches();
        let record_ids = incremental_oracle::record_visit_ids();
        incremental_oracle::set_recompute_on_hit(false);
        incremental_oracle::set_bypass_caches(true);
        incremental_oracle::set_record_visit_ids(true);
        Self {
            recompute,
            bypass,
            record_ids,
        }
    }
}

/// Puts back the three switches as they were at [`FreshScope::enter`], so a
/// scope opened inside another leaves the outer one's bypass on.
impl Drop for FreshScope {
    fn drop(&mut self) {
        incremental_oracle::set_record_visit_ids(self.record_ids);
        incremental_oracle::set_bypass_caches(self.bypass);
        incremental_oracle::set_recompute_on_hit(self.recompute);
    }
}

/// The reference frame for `model`: a new harness built from the model with
/// every kui cache bypassed, the scroll offset and pointer position copied
/// in (a full relayout after the offset), then a full-tree reconcile, then
/// one frame that rebuilds nothing and lays the whole tree out again from
/// scratch, whose output and layout are the reference.
///
/// So the reference is: `View::build` of the whole tree, a reconcile of
/// every element against the final state (the hover the pointer move set
/// included: no subtree is dirty-skipped, the one incremental skip the
/// bypass switch does not reach), then a cache-free full layout and a
/// re-record of every primitive. Both are checked element by element, by
/// id, not by a count that a two-pass parent's repeat calls could fill:
/// the frame that runs the full reconcile runs the rebuild of every element
/// a view describes, and the last frame runs no `View::rebuild`, runs its
/// child's `layout` on every `layout_child` call, and calls `layout_child`
/// for exactly the tree's elements that a `layout_child` call lays out (the
/// root included; see [`laid_out_through_layout_child`]). (It also counts no
/// layout-cache hit, which holds by construction while the bypass switch is
/// on: that only pins that the switch still reaches the layout owner.) So
/// its layout does not rest on what the settle rounds' incremental relayouts
/// left in place.
pub fn fresh_frame(model: &Model, scroll: ScrollOffset, pointer: Option<Point>) -> CanonicalFrame {
    let _fresh = FreshScope::enter();
    let (mut h, _live) = build_harness(model);
    if scroll != ScrollOffset::default() {
        {
            let root = h
                .container_mut()
                .reconciler_mut()
                .root_mut()
                .expect("the oracle tree is mounted");
            find_scroll_view_mut(root)
                .expect("the oracle tree has a ScrollView")
                .set_scroll_offset(scroll);
        }
        h.container_mut().force_full_relayout();
        // The hook marks the tree and asks for no frame; a window lays out
        // only in a frame something asked for.
        h.request_frame(Lane::Layout);
        settle(&mut h);
    }
    if let Some(pointer) = pointer {
        h.move_mouse(pointer.x, pointer.y);
        settle(&mut h);
    }
    let frame = checked_reference_frame(&mut h);
    drop(h);
    frame
}

/// The checked tail of [`fresh_frame`], for a settled harness built under a
/// [`FreshScope`]: a full-tree reconcile, checked by element id in the one
/// frame that runs it, a settle, then one frame that rebuilds nothing and
/// lays the whole tree out from scratch, checked by element id too. Panics
/// naming the elements a pass skipped.
pub fn checked_reference_frame(h: &mut Harness) -> CanonicalFrame {
    assert!(
        incremental_oracle::bypass_caches() && incremental_oracle::record_visit_ids(),
        "A5: a reference frame is built under a FreshScope"
    );
    // The forced reconcile asks for a Rebuild frame and runs in its rebuild:
    // check that one frame's rebuilds alone, before the settle's frames add
    // their own.
    h.container_mut().force_full_tree_reconcile();
    incremental_oracle::reset_visits();
    h.pump();
    let rebuilt = incremental_oracle::visited_ids().rebuilt;
    let unreconciled = element_names_where(h, &|element| {
        described_by_a_view(element) && !rebuilt.contains(&element.element_id())
    });
    assert!(
        unreconciled.is_empty(),
        "A5: the fresh harness's full-tree reconcile ran no rebuild for these elements its views \
         describe ({} elements rebuilt): {unreconciled:?}",
        rebuilt.len(),
    );
    settle(h);
    h.container_mut().force_full_relayout();
    // The hook marks the tree and asks for no frame; a window lays out only
    // in a frame something asked for.
    h.request_frame(Lane::Layout);
    incremental_oracle::reset_visits();
    let published = h.frames_rendered();
    let frame = pumped_frame(h);
    assert_eq!(
        h.frames_rendered(),
        published + 1,
        "A5: the fresh reference frame must be a frame the pump published",
    );
    let visits = incremental_oracle::visits();
    let laid_out = incremental_oracle::visited_ids().laid_out;
    assert_eq!(
        visits.rebuild_runs, 0,
        "A5: the fresh reference frame ran View::rebuild ({visits:?})"
    );
    // Under the bypass `layout_child` reads no owner entry, so this holds by
    // construction: it pins that the bypass still reaches the layout owner.
    // The check after it is the one that can fail on its own: every
    // `layout_child` call ran its child's `layout`.
    assert_eq!(
        visits.layout_hits, 0,
        "A5: the bypass no longer reaches the layout owner: the fresh reference frame counted a \
         layout-cache hit ({visits:?})"
    );
    assert!(
        visits.layout_runs >= visits.layout_visits,
        "A5: a layout_child call in the fresh reference frame returned without running its \
         child's layout ({} layout_child calls, {} layout runs): a skip the bypass does not \
         reach ({visits:?})",
        visits.layout_visits,
        visits.layout_runs,
    );
    let expected = element_ids_where(h, &laid_out_through_layout_child).len();
    let skipped = element_names_where(h, &|element| {
        laid_out_through_layout_child(element) && !laid_out.contains(&element.element_id())
    });
    assert!(
        skipped.is_empty() && laid_out.len() == expected,
        "A5: the fresh reference frame must call layout_child for exactly the {expected} \
         elements of the tree a layout_child call lays out; it reached {} distinct elements in \
         {} calls and skipped {skipped:?}",
        laid_out.len(),
        visits.layout_visits,
    );
    frame
}

/// Whether a view describes `element`: every element does but the
/// container's overlay host (the root) and overlay layer, and the
/// scrollbars a `ScrollViewElement` builds and reconciles itself. Those are
/// built without a view, so no reconcile reaches them.
fn described_by_a_view(element: &dyn AnyElement) -> bool {
    let name = short_type_name(element.oracle_type_name());
    !(name.starts_with("OverlayHost")
        || name.starts_with("OverlayLayer")
        || name.starts_with("Scrollbar"))
}

/// Whether a `layout_child` call lays `element` out: every element is,
/// the root included (the container lays it out through one), but the
/// scrollbars a `ScrollViewElement` places itself. Their slots come from the
/// scroll view's own layout (`refresh_child_bounds`, from its viewport size
/// and style), which the frame runs, with no `layout_child` call.
fn laid_out_through_layout_child(element: &dyn AnyElement) -> bool {
    !short_type_name(element.oracle_type_name()).starts_with("Scrollbar")
}

/// Fresh frames for one model state, built once per (scroll offset, pointer)
/// the sides need.
pub struct FreshFrames {
    built: Vec<(ScrollOffset, Option<Point>, CanonicalFrame)>,
}

impl FreshFrames {
    pub fn new() -> Self {
        Self { built: Vec::new() }
    }

    pub fn get(
        &mut self,
        model: &Model,
        scroll: ScrollOffset,
        pointer: Option<Point>,
    ) -> &CanonicalFrame {
        let index = match self
            .built
            .iter()
            .position(|(s, p, _)| *s == scroll && *p == pointer)
        {
            Some(index) => index,
            None => {
                self.built
                    .push((scroll, pointer, fresh_frame(model, scroll, pointer)));
                self.built.len() - 1
            }
        };
        &self.built[index].2
    }
}
