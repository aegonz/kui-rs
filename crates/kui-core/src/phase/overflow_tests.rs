//! The overflow counter (`Visits::overflows`, `Phases::last_overflow`):
//! a child Place puts outside its parent, in whole device pixels, and a
//! commit run's text larger than its bound; a scrolling parent, a child or
//! node with no area, a dry query and text an ellipsis fits are not counted.

use std::sync::Arc;

use kui_records::DeltaCapacity;
use kui_text::{DeclaredStyles, StyleId, TextOverflow, TextStyle};

use super::*;
use crate::visits::{Overflow, OverflowSite};

/// When a [`Parent`] says that it scrolls its children.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Scrolls {
    Never,
    BeforePlacing,
    AfterPlacing,
}

/// A parent as large as its maximum: it commits each child tight to
/// `child` (or under its own constraints when `None`) and places child `k`
/// at `at[k]` (the last offset for the rest).
struct Parent {
    child: Option<Size>,
    at: Vec<[f32; 2]>,
    scrolls: Scrolls,
    /// It queries each child dry under this width first.
    query: Option<f32>,
}

impl Parent {
    fn new(child: Size, at: &[[f32; 2]]) -> Self {
        Self {
            child: Some(child),
            at: at.to_vec(),
            scrolls: Scrolls::Never,
            query: None,
        }
    }

    fn passing(at: &[[f32; 2]]) -> Self {
        Self {
            child: None,
            ..Self::new(Size::ZERO, at)
        }
    }
}

impl Body for Parent {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let c = cx.constraints();
        let mut child = cx.first_child();
        while let Some(at) = child {
            if let Some(width) = self.query {
                let narrow = Constraints {
                    min: Size::ZERO,
                    max: Size::new(width, c.max.height),
                };
                let _ = cx.size_of(at, narrow);
            }
            let inner = self.child.map_or(c, Constraints::tight);
            cx.measure(at, inner);
            child = cx.next_sibling(at);
        }
        c.max
    }

    fn place(&mut self, _rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        if self.scrolls == Scrolls::BeforePlacing {
            cx.scrolls();
        }
        let mut child = cx.first_child();
        let mut k = 0;
        while let Some(at) = child {
            let [x, y] = self.at[k.min(self.at.len() - 1)];
            cx.place(at, x, y);
            k += 1;
            child = cx.next_sibling(at);
        }
        if self.scrolls == Scrolls::AfterPlacing {
            cx.scrolls();
        }
    }
}

/// A leaf as large as its constraints let it be at its least.
struct Leaf;

/// A leaf that asks for twice its box: Measure's clamp keeps it in its
/// box, and it places nothing.
struct Greedy;

impl Body for Greedy {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let max = cx.constraints().max;
        Size::new(max.width * 2.0, max.height * 2.0)
    }
}

impl Body for Leaf {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        cx.constraints().min
    }
}

/// Which of `MeasureCx`'s text verbs a [`Text`] measures with.
#[derive(Debug, Clone, Copy)]
enum Verb {
    /// `text`.
    Text,
    /// `text_within` that bound.
    Within(f32),
    /// `text_args`, formatting the text.
    Args,
    /// `numeric`, of [`NUMBER`] (the text is not read).
    Numeric,
}

/// The number a [`Verb::Numeric`] measures: a dozen digits, wider than 60
/// points in the test styles and narrower than 400.
const NUMBER: crate::numeric::Num = crate::numeric::Num::int(123_456_789_012);

/// A label: `text` in `style`, measured with `verb`, its size
/// constrained, as kui-widgets' label measures.
struct Text {
    text: &'static str,
    style: StyleId,
    verb: Verb,
}

impl Body for Text {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let size = match self.verb {
            Verb::Text => cx.text(self.text, self.style),
            Verb::Within(bound) => cx.text_within(self.text, self.style, bound),
            Verb::Args => cx.text_args(format_args!("{}", self.text), self.style),
            Verb::Numeric => cx.numeric(NUMBER, self.style),
        };
        cx.constraints().constrain(size.size)
    }
}

const DELTA: DeltaCapacity = DeltaCapacity {
    arena_bytes: 16 << 10,
    segments: 16,
    runs: 16,
    edits: 16,
    ids: 16,
};

/// The styles the text tests measure in.
struct Styles {
    visible: StyleId,
    ellipsis: StyleId,
    wrapping: StyleId,
}

/// A window with a text engine, laid out in `width` by `height` device
/// pixels at `scale`.
struct Window {
    phases: Phases,
    delta: FrameDelta,
    styles: Styles,
}

impl Window {
    fn new(width: u32, height: u32, scale: f32) -> Self {
        let mut declared = DeclaredStyles::new();
        let line = TextStyle::default().font_size(14.0).single_line();
        let styles = Styles {
            visible: declared.declare(&line.overflow(TextOverflow::Visible)),
            ellipsis: declared.declare(&line),
            wrapping: declared.declare(&TextStyle::default().font_size(14.0)),
        };
        let fonts = Arc::new(kui_text::testing::plex_sans());
        let config = Config {
            nodes: 32,
            ..Config::default()
        }
        .with_text(TextConfig::new(fonts, declared));
        let mut phases = Phases::new(config, || {}, ());
        phases.set_viewport(width, height, scale);
        Self {
            phases,
            delta: FrameDelta::with_capacity(DELTA),
            styles,
        }
    }

    fn mount<B: Body>(&mut self, parent: Option<NodeId>, body: B) -> NodeId {
        let parent = parent.unwrap_or_else(|| self.phases.root());
        self.phases
            .lease()
            .mount(
                Some(parent),
                At::End,
                MountSpec::new(NodeKind::new(1)),
                body,
            )
            .expect("a mount")
    }

    /// One frame; the overflows it counted.
    fn frame(&mut self) -> u64 {
        let before = self.phases.visits();
        self.phases.frame(false, &mut self.delta);
        self.delta.reset();
        self.phases.visits().since(before).overflows()
    }

    /// The window's logical size: what a [`Parent`] under the root fills.
    fn size(&self) -> Size {
        self.phases.viewport()
    }
}

/// A child that fits counts nothing at any scale: flush with each side, as
/// large as its parent, and at the far edge of a parent of an odd number
/// of pixels, where a fractional scale rounds both.
#[test]
fn a_child_inside_its_parent_counts_nothing_at_any_scale() {
    for scale in [1.0_f32, 1.25, 1.5, 1.75] {
        for (width, height) in [(400_u32, 300_u32), (401, 299), (157, 113)] {
            let mut window = Window::new(width, height, scale);
            let size = window.size();
            let half = Size::new(
                crate::layout::snap(size.width / 2.0, scale),
                crate::layout::snap(size.height / 2.0, scale),
            );
            let far = [size.width - half.width, size.height - half.height];
            let parent = window.mount(None, Parent::new(half, &[[0.0, 0.0], far, far]));
            for _ in 0..3 {
                window.mount(Some(parent), Leaf);
            }
            let whole = window.mount(None, Parent::new(size, &[[0.0, 0.0]]));
            window.mount(Some(whole), Leaf);
            assert_eq!(window.frame(), 0, "{width}x{height} px at {scale}");
            assert_eq!(window.phases.last_overflow(), None);
        }
    }
}

/// A child past each side counts once, named by its parent; a Place that
/// does not run again counts nothing more.
#[test]
fn a_child_past_each_side_counts_once_each() {
    let mut window = Window::new(200, 100, 1.0);
    let leaf = Size::new(20.0, 10.0);
    let parent = window.mount(
        None,
        Parent::new(
            leaf,
            &[
                [-1.0, 0.0],
                [0.0, -1.0],
                [181.0, 0.0],
                [0.0, 91.0],
                [180.0, 90.0],
            ],
        ),
    );
    for _ in 0..5 {
        window.mount(Some(parent), Leaf);
    }
    assert_eq!(
        window.frame(),
        4,
        "left, top, right and bottom; the fifth fits"
    );
    assert_eq!(
        window.phases.last_overflow(),
        Some(Overflow {
            node: parent,
            site: OverflowSite::Place,
        })
    );
    assert_eq!(window.frame(), 0, "no Place ran");
    window.phases.set_viewport(300, 100, 1.0);
    assert_eq!(window.frame(), 3, "wider: only the right one fits now");
}

/// Offsets are rounded to the device grid first: at 2, an offset 0.2 points
/// past the edge is 0.4 pixels, rounds back and fits; 0.3 points is 0.6
/// pixels, rounds to a whole one and counts.
#[test]
fn a_box_counts_in_whole_device_pixels() {
    let mut window = Window::new(200, 100, 2.0);
    let leaf = Size::new(20.0, 10.0);
    let fits = window.mount(None, Parent::new(leaf, &[[80.2, 0.0]]));
    window.mount(Some(fits), Leaf);
    assert_eq!(window.frame(), 0);
    let past = window.mount(None, Parent::new(leaf, &[[80.3, 0.0]]));
    window.mount(Some(past), Leaf);
    assert_eq!(window.frame(), 1);
    assert_eq!(window.phases.last_overflow().map(|o| o.node), Some(past));
}

/// A body that asks for more than its box is clamped to it, and that is
/// not an overflow: only what a Place puts outside counts (a container
/// that returns its natural size has its children counted there).
#[test]
fn a_body_that_asks_for_more_than_its_box_is_not_counted() {
    let mut window = Window::new(200, 100, 1.0);
    let parent = window.mount(None, Parent::new(Size::new(40.0, 20.0), &[[0.0, 0.0]]));
    let greedy = window.mount(Some(parent), Greedy);
    assert_eq!(window.frame(), 0);
    assert_eq!(
        window.phases.rect(greedy).map(|r| [r[2], r[3]]),
        Some([40.0, 20.0])
    );
}

/// A child with no area never counts, wherever it is placed.
#[test]
fn a_child_with_no_area_never_counts() {
    let mut window = Window::new(200, 100, 1.0);
    for size in [Size::ZERO, Size::new(0.0, 10.0), Size::new(20.0, 0.0)] {
        let parent = window.mount(None, Parent::new(size, &[[500.0, -40.0]]));
        window.mount(Some(parent), Leaf);
    }
    assert_eq!(window.frame(), 0);
}

/// A parent that says it scrolls its children counts none of them,
/// whether it says so before or after it places them; one that does not
/// counts the child larger than it.
#[test]
fn a_scrolling_parent_counts_nothing_whatever_the_order() {
    for (scrolls, counted) in [
        (Scrolls::Never, 1),
        (Scrolls::BeforePlacing, 0),
        (Scrolls::AfterPlacing, 0),
    ] {
        let mut window = Window::new(200, 100, 1.0);
        let parent = window.mount(
            None,
            Parent {
                scrolls,
                ..Parent::new(Size::new(200.0, 900.0), &[[0.0, -300.0]])
            },
        );
        window.mount(Some(parent), Leaf);
        assert_eq!(window.frame(), counted, "{scrolls:?}");
    }
}

/// A `Visible` line wider than its box counts once, named by its node; the
/// same line in the default ellipsis is cut to fit and counts nothing.
#[test]
fn a_visible_line_wider_than_its_box_counts_and_an_ellipsis_does_not() {
    const LINE: &str = "a single line far wider than its box";
    let mut window = Window::new(400, 100, 1.0);
    let parent = window.mount(None, Parent::new(Size::new(60.0, 30.0), &[[0.0, 0.0]]));
    let style = window.styles.ellipsis;
    window.mount(
        Some(parent),
        Text {
            text: LINE,
            style,
            verb: Verb::Text,
        },
    );
    assert_eq!(window.frame(), 0, "an ellipsis fits by design");

    let mut window = Window::new(400, 100, 1.0);
    let parent = window.mount(None, Parent::new(Size::new(60.0, 30.0), &[[0.0, 0.0]]));
    let style = window.styles.visible;
    let text = window.mount(
        Some(parent),
        Text {
            text: LINE,
            style,
            verb: Verb::Text,
        },
    );
    assert_eq!(window.frame(), 1, "the line keeps its width");
    assert_eq!(
        window.phases.last_overflow(),
        Some(Overflow {
            node: text,
            site: OverflowSite::Text,
        })
    );
}

/// Each text verb counts a `Visible` line wider than its box, and none
/// counts it in a box wide enough: `text` and `text_within` share one site,
/// `text_args` and `numeric` have their own.
#[test]
fn each_text_verb_counts_a_line_wider_than_its_box() {
    const LINE: &str = "a single line far wider than its box";
    for verb in [Verb::Text, Verb::Within(400.0), Verb::Args, Verb::Numeric] {
        for (width, counted) in [(60.0, 1), (400.0, 0)] {
            let mut window = Window::new(600, 100, 1.0);
            let parent = window.mount(None, Parent::new(Size::new(width, 30.0), &[[0.0, 0.0]]));
            let style = window.styles.visible;
            let text = window.mount(
                Some(parent),
                Text {
                    text: if width < 100.0 { LINE } else { "fits" },
                    style,
                    verb,
                },
            );
            assert_eq!(window.frame(), counted, "{verb:?} in {width}");
            if counted > 0 {
                assert_eq!(
                    window.phases.last_overflow(),
                    Some(Overflow {
                        node: text,
                        site: OverflowSite::Text,
                    }),
                    "{verb:?}"
                );
            }
        }
    }
}

/// Wrapping text taller than its box counts; the same text in a box tall
/// enough does not.
#[test]
fn a_paragraph_taller_than_its_box_counts() {
    const PARAGRAPH: &str = "words that wrap onto several lines in a narrow box";
    for (height, counted) in [(20.0, 1), (400.0, 0)] {
        let mut window = Window::new(400, 600, 1.0);
        let parent = window.mount(None, Parent::new(Size::new(80.0, height), &[[0.0, 0.0]]));
        let style = window.styles.wrapping;
        window.mount(
            Some(parent),
            Text {
                text: PARAGRAPH,
                style,
                verb: Verb::Text,
            },
        );
        assert_eq!(window.frame(), counted, "a box {height} tall");
    }
}

/// A node squeezed to no pixels on either side counts nothing, as Place
/// does not count a child with no area; a zero bound inside a node that
/// has area counts, since the text has no room in a box that has some.
#[test]
fn a_node_squeezed_to_nothing_counts_nothing_but_a_zero_bound_does() {
    let mut window = Window::new(400, 100, 1.0);
    let style = window.styles.visible;
    for size in [Size::new(0.0, 30.0), Size::new(80.0, 0.0)] {
        let parent = window.mount(None, Parent::new(size, &[[0.0, 0.0]]));
        window.mount(
            Some(parent),
            Text {
                text: "text",
                style,
                verb: Verb::Text,
            },
        );
    }
    assert_eq!(window.frame(), 0);
    let parent = window.mount(None, Parent::new(Size::new(80.0, 30.0), &[[0.0, 0.0]]));
    window.mount(
        Some(parent),
        Text {
            text: "text",
            style,
            verb: Verb::Within(0.0),
        },
    );
    assert_eq!(window.frame(), 1);
}

/// A dry query under a box too narrow is a question, not layout: only the
/// commit counts, and it fits.
#[test]
fn a_dry_query_counts_nothing() {
    let mut window = Window::new(400, 100, 1.0);
    let parent = window.mount(
        None,
        Parent {
            query: Some(10.0),
            ..Parent::passing(&[[0.0, 0.0]])
        },
    );
    let style = window.styles.visible;
    window.mount(
        Some(parent),
        Text {
            text: "a line that fits the window",
            style,
            verb: Verb::Text,
        },
    );
    assert_eq!(window.frame(), 0);
}
