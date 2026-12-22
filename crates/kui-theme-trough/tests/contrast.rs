//! The form controls can be seen: a fill stands out from its groove, a
//! switch's knob from what it stands on, a radio button's dot from its
//! face, and a scroll bar's thumb from its track once the pointer is on it,
//! by 3 to 1 at least (WCAG 2.2, success criterion 1.4.11), in every
//! feel, scheme and palette the two themes ship. Computed from the shipped
//! recipes and colours, so a later colour cannot hide a bar: a meter over
//! its limit once filled at 1.0 to 1 and looked empty.
//!
//! Two solid colours count: a part's face, and the edge line around it.
//! Sheens and shadows are left out, as they fade.

use kui_theme_rubber::{DARK_TITANIUM, PERSIMMON as RUBBER_PERSIMMON, RUBBER};
use kui_theme_trough::{
    CERAMIC_FIELD, CLOUD, CYAN, GLACIER, MACHINED_DARK, PERSIMMON, PLUM, TROUGH,
};
use kui_widgets::feel::{Fill, Layer, Recipe, State};
use kui_widgets::theme::{ACCENT_TOKENS, CHROME_TOKENS, Srgb};
use kui_widgets::{Feel, Finish, Palette, Part, Scheme, Token};

/// What a working control's parts keep between them.
const LEAST: f32 = 3.0;
/// What is left of it on a control that is off limits: fainter, and still
/// on or off at a glance.
const LEAST_OFF: f32 = 2.0;
/// The states of a control that works, and of one that is off limits.
const WORKS: [State; 4] = [State::Idle, State::Hover, State::Pressed, State::Selected];
const OFF: [State; 3] = [State::Disabled, State::Blocked, State::Refused];

/// The WCAG contrast of two solid colours.
fn ratio(a: Srgb, b: Srgb) -> f32 {
    let luminance = |c: Srgb| {
        let [r, g, b] = c.rgb.map(|channel| {
            let v = f32::from(channel) / 255.0;
            if v <= 0.040_45 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        });
        0.2126 * r + 0.7152 * g + 0.0722 * b
    };
    let (x, y) = (luminance(a), luminance(b));
    (x.max(y) + 0.05) / (x.min(y) + 0.05)
}

/// One look a window can have.
struct Shown {
    name: String,
    feel: &'static Feel,
    scheme: Scheme,
    accent: [Srgb; ACCENT_TOKENS],
}

/// Every feel in every scheme with every palette.
fn every_look() -> Vec<Shown> {
    let feels: [(&str, &'static Feel); 2] = [("Soft Rubber", &RUBBER), ("Trough", &TROUGH)];
    let schemes = [DARK_TITANIUM, CERAMIC_FIELD, MACHINED_DARK];
    let palettes: [Palette; 6] = [RUBBER_PERSIMMON, PERSIMMON, GLACIER, PLUM, CLOUD, CYAN];
    let mut all = Vec::new();
    for (feel_name, feel) in feels {
        for scheme in schemes {
            for palette in &palettes {
                all.push(Shown {
                    name: format!("{feel_name}, {}, {}", scheme.name, palette.name),
                    feel,
                    scheme,
                    accent: palette.block(&scheme),
                });
            }
        }
    }
    assert_eq!(all.len(), 2 * 3 * 6);
    all
}

impl Shown {
    fn value(&self, token: Token) -> Srgb {
        self.scheme
            .value(token)
            .unwrap_or_else(|| self.accent[token as usize - CHROME_TOKENS])
    }

    /// The colours of `recipe`'s face in `state`, from end to end.
    fn face(&self, recipe: &Recipe, state: State) -> Vec<Srgb> {
        let mut faces = Vec::new();
        for layer in recipe.look(state).layers {
            match *layer {
                Layer::Face(Fill::Flat(token)) => faces.push(self.value(token)),
                Layer::Face(Fill::Gradient { from, to, .. }) => {
                    let (from, to) = (self.value(from), self.value(to));
                    faces.extend((0..=10_u8).map(|i| to.mix(f32::from(i) / 10.0, from)));
                }
                _ => {}
            }
        }
        assert!(!faces.is_empty(), "{}: a part with a face", self.name);
        faces
    }

    /// How far `part` stands out from `ground`: at each of the ground's
    /// colours, the better of its whole face and its edge line; of those,
    /// the least.
    fn stands_out(&self, part: (&Recipe, State), ground: (&Recipe, State)) -> f32 {
        let face = self.face(part.0, part.1);
        let border = part.0.look(part.1).border;
        let edge = (part.0.border_w >= 1.0 && border != Token::Clear)
            .then(|| self.value(border))
            .filter(|edge| edge.alpha >= 1.0);
        let least = |colours: &[Srgb], under: Srgb| {
            let ratios = colours.iter().map(|&colour| ratio(colour, under));
            ratios.fold(f32::INFINITY, f32::min)
        };
        let grounds = self.face(ground.0, ground.1);
        let best = grounds
            .iter()
            .map(|&under| least(&face, under).max(edge.map_or(0.0, |edge| ratio(edge, under))));
        best.fold(f32::INFINITY, f32::min)
    }
}

/// A progress bar and a switch that is on: the fill in every tone.
#[test]
fn a_fill_stands_out_from_its_groove_in_every_tone() {
    for shown in every_look() {
        let groove = shown.feel.recipe(Part::TRACK, Finish::Neutral);
        for finish in Finish::ALL {
            let fill = shown.feel.recipe(Part::FILL, finish);
            let works = shown.stands_out((fill, State::Idle), (groove, State::Idle));
            assert!(works >= LEAST, "{}, {finish:?}: {works:.2}", shown.name);
            for state in OFF {
                let off = shown.stands_out((fill, state), (groove, state));
                assert!(
                    off >= LEAST_OFF,
                    "{}, {finish:?}, {state:?}: {off:.2}",
                    shown.name
                );
            }
        }
    }
}

/// A switch's knob, on the groove when it is off and on the fill when it is
/// on: where it stands says which.
#[test]
fn a_knob_stands_out_from_the_groove_and_from_the_fill() {
    for shown in every_look() {
        let knob = shown.feel.recipe(Part::THUMB, Finish::Neutral);
        let under = [
            ("off", shown.feel.recipe(Part::TRACK, Finish::Neutral)),
            ("on", shown.feel.recipe(Part::FILL, Finish::Primary)),
        ];
        for (name, ground) in under {
            for state in WORKS {
                let works = shown.stands_out((knob, state), (ground, State::Idle));
                assert!(
                    works >= LEAST,
                    "{}, {name}, {state:?}: {works:.2}",
                    shown.name
                );
            }
            for state in OFF {
                let off = shown.stands_out((knob, state), (ground, state));
                assert!(
                    off >= LEAST_OFF,
                    "{}, {name}, {state:?}: {off:.2}",
                    shown.name
                );
            }
        }
    }
}

/// The chosen radio button's dot, in its look's ink, from the middle of the
/// face, where it stands.
#[test]
fn a_radio_buttons_dot_stands_out_from_its_face() {
    for shown in every_look() {
        let circle = shown.feel.recipe(Part::RADIO, Finish::Primary);
        for state in WORKS.into_iter().chain(OFF) {
            let face = shown.face(circle, state);
            let dot = shown.value(circle.look(state).ink);
            let ratio = ratio(dot, face[face.len() / 2]);
            assert!(ratio >= LEAST, "{}, {state:?}: {ratio:.2}", shown.name);
        }
    }
}

/// A scroll bar that the pointer is over, or holds: the thumb from its
/// track. (At rest it is quieter: nobody reaches for it.)
#[test]
fn a_thumb_stands_out_from_its_track_under_the_pointer() {
    for shown in every_look() {
        let looks = shown.feel.bar_looks();
        for (name, look) in [("over", looks.hover), ("held", looks.pressed)] {
            let ratio = ratio(shown.value(look.thumb), shown.value(look.track));
            assert!(ratio >= LEAST, "{}, {name}: {ratio:.2}", shown.name);
        }
    }
}
