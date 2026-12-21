//! A text field and a number field take any text style of one line, the
//! ones an app declares for its labels too: a field scrolls its line, so
//! it draws its text whole whatever the style does with a line too long
//! for its box (an ellipsis by default). A placeholder is a label's text
//! and keeps the style's cut. A style of more than one line is refused.

use std::sync::{Arc, OnceLock};

use kui_core::layout::{Align, Size, SizedBox};
use kui_core::node::NodeId;
use kui_core::numeric::Fixed;
use kui_core::phase::{Body, Config, Lease, Phases, StateId, TextConfig};
use kui_records::{DeltaCapacity, FrameDelta, GlyphRec};
use kui_text::{DeclaredStyles, FontLibrary, StyleId, TextOverflow, TextShaping, TextStyle};
use kui_widgets::feel::Part;
use kui_widgets::{
    Component, FieldState, NumField, NumFieldBody, NumFieldState, TextField, TextFieldBody, Theme,
    Ui,
};

const THEME: Theme = kui_widgets::probe::THEME;

const CAP: DeltaCapacity = DeltaCapacity {
    arena_bytes: 256 << 10,
    segments: 64,
    runs: 256,
    edits: 64,
    ids: 128,
};

/// A text (with no letters its face joins into one glyph) and an amount,
/// each wider than the 60-point box it is drawn in.
const LONG: &str = "a long row of words that does not go in";
const AMOUNT: Fixed = Fixed::new(123_456_789_012_345, 2);

fn library() -> Arc<FontLibrary> {
    static LIB: OnceLock<Arc<FontLibrary>> = OnceLock::new();
    Arc::clone(LIB.get_or_init(|| Arc::new(kui_text::testing::plex_sans())))
}

/// What one field of the window shows.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Shows {
    Text(StateId<FieldState>),
    /// An empty field's placeholder, [`LONG`].
    Placeholder(StateId<FieldState>),
    Amount(StateId<NumFieldState>),
}

/// How wide the field is: in a box that gives it no choice, or by its own
/// measure in a parent that offers up to so many points.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Room {
    Fixed(f32),
    UpTo(f32),
}

#[derive(PartialEq)]
struct Screen {
    shows: Shows,
    style: StyleId,
    room: Room,
    align: Align,
}

impl Component for Screen {
    fn view(&self, ui: &mut Ui<'_>) {
        let (style, align) = (self.style, self.align);
        let room = match self.room {
            Room::Fixed(width) => SizedBox::fixed(Size::new(width, 30.0)),
            Room::UpTo(width) => SizedBox {
                min: Size::ZERO,
                max: Size::new(width, 30.0),
            },
        };
        ui.sized(room).show(|ui| match self.shows {
            Shows::Text(field) => {
                ui.add(TextField::new(field, style).align(align));
            }
            Shows::Placeholder(field) => {
                let field = TextField::new(field, style).align(align);
                // Narrower than the parent offers.
                ui.add(field.placeholder(LONG).width(100.0));
            }
            Shows::Amount(field) => {
                ui.add(NumField::new(field, style).fixed_chars(20));
            }
        });
    }
}

/// The one node of the window whose body is a `B`.
fn node_of<B: Body>(phases: &Phases) -> NodeId {
    let mut stack = vec![phases.root()];
    while let Some(node) = stack.pop() {
        if phases.body::<B>(node).is_some() {
            return node;
        }
        stack.extend(phases.nodes().children(node).expect("mounted").iter());
    }
    panic!("no such field");
}

/// Where a field is mounted, and at what scale.
#[derive(Debug, Clone, Copy)]
struct Place {
    room: Room,
    align: Align,
    scale: f32,
}

/// The 60-point box, at 2x.
const TIGHT: Place = Place {
    room: Room::Fixed(60.0),
    align: Align::Min,
    scale: 2.0,
};

/// Mount what `shows` makes, in `style`: the glyphs the field draws, and
/// its box.
fn drawn<B: Body>(
    style: &TextStyle,
    place: Place,
    shows: impl FnOnce(&mut Lease<'_>) -> Shows,
) -> (Vec<GlyphRec>, [f32; 4]) {
    let mut declared = DeclaredStyles::new();
    let style = declared.declare(style);
    let cfg = Config::default().with_text(TextConfig::new(library(), declared));
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(800, 160, place.scale);
    let (themes, shows) = {
        let mut lease = unrooted.lease();
        (THEME.install(&mut lease), shows(&mut lease))
    };
    let mut phases = unrooted.root(themes.root(Screen {
        shows,
        style,
        room: place.room,
        align: place.align,
    }));
    let mut delta = FrameDelta::with_capacity(CAP);
    let _ = phases.frame(true, &mut delta);
    let node = node_of::<B>(&phases);
    delta.reset();
    phases.replay(&mut delta);
    let glyphs = delta
        .segments()
        .iter()
        .filter(|segment| segment.id.index() == node.index())
        .flat_map(|segment| delta.runs_of(segment))
        .filter_map(|run| delta.run_records::<GlyphRec>(run))
        .flatten()
        .copied()
        .collect();
    (glyphs, phases.rect(node).expect("laid out"))
}

fn text(style: &TextStyle, place: Place) -> (Vec<GlyphRec>, [f32; 4]) {
    drawn::<TextFieldBody<StateId<FieldState>>>(style, place, |lease| {
        Shows::Text(lease.insert_state(|cx| FieldState::with_text(cx, LONG)))
    })
}

fn placeholder(style: &TextStyle, place: Place) -> (Vec<GlyphRec>, [f32; 4]) {
    drawn::<TextFieldBody<StateId<FieldState>>>(style, place, |lease| {
        Shows::Placeholder(lease.insert_state(FieldState::new))
    })
}

fn amount(style: &TextStyle, place: Place) -> (Vec<GlyphRec>, [f32; 4]) {
    drawn::<NumFieldBody<StateId<NumFieldState>>>(style, place, |lease| {
        Shows::Amount(lease.insert_state(|cx| NumFieldState::new(cx, AMOUNT)))
    })
}

/// The styles an app declares for its labels: one line, cut with an
/// ellipsis, as `single_line` says and as `max_lines(1)` leaves it.
fn label_styles() -> [TextStyle; 2] {
    let style = TextStyle::default().font_size(14.0);
    [style.single_line(), style.max_lines(1)]
}

/// The same line, never cut.
fn whole(style: TextStyle) -> TextStyle {
    style.max_lines(1).overflow(TextOverflow::Visible)
}

/// A text field in a label's style draws its text whole, in the places the
/// style that never cuts draws it, at each scale.
#[test]
fn a_text_field_draws_a_labels_style_whole() {
    for scale in [1.0, 1.5, 2.0] {
        let place = Place { scale, ..TIGHT };
        let (all, size) = text(&whole(label_styles()[0]), place);
        assert_eq!(all.len(), LONG.len(), "a glyph for every letter and space");
        for style in label_styles() {
            assert_eq!(
                text(&style, place),
                (all.clone(), size),
                "{scale}x {style:?}"
            );
        }
    }
}

/// A number field in a label's style draws its amount whole, before its
/// style's numeric table lands and in a style that has none; and it
/// measures itself as one in a style that never cuts, where its parent
/// offers more room than its 20 digits take.
#[test]
fn a_number_field_draws_a_labels_style_whole() {
    let loose = Place {
        room: Room::UpTo(300.0),
        ..TIGHT
    };
    for shaping in [TextShaping::Numeric, TextShaping::default()] {
        for place in [TIGHT, loose] {
            let (all, size) = amount(&whole(label_styles()[0]).shaping(shaping), place);
            assert!(all.len() >= 16, "every digit: {}", all.len());
            assert!(size[2] < 300.0, "{size:?}");
            for style in label_styles() {
                let style = style.shaping(shaping);
                assert_eq!(
                    amount(&style, place),
                    (all.clone(), size),
                    "{place:?} {style:?}"
                );
            }
        }
    }
}

/// A placeholder too long for the field keeps the style's cut, at the
/// field's own row, so its ellipsis shows: it is a label's text, which
/// nothing scrolls. In a parent wider than the field, and from either end.
#[test]
fn a_long_placeholder_shows_its_ellipsis() {
    for (room, align) in [
        (Room::Fixed(60.0), Align::Min),
        (Room::UpTo(300.0), Align::Min),
        (Room::UpTo(300.0), Align::Max),
    ] {
        let place = Place {
            room,
            align,
            ..TIGHT
        };
        let (all, [_, _, width, _]) = placeholder(&whole(label_styles()[0]), place);
        assert_eq!(all.len(), LONG.len());
        for style in label_styles() {
            let (cut, _) = placeholder(&style, place);
            assert!(!cut.is_empty() && cut.len() < all.len(), "{place:?}");
            // The row starts and ends one inset in from the field's edges.
            let inset = kui_widgets::probe::FEEL.layout(Part::SUNKEN).insets;
            for glyph in &cut {
                let x = glyph.origin[0];
                assert!(
                    x >= inset.left - 1.0 && x < width - inset.right,
                    "{place:?} {style:?}: a glyph at {x} of {width}"
                );
            }
        }
    }
}

/// A style that may wrap is no field's: the field is one line.
#[test]
#[should_panic(expected = "TextField takes a text style of one line")]
fn a_text_field_refuses_a_wrapping_style() {
    let _ = text(&TextStyle::default().font_size(14.0), TIGHT);
}

#[test]
#[should_panic(expected = "NumField takes a text style of one line")]
fn a_number_field_refuses_a_wrapping_style() {
    let _ = amount(&TextStyle::default().font_size(14.0), TIGHT);
}
