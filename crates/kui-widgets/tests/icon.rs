//! The icon widget: its size in layout, the weight its size in device
//! pixels takes, the ink of its theme, and what draws it again: its own
//! cell, or a feel with other icons.

use std::sync::{Arc, OnceLock};
use std::time::Instant;

use kui_core::cells::Local;
use kui_core::layout::{Size, SizedBox};
use kui_core::phase::{BUILD, Config, MEASURE, PAINT, PLACE, PROPS, Phases, StateId, TextConfig};
use kui_records::{FrameDelta, GlyphKeyBits, GlyphRec, Paint, Paint32};
use kui_text::testing::{PLEX_SANS, PLEX_SANS_FAMILY, TEST_ICONS};
use kui_text::{DeclaredStyles, FontLibrary, GlyphKey, SystemFonts};
use kui_types::catalog::CatalogId;
use kui_types::icon::{IconId, IconSet, IconWeight, IconWeights};
use kui_widgets::probe::{FEEL, PALETTE, SCHEME};
use kui_widgets::{
    Component, Feel, GLYPHS, Glyph, GlyphRoles, Icon, IconSize, Spacer, Theme, Themes, Token, Ui,
};

/// The test icons in the regular and the bold weight, and no fill.
static MARKS: IconSet = IconSet {
    id: CatalogId::ICONS,
    name: "marks",
    faces: [TEST_ICONS.faces[0], TEST_ICONS.faces[0], None],
    codes: TEST_ICONS.codes,
    licence: TEST_ICONS.licence,
};

const fn mark(index: u16) -> IconId {
    IconId {
        set: CatalogId::ICONS,
        index,
    }
}

/// Each glyph's icon: the close mark's is `close`, every other's the first.
const fn roles(close: u16) -> [(Glyph, IconId); GLYPHS] {
    let mut icons = [(Glyph::Disclosure, mark(0)); GLYPHS];
    let mut at = 0;
    while at < GLYPHS {
        let glyph = Glyph::ALL[at];
        let index = if at == Glyph::Close as usize {
            close
        } else {
            0
        };
        icons[at] = (glyph, mark(index));
        at += 1;
    }
    icons
}

const WEIGHTS: IconWeights = IconWeights {
    regular: IconWeight::Regular,
    small: IconWeight::Bold,
};

static ONE: GlyphRoles = GlyphRoles::new(&[&MARKS], WEIGHTS, &roles(1));
static OTHER: GlyphRoles = GlyphRoles::new(&[&MARKS], WEIGHTS, &roles(2));
static WITH_ONE: Feel = FEEL.derive("one").with_glyphs(&ONE);
static WITH_OTHER: Feel = FEEL.derive("other").with_glyphs(&OTHER);

fn fonts() -> Arc<FontLibrary> {
    static LIB: OnceLock<Arc<FontLibrary>> = OnceLock::new();
    Arc::clone(LIB.get_or_init(|| library(&MARKS)))
}

/// The test icons in the bold weight alone, as a theme that names only
/// Bold links Phosphor.
static BOLD_ONLY: IconSet = IconSet {
    id: CatalogId::ICONS,
    name: "bold only",
    faces: [None, TEST_ICONS.faces[0], None],
    codes: TEST_ICONS.codes,
    licence: TEST_ICONS.licence,
};

fn bold_only() -> Arc<FontLibrary> {
    static LIB: OnceLock<Arc<FontLibrary>> = OnceLock::new();
    Arc::clone(LIB.get_or_init(|| library(&BOLD_ONLY)))
}

fn library(set: &'static IconSet) -> Arc<FontLibrary> {
    let builder = FontLibrary::builder()
        .system_fonts(SystemFonts::None)
        .font_data(PLEX_SANS)
        .default_family(PLEX_SANS_FAMILY);
    Arc::new(builder.icon_sets(&[set]).build())
}

kui_core::state! {
    struct Page {
        status: Local<IconId>,
    }
}

/// What the page shows.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Show {
    /// The close mark, then a spacer.
    Role,
    /// The close mark, then the page's own icon.
    Bound,
    /// The first icon at this size, in a box of this side.
    Boxed(IconSize, f32),
    /// The first icon at this size, as layout gives it.
    Sized(IconSize),
    /// The first icon in this weight.
    Weight(IconWeight),
    /// The close mark, the first icon in the regular weight, and the first
    /// icon in the feel's.
    Mixed,
}

#[derive(PartialEq)]
struct View {
    st: StateId<Page>,
    show: Show,
}

impl Component for View {
    fn view(&self, ui: &mut Ui<'_>) {
        let first = Icon::new(mark(0)).ink(Token::Accent);
        ui.column().show(|ui| match self.show {
            Show::Role => {
                ui.add(Icon::new(Glyph::Close));
                ui.add(Spacer::new());
            }
            Show::Bound => {
                ui.add(Icon::new(Glyph::Close));
                ui.add(Icon::new(Page::status(self.st)));
            }
            Show::Boxed(size, edge) => {
                let room = SizedBox::fixed(Size::new(edge, edge));
                ui.sized(room).show(|ui| {
                    ui.add(first.size(size));
                });
            }
            Show::Sized(size) => {
                ui.add(first.size(size));
            }
            Show::Weight(weight) => {
                ui.add(first.weight(weight));
            }
            Show::Mixed => {
                ui.add(Icon::new(Glyph::Close));
                ui.add(first.clone().weight(IconWeight::Regular));
                ui.add(first);
            }
        });
    }
}

struct Window {
    phases: Phases,
    themes: Themes,
    st: StateId<Page>,
    delta: FrameDelta,
    /// Every glyph slot assigned so far, with its key.
    keys: Vec<(u32, GlyphKeyBits)>,
}

impl Window {
    fn new(feel: &'static Feel, show: Show, scale: f32) -> Self {
        Self::with_fonts(feel, show, scale, fonts())
    }

    fn with_fonts(feel: &'static Feel, show: Show, scale: f32, fonts: Arc<FontLibrary>) -> Self {
        let text = TextConfig::new(fonts, DeclaredStyles::new());
        let config = Config::default().with_text(text);
        let mut unrooted = Phases::unrooted(config, || {}, |_| {});
        unrooted.set_viewport((200.0 * scale) as u32, (200.0 * scale) as u32, scale);
        let mut lease = unrooted.lease();
        let themes = Theme::new(SCHEME, PALETTE, feel).install(&mut lease);
        let st = lease.insert_state(|cx| Page {
            status: cx.local(mark(0)),
        });
        let mut window = Self {
            phases: unrooted.root(themes.root(View { st, show })),
            themes,
            st,
            delta: FrameDelta::new(),
            keys: Vec::new(),
        };
        let _ = window.frame();
        window
    }

    /// One frame's visits of Build, Measure, Place, Paint and Props.
    fn frame(&mut self) -> [u64; 5] {
        let before = self.phases.visits();
        self.delta.reset();
        self.phases
            .frame_sampled(false, Instant::now(), &mut self.delta);
        let assigned = self.delta.slot_assignments().iter();
        self.keys
            .extend(assigned.map(|assign| (assign.slot.index(), assign.key)));
        let made = self.phases.visits().since(before);
        [BUILD, MEASURE, PLACE, PAINT, PROPS].map(|lane| made.lane(lane))
    }

    /// The icons the last frame wrote: the key and the ink of each.
    fn icons(&self) -> Vec<(GlyphKey, Paint32)> {
        let key = |glyph: &GlyphRec| {
            let mut held = self.keys.iter().rev();
            let (_, bits) = held
                .find(|(slot, _)| *slot == glyph.slot.index())
                .expect("an assigned slot");
            GlyphKey::from_bits(bits.words()).expect("a glyph key")
        };
        (self.delta.segments().iter())
            .flat_map(|segment| self.delta.runs_of(segment))
            .filter_map(|run| self.delta.run_records::<GlyphRec>(run))
            .flatten()
            .map(|glyph| (key(glyph), glyph.color()))
            .collect()
    }

    /// The one icon the last frame wrote.
    fn icon(&self) -> GlyphKey {
        let [(key, _)] = self.icons()[..] else {
            panic!("one icon, not {:?}", self.icons());
        };
        key
    }
}

/// The key of `id` in `weight` with an em of `em` device pixels.
fn key(id: IconId, weight: IconWeight, em: u16) -> GlyphKey {
    fonts().icon(id, weight, em).expect("held").key
}

/// An icon takes the square of its size; in a smaller box it is drawn at
/// the largest size that fits, in a larger one at its own, and under 12
/// points not at all.
#[test]
fn it_is_drawn_at_the_largest_size_that_fits() {
    let regular = |em| key(mark(0), IconWeight::Regular, em);
    for size in IconSize::ALL {
        let window = Window::new(&WITH_ONE, Show::Sized(size), 2.0);
        assert_eq!(window.icon(), regular(2 * size.points() as u16), "{size:?}");
    }
    for (size, edge, em) in [
        (IconSize::S32, 15.0, 24),
        (IconSize::S32, 16.0, 32),
        (IconSize::S32, 23.0, 40),
        (IconSize::S32, 40.0, 64),
        (IconSize::S16, 40.0, 32),
    ] {
        let window = Window::new(&WITH_ONE, Show::Boxed(size, edge), 2.0);
        assert_eq!(window.icon(), regular(em), "{size:?} in {edge}");
    }
    let window = Window::new(&WITH_ONE, Show::Boxed(IconSize::S12, 11.0), 2.0);
    assert_eq!(window.icons(), []);
    // Its box is whole device pixels, a hair under its size at most
    // scales: it still fits.
    for scale in [1.1, 1.2, 1.25, 1.75] {
        for size in IconSize::ALL {
            let em = (size.points() * scale).round() as u16;
            let window = Window::new(&WITH_ONE, Show::Sized(size), scale);
            let want = key(mark(0), WEIGHTS.at(em), em);
            assert_eq!(window.icon(), want, "{size:?} at {scale}x");
        }
    }
}

/// The small weight is for a small em in device pixels: 12 points at 1x,
/// and not at 2x. A weight given is kept at every size, and one the set
/// lacks is drawn in the regular weight.
#[test]
fn its_weight_follows_its_size_in_device_pixels() {
    let at = |show, scale| Window::new(&WITH_ONE, show, scale).icon();
    let (small, body) = (Show::Sized(IconSize::S12), Show::Sized(IconSize::S16));
    let (regular, bold) = (IconWeight::Regular, IconWeight::Bold);
    assert_eq!(at(small, 1.0), key(mark(0), bold, 12));
    assert_eq!(at(small, 2.0), key(mark(0), regular, 24));
    assert_eq!(at(body, 1.0), key(mark(0), regular, 16));
    assert_eq!(at(Show::Weight(bold), 2.0), key(mark(0), bold, 32));
    assert_eq!(
        at(Show::Weight(IconWeight::Fill), 2.0),
        key(mark(0), regular, 32)
    );
}

/// Its ink is the token's palette slot, so a switch of scheme runs no
/// widget.
#[test]
fn a_scheme_switch_runs_nothing() {
    let mut window = Window::new(&WITH_ONE, Show::Sized(IconSize::S16), 2.0);
    let ink = window.themes.look().paint(Token::Accent);
    assert!(matches!(ink, Paint::Palette { .. }));
    assert_eq!(
        window.icons(),
        [(key(mark(0), IconWeight::Regular, 32), ink.word())]
    );
    let themes = window.themes;
    let mut scheme = SCHEME;
    scheme.name = "another";
    let mut lease = window.phases.lease();
    let other = themes.add_scheme(&mut lease, scheme);
    assert!(themes.set_scheme(&mut lease, other));
    assert_eq!(window.frame(), [0; 5]);
}

/// A feel with other icons draws the icons again and nothing else, and a
/// feel with the same ones nothing.
#[test]
fn a_feel_brings_its_icons() {
    let mut window = Window::new(&WITH_ONE, Show::Role, 2.0);
    assert_eq!(window.icon(), key(mark(1), IconWeight::Regular, 32));
    let themes = window.themes;
    let mut hold = |feel| {
        let mut lease = window.phases.lease();
        let id = themes.add_feel(&mut lease, feel);
        assert!(themes.set_feel(&mut lease, id));
        (window.frame(), window.icons())
    };
    let (visits, icons) = hold(&WITH_OTHER);
    assert_eq!(visits, [0, 0, 0, 1, 0]);
    assert_eq!(icons[0].0, key(mark(2), IconWeight::Regular, 32));
    // Another feel with the same icons draws nothing again.
    static SAME: Feel = FEEL.derive("same").with_glyphs(&OTHER);
    let (visits, _) = hold(&SAME);
    assert_eq!(visits, [0; 5]);
    // A feel with none draws no mark.
    let (visits, icons) = hold(&FEEL);
    assert_eq!((visits, icons), ([0, 0, 0, 1, 0], vec![]));
}

/// A feel switch draws again the icons the feel picks, by role or by
/// weight, and not an icon with its own weight.
#[test]
fn a_feel_switch_draws_only_the_icons_it_picks() {
    let mut window = Window::new(&WITH_ONE, Show::Mixed, 2.0);
    assert_eq!(window.icons().len(), 3);
    let themes = window.themes;
    let mut lease = window.phases.lease();
    let id = themes.add_feel(&mut lease, &WITH_OTHER);
    assert!(themes.set_feel(&mut lease, id));
    assert_eq!(window.frame(), [0, 0, 0, 2, 0]);
}

/// A role whose set the fonts were not built with is found before a window
/// opens, as it would draw nothing; a set that lacks the feel's weight but
/// has another is drawn in that one, so nothing is missing.
#[test]
fn its_roles_are_checked_against_the_fonts() {
    assert_eq!(ONE.missing_in(&fonts()), None);
    static BOLD_ROLES: GlyphRoles = GlyphRoles::new(&[&BOLD_ONLY], WEIGHTS, &roles(1));
    assert_eq!(
        BOLD_ROLES.missing_in(&bold_only()),
        None,
        "the regular weight, drawn in Bold"
    );
    let no_icons = FontLibrary::builder()
        .system_fonts(SystemFonts::None)
        .font_data(PLEX_SANS)
        .default_family(PLEX_SANS_FAMILY)
        .build();
    assert_eq!(
        ONE.missing_in(&no_icons),
        Some((Glyph::ALL[0], IconWeight::Regular)),
        "a set the fonts do not hold"
    );
}

/// A weight the icon's set lacks is drawn in the nearest it has: Regular,
/// then Bold, then Fill. Under a theme that links Bold alone, an icon
/// asked for in Regular or Fill is drawn in Bold.
#[test]
fn a_weight_the_set_lacks_is_drawn_in_the_nearest_it_has() {
    let at = |weight| Window::with_fonts(&WITH_ONE, Show::Weight(weight), 2.0, bold_only()).icon();
    let in_bold = bold_only()
        .icon(mark(0), IconWeight::Bold, 32)
        .expect("held")
        .key;
    for weight in [IconWeight::Regular, IconWeight::Bold, IconWeight::Fill] {
        assert_eq!(at(weight), in_bold, "{weight:?}");
    }
}

/// Where the set lacks Regular, Bold comes before Fill: an icon asked for
/// in Regular is drawn in Bold though the set has Fill too.
#[test]
fn bold_comes_before_fill() {
    static BOLD_AND_FILL: IconSet = IconSet {
        id: CatalogId::ICONS,
        name: "bold and fill",
        faces: [None, TEST_ICONS.faces[0], TEST_ICONS.faces[0]],
        codes: TEST_ICONS.codes,
        licence: TEST_ICONS.licence,
    };
    let fonts = library(&BOLD_AND_FILL);
    let key = |weight| fonts.icon(mark(0), weight, 32).expect("held").key;
    let (bold, fill) = (key(IconWeight::Bold), key(IconWeight::Fill));
    assert_ne!(bold, fill, "the two weights' keys are told apart");
    let regular = Show::Weight(IconWeight::Regular);
    assert_eq!(
        Window::with_fonts(&WITH_ONE, regular, 2.0, fonts).icon(),
        bold
    );
}

/// A fallback changes the look with no error, so it is logged at debug
/// level: once for each icon and weight asked for, however often it is
/// drawn. (A release build caps the level at warn, so says nothing.) The
/// once-only list is the process's, so this is the one test here that
/// draws a fallback with debug logging on; the others log nothing and
/// leave the list as it was.
///
/// The other tests draw fallbacks on their own threads meanwhile, with no
/// subscriber, and tracing keeps one interest for each callsite in the
/// process: the test holds every line's interest first ([`hold_interest`]),
/// so another test's thread cannot set the fallback's level check to never
/// for this one. Another thread then asks its own default, which has no
/// subscriber, and stays out of the once-only list: under the hold every
/// line's interest is `sometimes`, whatever the counter's
/// `register_callsite` says.
#[cfg(debug_assertions)]
#[test]
fn a_fallback_is_logged_once_for_each_icon_and_weight() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tracing::span::{Attributes, Id, Record};
    use tracing::subscriber::Interest;
    use tracing::{Event, Level, Metadata, Subscriber};

    static FALLBACKS: AtomicUsize = AtomicUsize::new(0);
    /// Counts the icon module's debug lines, on this thread alone: every
    /// call asks it, so another test's thread, with no subscriber, logs
    /// nothing.
    struct Count;
    impl Subscriber for Count {
        fn register_callsite(&self, _: &'static Metadata<'static>) -> Interest {
            Interest::sometimes()
        }
        fn enabled(&self, metadata: &Metadata<'_>) -> bool {
            *metadata.level() <= Level::DEBUG
        }
        fn new_span(&self, _: &Attributes<'_>) -> Id {
            Id::from_u64(1)
        }
        fn record(&self, _: &Id, _: &Record<'_>) {}
        fn record_follows_from(&self, _: &Id, _: &Id) {}
        fn event(&self, event: &Event<'_>) {
            if event.metadata().target().starts_with("kui_widgets::icon") {
                FALLBACKS.fetch_add(1, Ordering::Relaxed);
            }
        }
        fn enter(&self, _: &Id) {}
        fn exit(&self, _: &Id) {}
    }
    hold_interest();
    tracing::subscriber::with_default(Count, || {
        let draw = |weight| {
            let _ = Window::with_fonts(&WITH_ONE, Show::Weight(weight), 2.0, bold_only());
        };
        draw(IconWeight::Bold);
        assert_eq!(
            FALLBACKS.load(Ordering::Relaxed),
            0,
            "Bold is the set's own"
        );
        draw(IconWeight::Regular);
        draw(IconWeight::Regular);
        assert_eq!(FALLBACKS.load(Ordering::Relaxed), 1, "Regular, once");
        draw(IconWeight::Fill);
        draw(IconWeight::Regular);
        assert_eq!(FALLBACKS.load(Ordering::Relaxed), 2, "Fill, once more");
    });
}

/// kui-host's `testing::hold_interest`, copied, as kui-widgets may not
/// depend on kui-host (kui-core's dependency gate).
///
/// Two subscribers that take nothing and raise no level, registered for
/// good, so that tracing never has just one dispatcher. With one,
/// tracing-core 0.1.36 (its `has_just_one`, `Rebuilder::JustOne`) takes a
/// line's interest from the default of the first thread that reaches it,
/// for every thread: another test's thread, with no subscriber, would set
/// a line a capture here wants to never. kui-host's copy carries the whole
/// reason.
#[cfg(debug_assertions)]
fn hold_interest() {
    use std::sync::OnceLock;
    use tracing::level_filters::LevelFilter;
    use tracing::span::{Attributes, Id, Record};
    use tracing::subscriber::Interest;
    use tracing::{Dispatch, Event, Metadata, Subscriber};

    /// Takes nothing and raises no level.
    struct Deaf;
    impl Subscriber for Deaf {
        fn register_callsite(&self, _: &'static Metadata<'static>) -> Interest {
            Interest::never()
        }
        fn max_level_hint(&self) -> Option<LevelFilter> {
            Some(LevelFilter::OFF)
        }
        fn enabled(&self, _: &Metadata<'_>) -> bool {
            false
        }
        fn new_span(&self, _: &Attributes<'_>) -> Id {
            Id::from_u64(1)
        }
        fn record(&self, _: &Id, _: &Record<'_>) {}
        fn record_follows_from(&self, _: &Id, _: &Id) {}
        fn event(&self, _: &Event<'_>) {}
        fn enter(&self, _: &Id) {}
        fn exit(&self, _: &Id) {}
    }
    static HELD: OnceLock<[Dispatch; 2]> = OnceLock::new();
    HELD.get_or_init(|| [Dispatch::new(Deaf), Dispatch::new(Deaf)]);
}

/// A change of its cell draws the one icon again.
#[test]
fn its_cell_draws_it_alone_again() {
    let mut window = Window::new(&WITH_ONE, Show::Bound, 2.0);
    assert_eq!(window.icons().len(), 2);
    let st = window.st;
    window
        .phases
        .lease()
        .update(st, |page, marks| page.status.set(marks, mark(2)));
    assert_eq!(window.frame(), [0, 0, 0, 1, 0]);
    assert_eq!(window.icon(), key(mark(2), IconWeight::Regular, 32));
}

/// A theme's text config names its icons for the prewarm, so the first
/// frame that draws one waits for no raster: at 12 and 16 points, in the
/// weight each takes at the window's scale.
#[test]
fn the_theme_prewarms_its_icons() {
    let theme = Theme::new(SCHEME, PALETTE, &WITH_ONE);
    for (scale, small) in [(1.0, IconWeight::Bold), (2.0, IconWeight::Regular)] {
        let config = Config::default().with_text(theme.text_config(fonts(), &[]));
        let mut phases = Phases::new(config, || {}, ());
        let mut keys = Vec::new();
        phases.prewarm_glyphs(scale, &mut keys);
        let em = |points: f32| (points * scale) as u16;
        let want = [0, 1].map(|index| {
            [
                key(mark(index), small, em(12.0)),
                key(mark(index), IconWeight::Regular, em(16.0)),
            ]
        });
        assert_eq!(keys, want.as_flattened(), "{scale}x");
    }
}
