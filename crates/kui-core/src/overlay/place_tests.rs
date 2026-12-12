//! [`place`]'s rules (1.3 P2p): worked cases first, then properties over
//! seeded random anchors, panels, windows and rules.

use kui_types::{Align, Point, Rect, Size};

use super::{Place, Side, place};

/// A 400 x 300 window at 2x, its whole area safe.
const SAFE: Rect = Rect::from_xywh(0.0, 0.0, 400.0, 300.0);

/// A 100 x 24 button at (`x`, `y`).
const fn button(x: f32, y: f32) -> Rect {
    Rect::from_xywh(x, y, 100.0, 24.0)
}

/// Below, start-aligned, 4 points off the anchor, 8 from the edges.
const MENU: Place = Place {
    gap: 4.0,
    margin: 8.0,
    ..Place::new(Side::Below)
};

#[test]
fn a_menu_opens_below_its_button_start_aligned() {
    let (at, side) = place(
        button(20.0, 40.0),
        Size::new(160.0, 120.0),
        SAFE,
        2.0,
        MENU,
        None,
    );
    assert_eq!(side, Side::Below);
    assert_eq!(at, Point::new(20.0, 68.0), "the button's left, 4 below it");
}

/// Near the bottom edge a menu flips above; it then keeps above while it
/// fits there, though below would fit again (sticky), and goes back below
/// only when above runs out of room.
#[test]
fn a_flipped_menu_stays_flipped_while_it_fits() {
    let menu = Size::new(160.0, 120.0);
    let (at, side) = place(button(20.0, 230.0), menu, SAFE, 2.0, MENU, None);
    assert_eq!(side, Side::Above, "34 points below, 218 above");
    assert_eq!(at.y, 230.0 - 4.0 - 120.0);
    let (_, kept) = place(button(20.0, 140.0), menu, SAFE, 2.0, MENU, Some(side));
    assert_eq!(
        kept,
        Side::Above,
        "below fits again, above still fits: kept"
    );
    let (_, fresh) = place(button(20.0, 140.0), menu, SAFE, 2.0, MENU, None);
    assert_eq!(fresh, Side::Below, "control: opened here, it goes below");
    let (_, back) = place(
        button(20.0, 100.0),
        menu,
        SAFE,
        2.0,
        MENU,
        Some(Side::Above),
    );
    assert_eq!(back, Side::Below, "88 points above: it flips back");
}

/// A menu taller than the room on both sides takes the side with more room
/// and shifts inside the window, over its button, as macOS menus do.
#[test]
fn a_long_menu_takes_the_roomier_side_and_overlaps_its_button() {
    let long = Size::new(160.0, 250.0);
    let (at, side) = place(button(20.0, 180.0), long, SAFE, 2.0, MENU, None);
    assert_eq!(side, Side::Above, "168 points above, 84 below");
    assert_eq!(at.y, 8.0, "clamped to the margin");
    assert!(at.y + long.height > 180.0, "it covers the button");
}

/// The boundaries of the side rule. A panel that fits its side exactly
/// stays there, though the opposite side has more room (132 points); when
/// neither side fits and both have the same room, the start side (the one
/// taken last time, else the declared one) is kept.
#[test]
fn an_exact_fit_stays_and_an_equal_room_tie_keeps_the_start_side() {
    let menu = Size::new(160.0, 120.0);
    let (at, side) = place(button(20.0, 144.0), menu, SAFE, 2.0, MENU, None);
    assert_eq!(
        (at, side),
        (Point::new(20.0, 172.0), Side::Below),
        "exactly 120 points below: it fits there"
    );
    let last = Some(Side::Above);
    let (at, side) = place(button(20.0, 132.0), menu, SAFE, 2.0, MENU, last);
    assert_eq!(
        (at, side),
        (Point::new(20.0, 8.0), Side::Above),
        "exactly 120 points above: kept there"
    );
    let long = Size::new(160.0, 250.0);
    let (at, side) = place(button(20.0, 138.0), long, SAFE, 2.0, MENU, None);
    assert_eq!(
        (at, side),
        (Point::new(20.0, 42.0), Side::Below),
        "126 points on each side: the declared side is kept"
    );
    let (at, side) = place(button(20.0, 138.0), long, SAFE, 2.0, MENU, last);
    assert_eq!(
        (at, side),
        (Point::new(20.0, 8.0), Side::Above),
        "126 points on each side: the side taken last is kept"
    );
}

/// A panel larger than the room keeps its top-left inside it.
#[test]
fn a_panel_larger_than_the_room_keeps_its_start_inside() {
    let huge = Size::new(900.0, 900.0);
    let (at, _) = place(button(20.0, 40.0), huge, SAFE, 2.0, MENU, None);
    assert_eq!(at, Point::new(8.0, 8.0));
}

/// A submenu opens to the right of its row, top-aligned, and flips left at
/// the window's right edge. A context menu hangs below its click point and
/// flips above it at the bottom edge, shifted in from the right edge.
#[test]
fn a_submenu_flips_left_at_the_right_edge() {
    let sub = Place {
        margin: 8.0,
        ..Place::new(Side::Right)
    };
    let panel = Size::new(140.0, 90.0);
    let (at, side) = place(button(40.0, 60.0), panel, SAFE, 2.0, sub, None);
    assert_eq!((at, side), (Point::new(140.0, 60.0), Side::Right));
    let (at, side) = place(button(220.0, 60.0), panel, SAFE, 2.0, sub, None);
    assert_eq!((at, side), (Point::new(80.0, 60.0), Side::Left));
    let context = Place {
        margin: 8.0,
        ..Place::new(Side::Below)
    };
    let click = Rect::from_xywh(390.0, 290.0, 0.0, 0.0);
    let (at, side) = place(click, panel, SAFE, 2.0, context, None);
    assert_eq!((at, side), (Point::new(252.0, 200.0), Side::Above));
}

/// Centre and end alignment line up the panel's centre and end with the
/// anchor's; with `shift` off the panel may leave the window.
#[test]
fn alignment_lines_up_centres_and_ends() {
    let panel = Size::new(60.0, 40.0);
    let centred = Place {
        align: Align::Center,
        ..MENU
    };
    let (at, _) = place(button(100.0, 40.0), panel, SAFE, 2.0, centred, None);
    assert_eq!(at.x, 120.0);
    let ended = Place {
        align: Align::Max,
        shift: false,
        ..MENU
    };
    let (at, _) = place(button(-80.0, 40.0), panel, SAFE, 2.0, ended, None);
    assert_eq!(at.x, -40.0, "not shifted: it leaves the window");
}

/// `Over` puts the chosen row on the anchor and never flips; a long list
/// slides back inside the room.
#[test]
fn over_puts_the_row_on_the_anchor_and_never_flips() {
    let over = Place {
        margin: 8.0,
        ..Place::new(Side::Over { row_y: 48.0 })
    };
    let (at, side) = place(
        button(20.0, 140.0),
        Size::new(120.0, 120.0),
        SAFE,
        2.0,
        over,
        None,
    );
    assert_eq!(
        (at, side),
        (Point::new(20.0, 92.0), Side::Over { row_y: 48.0 })
    );
    let (at, side) = place(
        button(20.0, 20.0),
        Size::new(120.0, 120.0),
        SAFE,
        2.0,
        over,
        None,
    );
    assert_eq!(side, Side::Over { row_y: 48.0 });
    assert_eq!(at.y, 8.0, "shifted down inside the room");
}

/// The corner is on the device grid: half points at 2x, thirds at 3x.
#[test]
fn the_corner_snaps_to_device_pixels() {
    let anchor = Rect::from_xywh(10.3, 20.2, 50.0, 10.0);
    let (at, _) = place(anchor, Size::new(30.0, 30.0), SAFE, 2.0, MENU, None);
    assert_eq!(at, Point::new(10.5, 34.0));
    let (at, _) = place(anchor, Size::new(30.0, 30.0), SAFE, 3.0, MENU, None);
    assert_eq!((at.x * 3.0).round(), 31.0);
}

/// Odd inputs do not panic: a NaN anchor, a scale of 0, below 0, NaN or
/// infinity (each counts as 1) and a negative margin (counts as 0).
#[test]
fn odd_inputs_do_not_panic() {
    let nan = Rect::from_xywh(f32::NAN, 0.0, 10.0, 10.0);
    let _ = place(nan, Size::new(10.0, 10.0), SAFE, 2.0, MENU, None);
    for scale in [0.0, -2.0, f32::NAN, f32::INFINITY] {
        let ten = Size::new(10.0, 10.0);
        let (at, _) = place(button(20.25, 40.0), ten, SAFE, scale, MENU, None);
        assert_eq!(at, Point::new(20.0, 68.0), "{scale} counts as 1");
    }
    let loose = Place {
        margin: -20.0,
        ..MENU
    };
    let (at, _) = place(
        button(-50.0, 40.0),
        Size::new(10.0, 10.0),
        SAFE,
        1.0,
        loose,
        None,
    );
    assert_eq!(at.x, 0.0, "clamped to the window's edge, not past it");
}

/// SplitMix64, seeded: the properties' cases.
struct Cases(u64);

impl Cases {
    const fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// A value in `[low, high)` on a quarter-point grid, so every input is
    /// exact in f32.
    fn quarter(&mut self, low: f32, high: f32) -> f32 {
        let steps = ((high - low) * 4.0) as u64;
        low + (self.next() % steps.max(1)) as f32 / 4.0
    }

    fn pick<T: Copy>(&mut self, from: &[T]) -> T {
        from[(self.next() % from.len() as u64) as usize]
    }
}

/// One random case: an anchor anywhere around a window, a panel, rules and
/// the side taken last time.
struct Case {
    anchor: Rect,
    panel: Size,
    safe: Rect,
    scale: f32,
    rules: Place,
    last: Option<Side>,
}

const SIDES: [Side; 5] = [
    Side::Below,
    Side::Above,
    Side::Right,
    Side::Left,
    Side::Over { row_y: 36.0 },
];

impl Case {
    fn draw(cases: &mut Cases) -> Self {
        let scale = cases.pick(&[1.0, 1.25, 1.5, 1.75, 2.0, 3.0]);
        let safe = Rect::from_xywh(
            cases.quarter(0.0, 40.0),
            cases.quarter(0.0, 60.0),
            cases.quarter(120.0, 1600.0),
            cases.quarter(120.0, 1000.0),
        );
        let mut anchor = Rect::from_xywh(
            cases.quarter(safe.left() - 60.0, safe.right() + 60.0),
            cases.quarter(safe.top() - 60.0, safe.bottom() + 60.0),
            cases.pick(&[0.0, 1.0, 24.0, 100.0, 300.0]),
            cases.pick(&[0.0, 18.0, 24.0, 60.0]),
        );
        let mut panel = Size::new(cases.quarter(1.0, 900.0), cases.quarter(1.0, 1100.0));
        if cases.next().is_multiple_of(2) {
            // Layout's own values: every edge and size on the device grid,
            // inexact in f32 at 1.25x, 1.5x, 1.75x and 3x.
            let on_grid = |v: f32| (v * scale).round() / scale;
            anchor = Rect::from_xywh(
                on_grid(anchor.left()),
                on_grid(anchor.top()),
                on_grid(anchor.width() + 0.37),
                on_grid(anchor.height() + 0.37),
            );
            panel = Size::new(on_grid(panel.width), on_grid(panel.height));
        }
        let side = cases.pick(&SIDES);
        let rules = Place {
            side,
            align: cases.pick(&[Align::Min, Align::Center, Align::Max]),
            gap: cases.pick(&[0.0, 2.0, 4.0, 10.0, -1.0]),
            margin: cases.pick(&[0.0, 6.0, 8.0, 20.0]),
            flip: !cases.next().is_multiple_of(4),
            shift: !cases.next().is_multiple_of(4),
            match_anchor_width: false,
        };
        let last = match cases.next() % 5 {
            0 => None,
            1 | 2 => Some(side),
            3 => Some(side.opposite()),
            _ => Some(cases.pick(&SIDES)),
        };
        Self {
            anchor,
            panel,
            safe,
            scale,
            rules,
            last,
        }
    }

    fn run(&self) -> (Point, Side) {
        place(
            self.anchor,
            self.panel,
            self.safe,
            self.scale,
            self.rules,
            self.last,
        )
    }

    /// The room inside the margin: left, top, right, bottom.
    fn room(&self) -> [f32; 4] {
        let m = self.rules.margin;
        [
            self.safe.left() + m,
            self.safe.top() + m,
            self.safe.right() - m,
            self.safe.bottom() - m,
        ]
    }

    /// How far inside the room the panel's far edge is when it sits on
    /// `side` the gap off the anchor: at least 0 when it fits there.
    fn slack(&self, side: Side) -> f32 {
        let [left, top, right, bottom] = self.room();
        let (a, g, p) = (self.anchor, self.rules.gap, self.panel);
        match side {
            Side::Below => bottom - (a.bottom() + g + p.height),
            Side::Above => (a.top() - g - p.height) - top,
            Side::Right => right - (a.right() + g + p.width),
            Side::Left => (a.left() - g - p.width) - left,
            Side::Over { .. } => f32::INFINITY,
        }
    }

    fn fits(&self, side: Side) -> bool {
        self.slack(side) >= 0.0
    }

    /// The side the panel starts from: the last one while it is on the
    /// declared side's axis and not `Over`, else the declared one.
    fn start(&self) -> Side {
        let declared = self.rules.side;
        match self.last {
            Some(last)
                if !matches!(last, Side::Over { .. })
                    && last.is_vertical() == declared.is_vertical() =>
            {
                last
            }
            _ => declared,
        }
    }
}

const CASES: u64 = 50_000;
/// f32 slack on values up to a few thousand points at 3x.
const EPS: f32 = 2.0e-3;

fn on_grid(value: f32, scale: f32) -> bool {
    let px = value * scale;
    (px - px.round()).abs() <= EPS * scale
}

/// Every corner is on the device grid.
#[test]
fn every_corner_is_on_the_device_grid() {
    let mut cases = Cases(0x1_3f2);
    for _ in 0..CASES {
        let case = Case::draw(&mut cases);
        let (at, _) = case.run();
        assert!(
            on_grid(at.x, case.scale) && on_grid(at.y, case.scale),
            "{at:?} at {}x",
            case.scale
        );
    }
}

/// With `shift` on, a panel that fits the room with a device pixel to spare
/// lies inside it, and a larger one keeps its start edge inside it.
#[test]
fn a_shifted_panel_stays_in_the_room() {
    let mut cases = Cases(0x2_5e1);
    let mut checked = [0_u32; 2];
    for _ in 0..CASES {
        let mut case = Case::draw(&mut cases);
        case.rules.shift = true;
        let (at, _) = case.run();
        let [left, top, right, bottom] = case.room();
        let px = 1.0 / case.scale;
        for (start, extent, low, high) in [
            (at.x, case.panel.width, left, right),
            (at.y, case.panel.height, top, bottom),
        ] {
            if extent + px <= high - low {
                checked[0] += 1;
                assert!(start >= low - EPS && start + extent <= high + EPS, "inside");
            } else {
                checked[1] += 1;
                assert!(start >= low - EPS && start < low + px + EPS, "start kept");
            }
        }
    }
    assert!(
        checked.iter().all(|&n| n > 1_000),
        "control: both arms ran {checked:?}"
    );
}

/// A panel on a side with room enough never covers its anchor on the main
/// axis, but for under a device pixel: snapping to the grid inside the
/// room may take back a gap with less than a pixel to spare.
#[test]
fn a_panel_with_room_never_covers_its_anchor() {
    let mut cases = Cases(0x3_a77);
    let mut checked = 0_u32;
    for _ in 0..CASES {
        let mut case = Case::draw(&mut cases);
        case.rules.gap = case.rules.gap.max(0.0);
        let (at, side) = case.run();
        if matches!(side, Side::Over { .. }) || !case.fits(side) {
            continue;
        }
        checked += 1;
        let (a, g) = (case.anchor, case.rules.gap);
        let px = 1.0 / case.scale + EPS;
        let clear = match side {
            Side::Below => at.y >= a.bottom() + g - px,
            Side::Above => at.y + case.panel.height <= a.top() - g + px,
            Side::Right => at.x >= a.right() + g - px,
            Side::Left => at.x + case.panel.width <= a.left() - g + px,
            Side::Over { .. } => true,
        };
        assert!(clear, "{side:?} at {at:?} covers {a:?}");
    }
    assert!(checked > 10_000, "control: {checked} cases had room");
}

/// The side: kept while it fits (sticky), else the opposite side when it
/// fits, else the side with more room; never another axis; never a flip
/// with `flip` off or for `Over`. The oracle reads the panel's far edge
/// against the room, not the code's room sums, and lets a tie within f32
/// error go either way.
#[test]
fn the_side_follows_the_rules() {
    let mut cases = Cases(0x4_c0d);
    let mut arms = [0_u32; 4];
    // The cases the tie window skips, and those judged whose `last` was on
    // the other axis or `Over` (so the declared side started them).
    let (mut ties, mut foreign_last) = (0_u64, 0_u32);
    for _ in 0..CASES {
        let case = Case::draw(&mut cases);
        let (_, side) = case.run();
        let declared = case.rules.side;
        if matches!(declared, Side::Over { .. }) || !case.rules.flip {
            assert_eq!(side, declared, "no flip");
            arms[0] += 1;
            continue;
        }
        let start = case.start();
        let other = start.opposite();
        let (here, there) = (case.slack(start), case.slack(other));
        if here.abs() <= EPS || there.abs() <= EPS || (here - there).abs() <= EPS {
            // A tie within f32 error of the oracle's own sums: either side
            // of the axis is right.
            assert!(side == start || side == other, "{side:?} off the axis");
            ties += 1;
            continue;
        }
        if case.last.is_some_and(|last| {
            matches!(last, Side::Over { .. }) || last.is_vertical() != declared.is_vertical()
        }) {
            foreign_last += 1;
        }
        if case.fits(start) {
            assert_eq!(side, start, "kept while it fits");
            arms[1] += 1;
        } else if case.fits(other) {
            assert_eq!(side, other, "flipped to the side that fits");
            arms[2] += 1;
        } else {
            let more = if there > here { other } else { start };
            assert_eq!(side, more, "the side with more room");
            arms[3] += 1;
        }
    }
    assert!(
        arms.iter().all(|&n| n > 500),
        "control: every arm ran {arms:?}"
    );
    assert!(
        ties < CASES / 100,
        "control: {ties} ties skipped, 1 % or more"
    );
    assert!(
        foreign_last > 500,
        "control: {foreign_last} cases judged with a `last` off the axis or `Over`"
    );
}

/// Placing again with the side it took gives the same corner and side: a
/// still anchor never makes the panel flip back and forth.
#[test]
fn placing_again_with_the_side_taken_is_stable() {
    let mut cases = Cases(0x5_b1e);
    for _ in 0..CASES {
        let mut case = Case::draw(&mut cases);
        let first = case.run();
        case.last = Some(first.1);
        assert_eq!(case.run(), first);
    }
}

/// Unshifted, the cross axis lines up with the anchor: start edges, centres
/// or end edges, within half a device pixel.
#[test]
fn the_cross_axis_lines_up_with_the_anchor() {
    let mut cases = Cases(0x6_a11);
    for _ in 0..CASES {
        let mut case = Case::draw(&mut cases);
        case.rules.shift = false;
        let (at, side) = case.run();
        let (start, extent, a_start, a_extent) = if side.is_vertical() {
            (
                at.x,
                case.panel.width,
                case.anchor.left(),
                case.anchor.width(),
            )
        } else {
            (
                at.y,
                case.panel.height,
                case.anchor.top(),
                case.anchor.height(),
            )
        };
        let f = case.rules.align.to_factor();
        let want = a_start + (a_extent - extent) * f;
        assert!(
            (start - want).abs() <= 0.5 / case.scale + EPS,
            "{:?}: {start} against {want}",
            case.rules.align
        );
        if let Side::Over { row_y } = side {
            assert!((at.y + row_y - case.anchor.top()).abs() <= 0.5 / case.scale + EPS);
        }
    }
}

/// Moving the anchor and the window by a multiple of 4 points, whole
/// device pixels at every scale drawn, moves the corner by the same amount
/// and leaves the side.
#[test]
fn a_whole_pixel_move_moves_the_corner_alike() {
    let mut cases = Cases(0x7_d00);
    for _ in 0..CASES {
        let mut case = Case::draw(&mut cases);
        let (at, side) = case.run();
        let (dx, dy) = (
            4.0 * (cases.next() % 100) as f32,
            4.0 * (cases.next() % 100) as f32,
        );
        case.anchor = case.anchor.translate(dx, dy);
        case.safe = case.safe.translate(dx, dy);
        let (moved, moved_side) = case.run();
        assert_eq!(moved_side, side);
        assert!(
            (moved.x - at.x - dx).abs() <= 0.02 && (moved.y - at.y - dy).abs() <= 0.02,
            "{at:?} + ({dx}, {dy}) gave {moved:?}"
        );
    }
}

/// Sweeping the anchor step by step toward the edge on the declared side,
/// carrying the side taken, the panel flips away from that edge at most
/// once and never flips back: room on the far side only grows.
#[test]
fn a_sweep_toward_an_edge_flips_away_once() {
    let mut cases = Cases(0x8_5e0);
    let mut flipped = 0_u32;
    for _ in 0..2_000 {
        let mut case = Case::draw(&mut cases);
        case.rules.flip = true;
        let side = match case.rules.side {
            Side::Over { .. } => Side::Below,
            side => side,
        };
        case.rules.side = side;
        case.last = None;
        let (dx, dy) = match side {
            Side::Below => (0.0, 4.0),
            Side::Above => (0.0, -4.0),
            Side::Right => (4.0, 0.0),
            Side::Left | Side::Over { .. } => (-4.0, 0.0),
        };
        let mut left_once = false;
        for _ in 0..400 {
            let (_, took) = case.run();
            if left_once {
                assert_eq!(took, side.opposite(), "flipped back toward the edge");
            } else if took != side {
                assert_eq!(took, side.opposite());
                left_once = true;
                flipped += 1;
            }
            case.last = Some(took);
            case.anchor = case.anchor.translate(dx, dy);
        }
    }
    assert!(flipped > 1_000, "control: {flipped} sweeps flipped");
}

/// Sweeping the anchor away from the edge on the declared side, carrying
/// the side taken, changes the side at most once after the first
/// placement: a panel that started flipped comes back once the declared
/// side has room, then keeps it (the room there only grows).
#[test]
fn a_sweep_away_from_an_edge_changes_side_at_most_once() {
    let mut cases = Cases(0x9_a3a);
    let mut came_back = 0_u32;
    for _ in 0..2_000 {
        let mut case = Case::draw(&mut cases);
        case.rules.flip = true;
        let side = match case.rules.side {
            Side::Over { .. } => Side::Above,
            side => side,
        };
        case.rules.side = side;
        case.last = None;
        let (dx, dy) = match side {
            Side::Below => (0.0, -4.0),
            Side::Above => (0.0, 4.0),
            Side::Right => (-4.0, 0.0),
            Side::Left | Side::Over { .. } => (4.0, 0.0),
        };
        let (_, first) = case.run();
        case.last = Some(first);
        let mut changes = 0_u32;
        let mut taken = first;
        for _ in 0..400 {
            case.anchor = case.anchor.translate(dx, dy);
            let (_, took) = case.run();
            if took != taken {
                changes += 1;
                assert!(changes <= 1, "{side:?}: the side changed twice moving away");
                assert_eq!(took, side, "changed to a side other than the declared one");
                came_back += 1;
            }
            taken = took;
            case.last = Some(took);
        }
    }
    assert!(came_back > 100, "control: {came_back} sweeps came back");
}
