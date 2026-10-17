//! Shared fixture for the KUI v2 A5 oracle tests: the model, the
//! representative tree, the operations, the canonical T0 frame and the fresh
//! build. See `docs/superpowers/plans/2026-10-17-kui-v2-a5-oracle.md`.
//!
//! The model is plain data and is the only state. Each harness gets its own
//! [`Live`] observables built from it, so the fresh harness never shares a
//! subscription, a theme controller or a text system with the incremental
//! one. Interaction state that the model does not hold (the scroll offset,
//! the pointer position) is copied across when the fresh harness is built.

#![allow(dead_code)]

use std::fmt::Write as _;
use std::time::Duration;

use kui::incremental_oracle;
use kui::layout::VerticalAlignment;
use kui::prelude::*;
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

/// One watchlist row: label, the row's own price scope, a memoized badge
/// and a hoverable button. Every third row is a repaint boundary.
fn row_view(row: &RowHandle, theme: &OracleTheme) -> DynView {
    let price = row.price.clone();
    let id = row.id;
    let content = HStack::new((
        TextView::new(row.label.clone()).color(theme.text),
        Spacer::new(),
        Reactive::scope(move |cx: &mut ReactiveContext<'_>| {
            let theme = theme_of(cx);
            let cents = cx.read(&price);
            let color = if cents >= 0 { theme.up } else { theme.down };
            TextView::new(format_price(cents)).color(color)
        }),
        RectView::filled(badge_color(id))
            .size(8.0 + (id % 3) as f32 * 4.0, 8.0)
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

fn status(live: Live) -> impl View {
    Reactive::scope(move |cx: &mut ReactiveContext<'_>| {
        let theme = theme_of(cx);
        let show = cx.read(&live.show_details);
        TextView::new("connected")
            .color(theme.text)
            .padding(4.0)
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

/// Build a harness for `model` with its own observables and theme controller.
pub fn build_harness(model: &Model) -> (Harness, Live) {
    let live = Live::from_model(model);
    let view_live = live.clone();
    let mut h = Harness::builder()
        .size(model.window.0, model.window.1)
        .deterministic_font()
        .record_dispatch(false)
        .build(move || Box::new(oracle_view(view_live)));
    h.container_mut().set_theme_controller(live.theme.erased());
    settle(&mut h);
    (h, live)
}

/// Pump to idle, let the timers that hide transient chrome (the scrollbar's
/// idle fade) fire, and pump to idle again, so a frame depends on state, not
/// on how long ago the last input came.
///
/// `pump_until_idle` does not wait for a registration parked on a deadline,
/// even one the advanced clock has passed (a host wakes for it), so each
/// round pumps one frame after the jump to fire what came due. Two rounds
/// cover a deadline armed by the first round's frames.
pub fn settle(h: &mut Harness) {
    h.pump_until_idle();
    for _ in 0..2 {
        h.advance_time(Duration::from_secs(3));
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

fn find_scroll_rect(element: &dyn AnyElement, origin: Point, size: Size) -> Option<Rect> {
    if element.as_any().is::<ScrollViewElement>() {
        return Some(Rect::new(origin, size));
    }
    let bounds = element.cached_child_bounds();
    element
        .children()
        .iter()
        .enumerate()
        .find_map(|(index, child)| {
            let local = bounds.get(index).copied().unwrap_or(Rect::ZERO);
            find_scroll_rect(
                child.as_element(),
                Point::new(origin.x + local.origin.x, origin.y + local.origin.y),
                local.size,
            )
        })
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

/// The watchlist's window rect.
pub fn scroll_rect(h: &mut Harness) -> Rect {
    let container = h.container_mut();
    let size = container.size();
    let root = container
        .reconciler()
        .root()
        .expect("the oracle tree is mounted");
    find_scroll_rect(root, Point::ZERO, size).expect("the oracle tree has a ScrollView")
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
    Scroll {
        dy: f64,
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
    /// A random operation that is valid for `model`. `scroll_area` is where a
    /// wheel lands and where most pointer moves go, so they meet the rows.
    ///
    /// `with_sidebar` adds sidebar-width changes to the mix. They trigger F-9
    /// (a stale placement under a layout-cache hit, see `a5_f9_reproducer`),
    /// so the default runs leave them out until that is fixed: most seeds
    /// would otherwise stop at their first width change and test nothing
    /// after it.
    pub fn random(model: &Model, scroll_area: Rect, with_sidebar: bool, rng: &mut Rng) -> Self {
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
            8 => Self::Resize {
                width: rng.range_f32(560.0, 900.0).round(),
                height: rng.range_f32(360.0, 640.0).round(),
            },
            9 => Self::Scroll {
                dy: f64::from(rng.range_f32(-260.0, 260.0).round()),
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
}

/// The incremental side of the oracle: one harness driven op by op.
pub struct Incremental {
    pub harness: Harness,
    pub live: Live,
    pub model: Model,
    /// Where the last pointer move landed, if any.
    pub pointer: Option<Point>,
}

impl Incremental {
    pub fn new(model: Model) -> Self {
        let (harness, live) = build_harness(&model);
        Self {
            harness,
            live,
            model,
            pointer: None,
        }
    }

    /// Apply `op` to the model, the observables and the harness, then settle.
    pub fn apply(&mut self, op: &Op) {
        let model = &mut self.model;
        let live = &self.live;
        let h = &mut self.harness;
        match op {
            Op::Price { id, cents } => {
                if let Some(row) = model.rows.iter_mut().find(|row| row.id == *id) {
                    row.price = *cents;
                }
                if let Some(handle) = live.rows.peek().iter().find(|handle| handle.id == *id) {
                    handle.price.set(*cents);
                }
            }
            Op::Counter(value) => {
                model.counter = *value;
                live.counter.set(*value);
            }
            Op::Title(title) => {
                model.title.clone_from(title);
                live.title.set(title.clone());
            }
            Op::Insert {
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
                live.publish_rows(model);
            }
            Op::Remove { at } => {
                model.rows.remove(*at);
                live.publish_rows(model);
            }
            Op::Move { from, to } => {
                let row = model.rows.remove(*from);
                model.rows.insert(*to, row);
                live.publish_rows(model);
            }
            Op::Relabel { at, label } => {
                model.rows[*at].label.clone_from(label);
                live.publish_rows(model);
            }
            Op::SidebarWidth(width) => {
                model.sidebar_width = *width;
                live.sidebar_width.set(*width);
            }
            Op::Resize { width, height } => {
                model.window = (*width, *height);
                h.resize(*width, *height);
            }
            Op::Scroll { dy } => {
                let area = scroll_rect(h);
                let center = area.center();
                h.scroll(0.0, *dy, center.x, center.y);
            }
            Op::Pointer { x, y } => {
                self.pointer = Some(Point::new(*x, *y));
                h.move_mouse(*x, *y);
            }
            Op::Theme { dark } => {
                model.dark = *dark;
                live.theme.set_mode(if *dark {
                    ThemeMode::Dark
                } else {
                    ThemeMode::Light
                });
                // The theme wakes the host through its redraw signal; the
                // harness pumps a rebuild only for tree or registry dirt.
                h.container_mut().rebuild();
            }
            Op::Details { show } => {
                model.show_details = *show;
                live.show_details.set(*show);
            }
        }
        settle(h);
    }
}

// ---------------------------------------------------------------------------
// The canonical frame

/// The canonical T0 frame: the display list in draw order, every replayed
/// slice moved by its `replay_delta`, and one row per element of the tree
/// (pre-order: depth, short type name, window rect).
#[derive(Clone, Debug)]
pub struct CanonicalFrame {
    pub display: Vec<String>,
    pub layout: Vec<String>,
}

/// Render `h`'s current frame and canonicalize it.
pub fn canonical_frame(h: &mut Harness) -> CanonicalFrame {
    let (primitives, _ids, slices) = h.render_owned_recording();
    let mut deltas = vec![None; primitives.len()];
    for slice in &slices {
        if let Some(delta) = slice.replay_delta {
            for entry in deltas.iter_mut().take(slice.end).skip(slice.start) {
                *entry = Some(delta);
            }
        }
    }
    let display = primitives
        .iter()
        .zip(&deltas)
        .map(|(primitive, delta)| match delta {
            Some(delta) => format!("{:?}", primitive.pre_transformed(delta)),
            None => format!("{primitive:?}"),
        })
        .collect();
    let container = h.container_mut();
    let size = container.size();
    let mut layout = Vec::new();
    if let Some(root) = container.reconciler().root() {
        layout_rows(root, 0, Rect::new(Point::ZERO, size), &mut layout);
    }
    CanonicalFrame { display, layout }
}

fn layout_rows(element: &dyn AnyElement, depth: usize, rect: Rect, rows: &mut Vec<String>) {
    rows.push(format!(
        "{:indent$}{} [{:?}, {:?}, {:?} x {:?}]",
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
// The fresh build

/// Bypasses kui's caches on this thread until dropped, and keeps the
/// recompute checks off meanwhile (a bypassed cache has no hit to check).
pub struct FreshScope {
    recompute: bool,
}

impl FreshScope {
    pub fn enter() -> Self {
        let recompute = incremental_oracle::recompute_on_hit();
        incremental_oracle::set_recompute_on_hit(false);
        incremental_oracle::set_bypass_caches(true);
        Self { recompute }
    }
}

impl Drop for FreshScope {
    fn drop(&mut self) {
        incremental_oracle::set_bypass_caches(false);
        incremental_oracle::set_recompute_on_hit(self.recompute);
    }
}

/// The reference frame for `model`: a new harness built from the model with
/// every kui cache bypassed, the scroll offset and pointer position copied
/// in, then one forced full frame (full-tree reconcile, full relayout).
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
        h.container_mut().force_full_frame();
        settle(&mut h);
    }
    if let Some(pointer) = pointer {
        h.move_mouse(pointer.x, pointer.y);
    }
    h.container_mut().force_full_frame();
    settle(&mut h);
    let frame = canonical_frame(&mut h);
    drop(h);
    frame
}
