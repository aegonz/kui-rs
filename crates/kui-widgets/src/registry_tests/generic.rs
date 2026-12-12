//! The generic set (1.2 A4): the ten catalog-0 parts later controls draw,
//! as the catalog note declares them; the shipped probe feel's coverage of
//! catalog 0 and the panels catalog; and the pop-up metrics a scope holds.

use std::cell::Cell;
use std::ptr;

use kui_core::layout::Size;
use kui_core::node::{CatalogId, MountSpec, NodeKind, SegmentSpec};
use kui_core::phase::{Body, Config, MEASURE, MeasureCx, PAINT, PaintCx, Phases, Rd, lane};
use kui_records::FrameDelta;

use crate::catalog::{Shape, room};
use crate::feel::{
    Curve, Feel, Fill, Finish, Layer, Layout, Part, PopupMetrics, PopupMotion, Recipe, Shade,
    StateLook,
};
use crate::look::{Theme, WidgetProps};
use crate::panels;
use crate::probe;
use crate::theme::Token;
use crate::themes::Themes;
use crate::{Component, Ui, Widget};

/// The status finishes the generic set's status parts tone.
const STATUS: &[Finish] = &[
    Finish::Primary,
    Finish::Positive,
    Finish::Negative,
    Finish::Warning,
];

/// One generic part as the catalog note's table (§4.4) gives it: its cap,
/// ring, chassis rows, toned finishes, fallback and room.
struct Row {
    part: Part,
    cap: u32,
    ring: Option<Part>,
    rows: u8,
    toned: &'static [Finish],
    fallback: Part,
    room: &'static Layout,
}

/// The generic set, in declaration order.
fn table() -> [Row; 10] {
    let row = |part, cap, ring, rows, toned, fallback, room| Row {
        part,
        cap,
        ring,
        rows,
        toned,
        fallback,
        room,
    };
    let ring = Some(Part::FOCUS_RING);
    let primary: &'static [Finish] = &[Finish::Primary];
    [
        row(Part::TRACK, 4, None, 0, &[], Part::SUNKEN, &room::TRACK),
        row(Part::FILL, 4, None, 0, STATUS, Part::CHIP, &room::NONE),
        row(Part::THUMB, 5, ring, 2, &[], Part::KEY, &room::TOGGLE),
        row(Part::CHECK, 5, ring, 2, primary, Part::KEY, &room::TOGGLE),
        row(Part::RADIO, 5, ring, 2, primary, Part::KEY, &room::TOGGLE),
        row(Part::MENU_ITEM, 5, None, 0, &[], Part::ROW, &room::COMPACT),
        row(Part::POPOVER, 4, None, 0, &[], Part::FLOAT, &room::PANEL),
        row(Part::TOOLTIP, 4, None, 0, &[], Part::FLOAT, &room::COMPACT),
        row(Part::NOTICE, 5, None, 0, STATUS, Part::CHIP, &room::PANEL),
        row(Part::SKELETON, 3, None, 0, &[], Part::SUNKEN, &room::NONE),
    ]
}

/// Each generic part has the cap, ring, chassis rows, toned finishes,
/// fallback and room the catalog note gives it; none is required,
/// positioned or refusable; and they are catalog 0's last ten parts.
#[test]
fn generic_contract() {
    let table = table();
    let first = Part::ALL.len() - table.len();
    for (i, row) in table.iter().enumerate() {
        let part = row.part;
        assert!(
            part.is(Part::ALL[first + i]),
            "{part:?} is catalog 0's part {}",
            first + i
        );
        assert_eq!(
            part.id().catalog(),
            CatalogId::WIDGETS,
            "{part:?} is catalog 0's"
        );
        assert_eq!(part.cap(), row.cap, "{part:?}'s cap");
        assert_eq!(part.chassis().rows, row.rows, "{part:?}'s chassis rows");
        match (part.ring(), row.ring) {
            (Some(got), Some(want)) => assert!(got.is(want), "{part:?}'s ring"),
            (None, None) => {}
            (got, want) => panic!("{part:?}'s ring: {got:?}, not {want:?}"),
        }
        for finish in [
            Finish::Primary,
            Finish::Positive,
            Finish::Negative,
            Finish::Warning,
        ] {
            assert_eq!(
                part.toned(finish),
                row.toned.contains(&finish),
                "{part:?} tones {finish:?}"
            );
        }
        let fallback = part.fallback().expect("a generic part names a fallback");
        assert!(
            fallback.is(row.fallback),
            "{part:?} falls back to {:?}",
            row.fallback
        );
        assert!(ptr::eq(part.room(), row.room), "{part:?}'s room");
        assert!(!part.required(), "{part:?} is not required");
        assert!(matches!(part.shape(), Shape::Box), "{part:?} is a box");
        assert!(!part.positioned() && !part.refusable(), "{part:?}");
    }
}

/// The parts a shipped feel may leave to their fallbacks: the generic set,
/// until the PR of each control that draws one gives the shipped feels its
/// looks. The list only shrinks: a feel that styles a part on it fails
/// [`assert_covers`] until the part leaves the list.
pub(super) const UNSTYLED: [Part; 10] = [
    Part::TRACK,
    Part::FILL,
    Part::THUMB,
    Part::CHECK,
    Part::RADIO,
    Part::MENU_ITEM,
    Part::POPOVER,
    Part::TOOLTIP,
    Part::NOTICE,
    Part::SKELETON,
];

/// `feel` gives a row of its own to every catalog-0 part but those on
/// `unstyled`, to none of those, and to every part of the panels catalog.
fn assert_covers(name: &str, feel: &Feel, unstyled: &[Part]) {
    for &part in Part::ALL {
        let allowed = unstyled.iter().any(|u| u.is(part));
        assert_eq!(
            feel.styles(part),
            !allowed,
            "{name}: {part:?} {}",
            if allowed {
                "is styled: take it off the list"
            } else {
                "has no row of its own"
            }
        );
    }
    for part in panels::CATALOG.iter() {
        assert!(feel.styles(part), "{name}: {part:?} has no row of its own");
    }
}

/// The probe feel styles every catalog-0 part but the generic set, and
/// every part of the panels catalog (catalog note §5.4 item 8; the theme
/// crates check theirs).
#[test]
fn shipped_themes_cover_catalog0() {
    assert_covers("probe", &probe::FEEL, &UNSTYLED);
}

/// A feel's pop-up metrics are the ones it was given, its margin too;
/// `fits` takes a motion at its bounds (the longest, the least scale, the
/// longest slide) and refuses a dim outside 0 to 1, a negative or infinite
/// margin, a motion over its bound or with a non-finite curve, and a scale
/// or a slide past its bounds or not finite, on an enter or an exit. The
/// bounds are the design's figures.
#[test]
fn popup_metrics_are_checked() {
    const {
        assert!(PopupMotion::MAX_MS == 250);
        assert!(PopupMotion::MIN_SCALE.to_bits() == 0.97_f32.to_bits());
        assert!(PopupMotion::MAX_SLIDE.to_bits() == 4.0_f32.to_bits());
    };
    let given = probe::POPUP_METRICS;
    assert_eq!(probe::FEEL.popup_metrics(), given, "as given");
    assert!(
        probe::FEEL.popup_shadow_reach() > given.margin,
        "control: the probe's shadows reach past its margin"
    );
    let tight = probe::FEEL.derive("tight").popup(PopupMetrics {
        margin: 0.0,
        ..given
    });
    assert!(tight.fits(), "a zero margin fits");
    assert_eq!(tight.popup_metrics().margin, 0.0, "and is kept");
    let edge = PopupMotion {
        ms: PopupMotion::MAX_MS,
        scale: PopupMotion::MIN_SCALE,
        slide: PopupMotion::MAX_SLIDE,
        fade: true,
        ..given.enter
    };
    let at_bounds = probe::FEEL.derive("at bounds").popup(PopupMetrics {
        enter: edge,
        exit: edge,
        ..given
    });
    assert!(at_bounds.fits(), "a motion at its bounds fits");
    let still = PopupMotion {
        scale: 1.0,
        slide: 0.0,
        ..edge
    };
    let past = |motion: PopupMotion| {
        [
            PopupMetrics {
                enter: motion,
                ..given
            },
            PopupMetrics {
                exit: motion,
                ..given
            },
        ]
    };
    let motions = [
        PopupMotion {
            scale: PopupMotion::MIN_SCALE - 0.001,
            ..still
        },
        PopupMotion {
            scale: 1.001,
            ..still
        },
        PopupMotion {
            scale: f32::NAN,
            ..still
        },
        PopupMotion {
            scale: f32::INFINITY,
            ..still
        },
        PopupMotion {
            scale: f32::NEG_INFINITY,
            ..still
        },
        PopupMotion {
            slide: PopupMotion::MAX_SLIDE + 0.001,
            ..still
        },
        PopupMotion {
            slide: -0.001,
            ..still
        },
        PopupMotion {
            slide: f32::INFINITY,
            ..still
        },
        PopupMotion {
            slide: f32::NAN,
            ..still
        },
        PopupMotion {
            ms: PopupMotion::MAX_MS + 1,
            ..still
        },
        PopupMotion {
            curve: Curve::Bezier([0.0, f32::NAN, 1.0, 1.0]).to_core(),
            ..still
        },
    ];
    for bad in motions.into_iter().flat_map(past).chain([
        PopupMetrics { dim: 1.5, ..given },
        PopupMetrics { dim: -0.1, ..given },
        PopupMetrics {
            dim: f32::NAN,
            ..given
        },
        PopupMetrics {
            margin: -1.0,
            ..given
        },
        PopupMetrics {
            margin: f32::INFINITY,
            ..given
        },
    ]) {
        assert!(
            !probe::FEEL.derive("bad").popup(bad).fits(),
            "{bad:?} is refused"
        );
    }
}

/// A pop-up body's recipe with `layers` in FLOAT's room.
fn body(layers: &'static [Layer]) -> &'static Recipe {
    Box::leak(Box::new(Recipe::uniform(
        kui_core::paint::CornerRadii::all(14.0),
        1.0,
        StateLook {
            border: Token::FloatRim,
            ink: Token::Text,
            layers,
        },
        Part::FLOAT.room(),
    )))
}

/// The shadow reach counts the drawn outer shadows of the pop-up bodies,
/// their own rows or lent: the probe's deep FLOAT shadow (16 down, spread
/// -6, sigma 18) reaches 16 - 6 + 54 = 64; a clear shadow and a negative
/// sigma's blur do not count; a POPOVER row of its own counts; a shadow on
/// a part that is no pop-up body does not.
#[test]
fn popup_shadow_reach_counts_the_drawn_outer_shadows() {
    assert_eq!(probe::FEEL.popup_shadow_reach(), 64.0, "the probe's");
    let face = Layer::Face(Fill::Flat(Token::FloatHi));
    let deep = |token, sigma| Layer::Outer(Shade::new(0.0, 16.0, sigma, token).spread(-6.0));
    let clear: &'static [Layer] = Box::leak(Box::new([deep(Token::Clear, 18.0), face]));
    let unblurred: &'static [Layer] =
        Box::leak(Box::new([deep(Token::FloatShadowDeep, -18.0), face]));
    let big: &'static [Layer] = Box::leak(Box::new([
        Layer::Outer(Shade::new(0.0, 40.0, 20.0, Token::FloatShadowDeep)),
        face,
    ]));
    let reach = |feel: Feel| feel.popup_shadow_reach();
    assert_eq!(
        reach(probe::FEEL.derive("clear").part(Part::FLOAT, body(clear))),
        0.0,
        "a clear shadow is not drawn"
    );
    assert_eq!(
        reach(
            probe::FEEL
                .derive("unblurred")
                .part(Part::FLOAT, body(unblurred))
        ),
        16.0,
        "a negative sigma draws no blur, and the spread draws in"
    );
    assert_eq!(
        reach(probe::FEEL.derive("popover").part(Part::POPOVER, body(big))),
        100.0,
        "a POPOVER row of its own counts: 40 + 3 x 20"
    );
    assert_eq!(
        reach(probe::FEEL.derive("raised").part(Part::RAISED, body(big))),
        64.0,
        "RAISED is no pop-up body"
    );
}

thread_local! {
    /// The pop-up metrics each reader saw in Paint, in order.
    static POPUPS: Cell<Option<PopupMetrics>> = const { Cell::new(None) };
    /// How many times a reader painted.
    static PAINTS: Cell<u32> = const { Cell::new(0) };
}

/// A node that reads its look's pop-up metrics in Paint and draws nothing.
#[derive(Debug, Clone, Copy, PartialEq)]
struct PopupReader;

struct PopupReaderBody;

impl Body for PopupReaderBody {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        cx.constraints().constrain(Size::new(4.0, 4.0))
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, _cx: &mut PaintCx<'_>) {
        let w = rd.widget::<PopupReader>();
        POPUPS.set(Some(w.look.popup_metrics(rd)));
        PAINTS.set(PAINTS.get() + 1);
    }
}

impl Widget for PopupReader {
    type Body = PopupReaderBody;

    fn spec(&self) -> MountSpec {
        MountSpec::new(NodeKind::of(CatalogId::TEST, 237)).segment(SegmentSpec {
            overlay: false,
            root: false,
        })
    }

    fn make() -> PopupReaderBody {
        PopupReaderBody
    }
}

/// One pop-up reader.
#[derive(PartialEq)]
struct OneReader;

impl Component for OneReader {
    fn view(&self, ui: &mut Ui<'_>) {
        ui.add(PopupReader);
    }
}

/// A switch to a feel whose pop-up metrics differ repaints a reader of them
/// with the new feel's; a switch to a feel with the same metrics (and the
/// same rows) visits nothing.
#[test]
fn popup_metrics_follow_feel() {
    static FROM: Feel = probe::FEEL.derive("popup from");
    static SAME: Feel = probe::FEEL.derive("popup same");
    static TO: Feel = probe::FEEL.derive("popup to").popup(PopupMetrics {
        enter: PopupMotion {
            ms: 200,
            curve: Curve::Ease.to_core(),
            scale: 1.0,
            slide: 2.0,
            fade: true,
        },
        exit: PopupMotion::NONE,
        margin: 40.0,
        dim: 0.6,
    });
    const _: () = assert!(FROM.fits() && SAME.fits() && TO.fits());
    assert_ne!(
        FROM.popup_metrics(),
        TO.popup_metrics(),
        "control: they differ"
    );
    let theme = Theme::new(probe::SCHEME, probe::PALETTE, &FROM);
    let config = Config {
        nodes: 64,
        rows: 16,
        ..Config::default()
    };
    let mut unrooted = Phases::unrooted(config, || {}, |_| {});
    unrooted.set_viewport(64, 64, 1.0);
    let themes: Themes = theme.install_with(&mut unrooted.lease(), &[&panels::CATALOG]);
    let mut phases = unrooted.root(themes.root(OneReader));
    let mut delta = FrameDelta::new();
    phases.frame(true, &mut delta);
    delta.reset();
    assert_eq!(
        POPUPS.get(),
        Some(FROM.popup_metrics()),
        "the first frame's"
    );
    let mut switch = |feel: &'static Feel| {
        let id = themes.add_feel(&mut phases.lease(), feel);
        let before = phases.visits();
        let paints = PAINTS.get();
        assert!(themes.set_feel(&mut phases.lease(), id));
        phases.frame(false, &mut delta);
        delta.reset();
        (phases.visits().since(before), PAINTS.get() - paints)
    };
    let (same, painted) = switch(&SAME);
    assert_eq!(
        (same.lane(PAINT), same.lane(MEASURE), painted),
        (0, 0, 0),
        "control: the same metrics and rows visit nothing"
    );
    let (to, painted) = switch(&TO);
    assert!(to.lane(PAINT) > 0 && painted == 1, "the reader repaints");
    assert_eq!(
        POPUPS.get(),
        Some(TO.popup_metrics()),
        "with the new feel's"
    );
}
