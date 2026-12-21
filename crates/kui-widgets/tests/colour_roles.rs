//! Catalog colours, headless: where the window keeps them (the extension
//! block after the ambient accent block, the fixed blocks after it), what
//! a scheme or palette switch writes there, how a colour resolves (a
//! scheme's value, a root's token, a mix in linear light), how a body
//! reads it (no edge, no visit on a switch) and what a look with no
//! extension draws.
//!
//! Each test's dots record the paint they drew in this thread's list (each
//! test runs on its own thread, and the phases run their lanes there).

use std::cell::RefCell;

use kui_core::layout::{EdgeInsets, Size, SizedBox};
use kui_core::node::{CatalogId, MountSpec, NodeId, NodeKind, RecordReserve, SegmentSpec};
use kui_core::phase::{Body, Config, Lease, PAINT, PaintCx, Phases, Rd, lane};
use kui_core::visits::Visits;
use kui_records::{DeltaCapacity, FrameDelta, KindId, Paint, PaletteEntry};
use kui_widgets::ab::CHART_SHAPE;
use kui_widgets::catalog::Catalog;
use kui_widgets::theme::{ACCENT_TOKENS, CHROME_TOKENS, CatalogColours, ColourSpec, Ref, Srgb};
use kui_widgets::{
    AccentBlock, ChromeBlock, Colour, Component, Look, Palette, Scheme, Theme, Themes, Token, Ui,
    Widget, WidgetProps,
};

const THEME: Theme = kui_widgets::probe::THEME;

/// The window's extension block's first slot: right after the ambient
/// accent block (slot 0, 97 chrome tokens, 17 accent tokens).
const EXT: u16 = 1 + CHROME_TOKENS as u16 + ACCENT_TOKENS as u16;

/// CHART_SHAPE's soft series' percent.
const P: u8 = 24;

/// The chart shape's colours by role.
const SERIES0: Colour = CHART_SHAPE.colour(0);
const SERIES3: Colour = CHART_SHAPE.colour(3);
const SOFT0: Colour = CHART_SHAPE.colour(8);
const SOFT1: Colour = CHART_SHAPE.colour(9);
const PLOT_BG: Colour = CHART_SHAPE.colour(20);

/// A slate scheme, darker than the probe's.
const SLATE: Scheme = kui_widgets::probe::SCHEME
    .derive("slate")
    .with(Token::Bg, Srgb::hex(0x20_24_2a))
    .with(Token::Warning, Srgb::hex(0xd0_a0_30));
/// The probe's palette with a teal accent.
const TEAL: Palette = kui_widgets::probe::PALETTE
    .derive("teal")
    .with(Token::Accent, Srgb::hex(0x00_99_88))
    .with(Token::AccentLo, Srgb::hex(0x00_66_5a));

/// A catalog of chrome roots only: a palette switch leaves it.
static CHROME_ONLY_COLOURS: [ColourSpec; 3] = [
    ColourSpec::token("ink", Token::Text),
    ColourSpec::token("grid", Token::ChartGrid),
    ColourSpec::mixed("soft", Ref::Local(0), 40, Ref::Token(Token::Bg)),
];
static CHROME_ONLY: Catalog =
    Catalog::new(CatalogId::app(40), "chrome only", &[], &[]).with_colours(&CHROME_ONLY_COLOURS);

/// CHROME_ONLY's twin: another static under the same id, with the same
/// colours.
static CHROME_TWIN: Catalog =
    Catalog::new(CatalogId::app(40), "chrome twin", &[], &[]).with_colours(&CHROME_ONLY_COLOURS);
static NO_VALUES: [Option<Srgb>; 3] = [None; 3];

/// Two translucent roots: one whose token is solved over `Bg` (a chrome
/// token), one over the Primary dome's face (an accent token).
static RIMS_COLOURS: [ColourSpec; 2] = [
    ColourSpec::token("grid", Token::ChartGrid),
    ColourSpec::token("rim", Token::PrimaryRim),
];
static RIMS: Catalog =
    Catalog::new(CatalogId::app(41), "rims", &[], &[]).with_colours(&RIMS_COLOURS);
static RIM_VALUES: [Option<Srgb>; 2] = [
    Some(Srgb::rgba(200, 210, 220, 0.25)),
    Some(Srgb::rgba(10, 200, 120, 0.4)),
];
static RIMS_GIVEN: CatalogColours = CatalogColours::new(&RIMS, &RIM_VALUES);
const RIMS_SCHEME: Scheme = SLATE.derive("rims").with_catalog(&RIMS_GIVEN);

/// A chrome root and a mix of it over an accent token: the mix alone
/// reaches the palette.
static TINT_COLOURS: [ColourSpec; 2] = [
    ColourSpec::token("ink", Token::Text),
    ColourSpec::mixed("tint", Ref::Local(0), 30, Ref::Token(Token::Accent)),
];
static TINT: Catalog =
    Catalog::new(CatalogId::app(42), "tint", &[], &[]).with_colours(&TINT_COLOURS);

/// Mixes that reach the accent the ways the others do not: over a local
/// root that is an accent token, and of an accent token itself.
static OVER_COLOURS: [ColourSpec; 4] = [
    ColourSpec::token("key", Token::Accent),
    ColourSpec::token("ink", Token::Text),
    ColourSpec::mixed("ink over key", Ref::Local(1), 40, Ref::Local(0)),
    ColourSpec::mixed(
        "key over ground",
        Ref::Token(Token::Accent),
        40,
        Ref::Token(Token::Bg),
    ),
];
static OVER: Catalog =
    Catalog::new(CatalogId::app(43), "over", &[], &[]).with_colours(&OVER_COLOURS);

/// The probe's scheme with values for two chart colours: series 3 and
/// the first soft series.
static GIVEN: [Option<Srgb>; 21] = {
    let mut values = [None; 21];
    values[3] = Some(Srgb::hex(0x12_34_56));
    values[8] = Some(Srgb::hex(0xab_cd_ef));
    values
};
static GIVEN_VALUES: CatalogColours = CatalogColours::new(&CHART_SHAPE, &GIVEN);
const GIVEN_SCHEME: Scheme = kui_widgets::probe::SCHEME
    .derive("given")
    .with_catalog(&GIVEN_VALUES);

/// A dot painting one colour (at alpha `at` more, when set); `index` is
/// its place on the board, so the paints read back in board order.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Dot {
    colour: Colour,
    at: Option<u8>,
    index: usize,
}

impl Dot {
    const fn of(colour: Colour) -> Self {
        Self {
            colour,
            at: None,
            index: 0,
        }
    }

    const fn dim(colour: Colour, alpha: u8) -> Self {
        Self {
            at: Some(alpha),
            ..Self::of(colour)
        }
    }
}

thread_local! {
    /// The paints this thread's dots drew, each with its dot's index.
    static PAINTED: RefCell<Vec<(usize, Paint)>> = const { RefCell::new(Vec::new()) };
}

/// The paints drawn since the last call, in board order (the painter's
/// order is its own).
fn painted() -> Vec<Paint> {
    let mut painted = PAINTED.with_borrow_mut(std::mem::take);
    painted.sort_by_key(|&(index, _)| index);
    painted.into_iter().map(|(_, paint)| paint).collect()
}

struct DotBody;

impl Body for DotBody {
    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let dot = rd.widget::<Dot>();
        let paint = match dot.at {
            None => dot.look.colour(rd, dot.colour),
            Some(alpha) => dot
                .look
                .colours(rd, dot.colour.catalog())
                .paint_at(dot.colour, alpha),
        };
        PAINTED.with_borrow_mut(|list| list.push((dot.index, paint)));
        let size = cx.size();
        cx.fill_rect([0.0, 0.0, size.width, size.height], paint);
    }
}

impl Widget for Dot {
    type Body = DotBody;

    fn spec(&self) -> MountSpec {
        MountSpec {
            reserve: RecordReserve::NONE.records(KindId::Quad, 1),
            ..MountSpec::new(NodeKind::of(CatalogId::TEST, 237)).segment(SegmentSpec {
                overlay: false,
                root: false,
            })
        }
    }

    fn make() -> DotBody {
        DotBody
    }
}

/// The dots in a column, under `look` when set.
#[derive(PartialEq)]
struct Board {
    dots: Vec<Dot>,
    look: Option<Look>,
}

impl Component for Board {
    fn view(&self, ui: &mut Ui<'_>) {
        let fixed = SizedBox::fixed(Size::new(20.0, 20.0));
        let dots = |ui: &mut Ui<'_>| {
            for (i, &dot) in self.dots.iter().enumerate() {
                ui.sized(fixed).key(i as u64).show(|ui| {
                    ui.add(Dot { index: i, ..dot });
                });
            }
        };
        ui.padding(EdgeInsets::all(4.0)).show(|ui| {
            ui.column().show(|ui| match self.look {
                Some(look) => ui.look(look, dots),
                None => dots(ui),
            });
        });
    }
}

const DELTA: DeltaCapacity = DeltaCapacity {
    arena_bytes: 64 << 10,
    segments: 64,
    runs: 256,
    edits: 64,
    ids: 64,
};

/// A window of dots under `theme`, with `catalogs` registered.
struct Win {
    phases: Phases,
    delta: FrameDelta,
    themes: Themes,
    /// The first frame's palette writes: the install's.
    first: Vec<(u32, Vec<PaletteEntry>)>,
}

impl Win {
    /// The window, with `setup` run on its lease after the install (it
    /// gives the look the dots are drawn under, if any), its first frame
    /// run.
    fn new(
        catalogs: &[&'static Catalog],
        dots: &[Dot],
        setup: impl FnOnce(&mut Lease<'_>, Themes) -> Option<Look>,
    ) -> Self {
        let config = Config {
            nodes: 128,
            rows: 64,
            ..Config::default()
        };
        let mut unrooted = Phases::unrooted(config, || {}, |_| {});
        unrooted.set_viewport(64, 64 + 20 * dots.len() as u32, 1.0);
        let (themes, look) = {
            let mut lease = unrooted.lease();
            let themes = THEME.install_with(&mut lease, catalogs);
            let look = setup(&mut lease, themes);
            (themes, look)
        };
        let board = Board {
            dots: dots.to_vec(),
            look,
        };
        let phases = unrooted.root(themes.root(board));
        let mut win = Self {
            phases,
            delta: FrameDelta::with_capacity(DELTA),
            themes,
            first: Vec::new(),
        };
        win.first = win.frame().1;
        win
    }

    /// One frame: its visits and the palette writes it published, each as
    /// its first slot and entries.
    fn frame(&mut self) -> (Visits, Vec<(u32, Vec<PaletteEntry>)>) {
        let before = self.phases.visits();
        self.phases.frame(false, &mut self.delta);
        let writes = self
            .delta
            .palette_writes()
            .iter()
            .map(|write| (write.first, self.delta.palette_entries(write).to_vec()))
            .collect();
        self.delta.reset();
        (self.phases.visits().since(before), writes)
    }

    fn lease(&mut self) -> Lease<'_> {
        self.phases.lease()
    }

    /// The dots' nodes, in tree order.
    fn dots(&self) -> Vec<NodeId> {
        let nodes = self.phases.nodes();
        let mut out = Vec::new();
        let mut stack = vec![self.phases.root()];
        while let Some(node) = stack.pop() {
            if self.phases.body::<DotBody>(node).is_some() {
                out.push(node);
            }
            let children: Vec<NodeId> = nodes.children(node).expect("mounted").iter().collect();
            stack.extend(children.into_iter().rev());
        }
        out
    }
}

/// The palette's entries under `scheme` and `palette`: chrome, then
/// accent.
fn ambient(
    scheme: &Scheme,
    palette: &Palette,
) -> ([PaletteEntry; CHROME_TOKENS], [PaletteEntry; ACCENT_TOKENS]) {
    (scheme.entries(), palette.entries(scheme))
}

/// `token`'s entry in the ambient blocks.
fn token_entry(
    (chrome, accent): &([PaletteEntry; CHROME_TOKENS], [PaletteEntry; ACCENT_TOKENS]),
    token: Token,
) -> PaletteEntry {
    if token.is_accent() {
        accent[token as usize - CHROME_TOKENS]
    } else {
        chrome[token as usize]
    }
}

/// What the GPU draws for opaque `of` at palette alpha `alpha` over opaque
/// `with`: `of`'s premultiplied entry times `alpha / 255`, blended over.
fn alpha_fill(of: PaletteEntry, alpha: u8, with: PaletteEntry) -> [f32; 3] {
    let a = f32::from(alpha) / 255.0;
    std::array::from_fn(|i| of.rgba[i] * a + with.rgba[i] * (1.0 - a))
}

/// `len` entries of `write` from slot `from`.
fn slots(write: &(u32, Vec<PaletteEntry>), from: u16, len: usize) -> &[PaletteEntry] {
    let at = usize::from(from) - write.0 as usize;
    &write.1[at..at + len]
}

/// The one write a frame published.
fn only(writes: &[(u32, Vec<PaletteEntry>)]) -> &(u32, Vec<PaletteEntry>) {
    assert_eq!(writes.len(), 1, "the painter publishes one range a frame");
    &writes[0]
}

/// The chart shape's extension entries a window computes under `scheme`
/// and `palette` with no values of its own: roots copy their tokens'
/// entries; mixes blend their roots in linear light.
fn chart_fallbacks(scheme: &Scheme, palette: &Palette) -> Vec<PaletteEntry> {
    let blocks = ambient(scheme, palette);
    let roots = [
        Token::Accent,
        Token::Warning,
        Token::ChartMean,
        Token::AccentLo,
        Token::Success,
        Token::Danger,
        Token::SuccessLo,
        Token::DangerLo,
    ];
    let bg = token_entry(&blocks, Token::Bg);
    let mut out: Vec<PaletteEntry> = roots.iter().map(|&t| token_entry(&blocks, t)).collect();
    for &t in &roots {
        let [r, g, b] = alpha_fill(token_entry(&blocks, t), SOFT0.alpha(), bg);
        out.push(PaletteEntry {
            rgba: [r, g, b, 1.0],
        });
    }
    for t in [Token::Danger, Token::Success, Token::Warning, Token::Muted] {
        out.push(token_entry(&blocks, t));
    }
    out.push(bg);
    out
}

fn assert_close(got: &[PaletteEntry], want: &[PaletteEntry], what: &str) {
    assert_eq!(got.len(), want.len(), "{what}: length");
    for (i, (g, w)) in got.iter().zip(want).enumerate() {
        for c in 0..4 {
            assert!(
                (g.rgba[c] - w.rgba[c]).abs() <= 1e-6,
                "{what}: entry {i} channel {c}: {:?} against {:?}",
                g.rgba,
                w.rgba
            );
        }
    }
}

/// The install writes the extension right after the ambient accent block,
/// one range from slot 1: chrome, accent, then the chart's 21 colours, each
/// resolved under the installed scheme and palette.
#[test]
fn install_writes_the_extension_after_the_accent_block() {
    let mut w = Win::new(&[&CHART_SHAPE], &[], |_, _| None);
    let write = only(&w.first);
    assert_eq!(
        (write.0, write.1.len()),
        (
            u32::from(ChromeBlock::AMBIENT.base()),
            CHROME_TOKENS + ACCENT_TOKENS + 21
        ),
        "chrome, accent, then the extension, in one range"
    );
    assert_close(
        slots(write, EXT, 21),
        &chart_fallbacks(&THEME.scheme(), &THEME.palette()),
        "installed",
    );
    let (_, writes) = w.frame();
    assert!(writes.is_empty(), "nothing more to publish");
}

/// With no catalog colours, the install writes what it wrote before:
/// chrome and accent, ending at slot 115.
#[test]
fn no_colours_no_extension() {
    let w = Win::new(&[], &[], |_, _| None);
    let write = only(&w.first);
    assert_eq!(
        (write.0, write.1.len()),
        (
            u32::from(ChromeBlock::AMBIENT.base()),
            CHROME_TOKENS + ACCENT_TOKENS
        )
    );
}

/// A scheme switch rewrites the extension: each colour follows its token
/// into the new scheme.
#[test]
fn catalog_colour_follows_scheme() {
    let mut w = Win::new(&[&CHART_SHAPE], &[], |_, _| None);
    let themes = w.themes;
    let slate = themes.add_scheme(&mut w.lease(), SLATE);
    assert!(themes.set_scheme(&mut w.lease(), slate));
    let (_, writes) = w.frame();
    let write = only(&writes);
    let want = chart_fallbacks(&SLATE, &THEME.palette());
    assert_close(slots(write, EXT, 21), &want, "slate");
    let warning = slots(write, EXT + 1, 1)[0];
    assert_eq!(
        warning,
        token_entry(&ambient(&SLATE, &THEME.palette()), Token::Warning),
        "series 1 is the slate's Warning"
    );
}

/// A palette switch rewrites the extension when a colour falls back to an
/// accent token: series 0 (Accent) and series 3 (AccentLo) take the teal.
#[test]
fn catalog_colour_follows_palette() {
    let mut w = Win::new(&[&CHART_SHAPE], &[], |_, _| None);
    let themes = w.themes;
    let teal = themes.add_palette(&mut w.lease(), TEAL);
    assert!(themes.set_palette(&mut w.lease(), teal));
    let (_, writes) = w.frame();
    let write = only(&writes);
    assert_eq!(
        (write.0, write.0 as usize + write.1.len()),
        (
            u32::from(AccentBlock::AMBIENT.base()),
            usize::from(EXT) + 21
        ),
        "the accent block, then the extension"
    );
    let blocks = ambient(&THEME.scheme(), &TEAL);
    assert_eq!(slots(write, EXT, 1)[0], token_entry(&blocks, Token::Accent));
    assert_eq!(
        slots(write, EXT + 3, 1)[0],
        token_entry(&blocks, Token::AccentLo)
    );
    assert_close(
        slots(write, EXT, 21),
        &chart_fallbacks(&THEME.scheme(), &TEAL),
        "teal",
    );
}

/// The soft series follow the palette too: their values are resolved on
/// every switch, never cached per scheme.
#[test]
fn soft_colour_follows_palette() {
    let mut w = Win::new(&[&CHART_SHAPE], &[], |_, _| None);
    let themes = w.themes;
    let (teal, slate) = {
        let mut lease = w.lease();
        (
            themes.add_palette(&mut lease, TEAL),
            themes.add_scheme(&mut lease, SLATE),
        )
    };
    // Visit the slate first, so a per-scheme cache would hold its soft
    // values under the probe's palette.
    assert!(themes.set_scheme(&mut w.lease(), slate));
    w.frame();
    assert!(themes.set_scheme(&mut w.lease(), kui_widgets::SchemeId::INSTALLED));
    w.frame();
    assert!(themes.set_palette(&mut w.lease(), teal));
    w.frame();
    assert!(themes.set_scheme(&mut w.lease(), slate));
    let (_, writes) = w.frame();
    let want = chart_fallbacks(&SLATE, &TEAL);
    let got = slots(only(&writes), EXT + 8, 1)[0];
    assert_close(&[got], &want[8..9], "soft 0 under slate and teal");
}

/// A catalog whose colours reach no accent token is left by a palette
/// switch: only the accent block is written.
#[test]
fn palette_flag_off_writes_no_extension() {
    let mut w = Win::new(&[&CHROME_ONLY], &[], |_, _| None);
    let themes = w.themes;
    let teal = themes.add_palette(&mut w.lease(), TEAL);
    assert!(themes.set_palette(&mut w.lease(), teal));
    let (_, writes) = w.frame();
    let write = only(&writes);
    assert_eq!(
        (write.0, write.1.len()),
        (u32::from(AccentBlock::AMBIENT.base()), ACCENT_TOKENS),
        "the accent block alone"
    );
}

/// A mix whose root is chrome but whose other operand is an accent token
/// follows a palette switch.
#[test]
fn mix_over_an_accent_token_follows_palette() {
    let mut w = Win::new(&[&TINT], &[], |_, _| None);
    let themes = w.themes;
    let teal = themes.add_palette(&mut w.lease(), TEAL);
    assert!(themes.set_palette(&mut w.lease(), teal));
    let (_, writes) = w.frame();
    let write = only(&writes);
    assert_eq!(
        (write.0, write.0 as usize + write.1.len()),
        (u32::from(AccentBlock::AMBIENT.base()), usize::from(EXT) + 2),
        "the accent block, then the extension"
    );
    let blocks = ambient(&THEME.scheme(), &TEAL);
    let [r, g, b] = alpha_fill(
        token_entry(&blocks, Token::Text),
        TINT.colour(1).alpha(),
        token_entry(&blocks, Token::Accent),
    );
    assert_close(
        slots(write, EXT + 1, 1),
        &[PaletteEntry {
            rgba: [r, g, b, 1.0],
        }],
        "the tint over the teal",
    );
}

/// A palette cross-fade starts one more header, the extension's, when a
/// colour follows the palette, and none when no colour does.
#[test]
fn palette_fade_fades_the_extension() {
    for (catalog, headers) in [(&CHART_SHAPE, 2), (&CHROME_ONLY, 1)] {
        let mut w = Win::new(&[catalog], &[], |_, _| None);
        let themes = w.themes;
        let teal = themes.add_palette(&mut w.lease(), TEAL);
        let before = w.phases.active_animations();
        assert!(themes.switch_palette_over(
            &mut w.lease(),
            teal,
            std::time::Duration::from_millis(180)
        ));
        assert_eq!(
            w.phases.active_animations() - before,
            headers,
            "{}: the accent block, and the extension when it follows",
            catalog.name()
        );
    }
}

/// A scheme's translucent value is solved over its token's backdrop, as
/// the scheme or palette solves the token: a chrome token's over `Bg`, an
/// accent token's over the Primary dome's face.
#[test]
fn translucent_value_solved_over_its_backdrop() {
    assert!(!Token::ChartGrid.is_opaque() && !Token::ChartGrid.is_accent());
    assert!(!Token::PrimaryRim.is_opaque() && Token::PrimaryRim.is_accent());
    let mut w = Win::new(&[&RIMS], &[], |_, _| None);
    let rims = w.themes.add_scheme(&mut w.lease(), RIMS_SCHEME);
    assert!(w.themes.set_scheme(&mut w.lease(), rims));
    let (_, writes) = w.frame();
    let ext = slots(only(&writes), EXT, 2);
    let [grid, rim] = RIM_VALUES.map(|value| value.expect("given"));
    let palette = THEME.palette();
    assert_eq!(
        ext[0],
        RIMS_SCHEME.with(Token::ChartGrid, grid).entries()[Token::ChartGrid as usize],
        "the grid over Bg"
    );
    assert_eq!(
        ext[1],
        palette.with(Token::PrimaryRim, rim).entries(&RIMS_SCHEME)
            [Token::PrimaryRim as usize - CHROME_TOKENS],
        "the rim over the dome's face"
    );
    let blocks = ambient(&RIMS_SCHEME, &palette);
    assert_ne!(ext[0], token_entry(&blocks, Token::ChartGrid), "a value");
    assert_ne!(ext[1], token_entry(&blocks, Token::PrimaryRim), "a value");
}

/// The extension holds the registered catalogs' colours in registration
/// order from slot 115; the first fixed block starts after it; a fade of a
/// scheme switch starts one more header, the extension's.
#[test]
fn extension_block_adjacent() {
    let mut w = Win::new(&[&CHROME_ONLY, &CHART_SHAPE], &[], |_, _| None);
    let themes = w.themes;
    let block = themes
        .fixed_chrome(&mut w.lease(), kui_widgets::SchemeId::INSTALLED)
        .expect("room");
    assert_eq!(block.base(), EXT + 3 + 21, "after the extension");
    let slate = themes.add_scheme(&mut w.lease(), SLATE);
    let (_, writes) = w.frame();
    let write = only(&writes);
    assert_eq!(u32::from(block.base()), write.0, "the fixed block's write");
    let before = w.phases.active_animations();
    assert!(themes.switch_scheme_over(
        &mut w.lease(),
        slate,
        std::time::Duration::from_millis(180)
    ));
    assert_eq!(
        w.phases.active_animations() - before,
        3,
        "chrome, accent and the extension (the fixed block holds its scheme)"
    );
}

/// The registered catalogs' colours lie in registration order: a second
/// catalog's after the first's.
#[test]
fn extension_holds_catalogs_in_order() {
    let mut w = Win::new(&[&CHROME_ONLY, &CHART_SHAPE], &[], |_, _| None);
    let slate = w.themes.add_scheme(&mut w.lease(), SLATE);
    assert!(w.themes.set_scheme(&mut w.lease(), slate));
    let (_, writes) = w.frame();
    let write = only(&writes);
    let blocks = ambient(&SLATE, &THEME.palette());
    assert_eq!(
        slots(write, EXT, 2),
        [
            token_entry(&blocks, Token::Text),
            token_entry(&blocks, Token::ChartGrid)
        ]
    );
    assert_close(
        slots(write, EXT + 3, 21),
        &chart_fallbacks(&SLATE, &THEME.palette()),
        "the chart after CHROME_ONLY",
    );
}

/// A soft series is its series at alpha `alpha8(P)` blended over the plot
/// background, in linear light, under two schemes: what the GPU draws for
/// an area fill of that series.
#[test]
fn soft_colour_equals_alpha_fill() {
    assert_eq!(SOFT0.alpha(), 61, "round(24 * 255 / 100)");
    assert_eq!(P, 24);
    let mut w = Win::new(&[&CHART_SHAPE], &[], |_, _| None);
    let slate = w.themes.add_scheme(&mut w.lease(), SLATE);
    for (scheme, id) in [
        (SLATE, slate),
        (THEME.scheme(), kui_widgets::SchemeId::INSTALLED),
    ] {
        assert!(w.themes.set_scheme(&mut w.lease(), id));
        let (_, writes) = w.frame();
        let write = only(&writes);
        let ext = slots(write, EXT, 21);
        for k in 0..8 {
            let [r, g, b] = alpha_fill(ext[k], SOFT0.alpha(), ext[20]);
            assert_close(
                &ext[8 + k..9 + k],
                &[PaletteEntry {
                    rgba: [r, g, b, 1.0],
                }],
                &format!("{} soft {k}", scheme.name),
            );
        }
        assert_ne!(ext[8], ext[0], "a mix, not its series");
    }
}

/// A scheme's value for a mix wins over the mix, and its value for a root
/// over the token.
#[test]
fn explicit_value_wins_over_mix() {
    let mut w = Win::new(&[&CHART_SHAPE], &[], |_, _| None);
    let given = w.themes.add_scheme(&mut w.lease(), GIVEN_SCHEME);
    assert!(w.themes.set_scheme(&mut w.lease(), given));
    let (_, writes) = w.frame();
    let ext = slots(only(&writes), EXT, 21);
    let linear = |rgb: u32| {
        let [r, g, b] =
            [(rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8].map(kui_types::srgb8_to_linear);
        PaletteEntry {
            rgba: [r, g, b, 1.0],
        }
    };
    assert_eq!(ext[3], linear(0x12_34_56), "series 3's value");
    assert_eq!(ext[8], linear(0xab_cd_ef), "soft 0's value");
    let want = chart_fallbacks(&GIVEN_SCHEME, &THEME.palette());
    assert_close(&ext[9..10], &want[9..10], "soft 1 still mixes");
    assert_close(&ext[0..3], &want[0..3], "the other roots take their tokens");
}

/// A root with no value takes its token's entry bit for bit, a
/// translucent token's included: the same slot value as `Look::paint`'s.
#[test]
fn root_fallback_equals_token_slot() {
    let mut w = Win::new(&[&CHROME_ONLY, &CHART_SHAPE], &[], |_, _| None);
    let slate = w.themes.add_scheme(&mut w.lease(), SLATE);
    assert!(w.themes.set_scheme(&mut w.lease(), slate));
    let (_, writes) = w.frame();
    let write = only(&writes);
    let chrome = slots(write, ChromeBlock::AMBIENT.base(), CHROME_TOKENS).to_vec();
    let grid = Token::ChartGrid;
    assert!(!grid.is_opaque());
    assert_eq!(slots(write, EXT + 1, 1)[0], chrome[grid as usize]);
    assert_eq!(slots(write, EXT, 1)[0], chrome[Token::Text as usize]);
    let accent = slots(write, AccentBlock::AMBIENT.base(), ACCENT_TOKENS).to_vec();
    assert_eq!(
        slots(write, EXT + 3, 1)[0],
        accent[Token::Accent as usize - CHROME_TOKENS]
    );
}

/// A mix may name a root declared after it: the chart's plot background
/// is its last colour, and the soft series still blend over it.
#[test]
fn mix_operand_order_free() {
    assert_eq!(CHART_SHAPE.colours()[20].name(), "plot_bg");
    let mut w = Win::new(&[&CHART_SHAPE], &[], |_, _| None);
    let slate = w.themes.add_scheme(&mut w.lease(), SLATE);
    assert!(w.themes.set_scheme(&mut w.lease(), slate));
    let (_, writes) = w.frame();
    let ext = slots(only(&writes), EXT, 21);
    let bg = token_entry(&ambient(&SLATE, &THEME.palette()), Token::Bg);
    assert_eq!(ext[20], bg);
    let [r, g, b] = alpha_fill(ext[1], SOFT1.alpha(), bg);
    assert_close(
        &ext[9..10],
        &[PaletteEntry {
            rgba: [r, g, b, 1.0],
        }],
        "soft 1 over the plot background",
    );
}

/// An ambient scope draws a colour from its extension slot; a scope that
/// fixes its accent draws a colour that reaches the accent, as these all
/// do, as its fallback: the token in its own blocks, at full alpha for
/// a root and at `alpha8(P)` for a mix; `paint_at` multiplies the alphas.
#[test]
fn falls_back_in_fixed_scope() {
    let dots = [
        Dot::of(SERIES0),
        Dot::of(SOFT0),
        Dot::dim(SOFT0, 128),
        Dot::dim(SERIES0, 128),
    ];
    drop(Win::new(&[&CHART_SHAPE], &dots, |_, _| None));
    let ambient_paints = painted();
    assert_eq!(
        ambient_paints,
        [
            Paint::slot(EXT),
            Paint::slot(EXT + 8),
            Paint::Palette {
                slot: EXT + 8,
                alpha: 128
            },
            Paint::Palette {
                slot: EXT,
                alpha: 128
            },
        ]
    );
    let mut fixed_look = None;
    let w = Win::new(&[&CHART_SHAPE], &dots, |lease, themes| {
        let slate = themes.add_scheme(lease, SLATE);
        let block = themes.fixed_accent(lease, None, Some(slate)).expect("room");
        let look = themes.look().with_accent(block);
        fixed_look = Some(look);
        Some(look)
    });
    drop(w);
    let look = fixed_look.expect("set");
    let accent = match look.paint(Token::Accent) {
        Paint::Palette { slot, .. } => slot,
        Paint::Literal(_) => unreachable!(),
    };
    assert_ne!(accent, AccentBlock::AMBIENT.base());
    // round(61 * 128 / 255) = 31: the dim keeps the mix's percent.
    assert_eq!(
        painted(),
        [
            Paint::slot(accent),
            Paint::Palette {
                slot: accent,
                alpha: 61
            },
            Paint::Palette {
                slot: accent,
                alpha: 31
            },
            Paint::Palette {
                slot: accent,
                alpha: 128
            },
        ]
    );
}

/// A scope that fixes only its accent block keeps the window's chrome, so
/// it draws a colour the palette does not reach (a chrome root, a mix of
/// chrome roots) from the window's extension slot; a colour that reaches an
/// accent token, by either operand, named or local, draws its fallback in
/// the scope's blocks.
/// A scope that fixes its chrome draws every colour's fallback.
#[test]
fn fixed_accent_scope_draws_chrome_colours_from_the_extension() {
    let ink = CHROME_ONLY.colour(0);
    let soft = CHROME_ONLY.colour(2);
    let tint_ink = TINT.colour(0);
    let tint = TINT.colour(1);
    let dots = [
        Dot::of(ink),
        Dot::of(soft),
        Dot::of(tint_ink),
        Dot::of(tint),
        Dot::dim(soft, 128),
        Dot::of(SOFT0),
        Dot::of(PLOT_BG),
        Dot::of(OVER.colour(2)),
        Dot::of(OVER.colour(3)),
    ];
    let catalogs: [&'static Catalog; 4] = [&CHROME_ONLY, &TINT, &CHART_SHAPE, &OVER];
    let mut fixed_look = None;
    drop(Win::new(&catalogs, &dots, |lease, themes| {
        let slate = themes.add_scheme(lease, SLATE);
        let block = themes.fixed_accent(lease, None, Some(slate)).expect("room");
        let look = themes.look().with_accent(block);
        fixed_look = Some(look);
        Some(look)
    }));
    let look = fixed_look.expect("set");
    let slot = |token| match look.paint(token) {
        Paint::Palette { slot, .. } => slot,
        Paint::Literal(_) => unreachable!(),
    };
    assert_ne!(slot(Token::Accent), AccentBlock::AMBIENT.base());
    // CHROME_ONLY's three colours, then TINT's two, then the chart's 21.
    assert_eq!(
        painted(),
        [
            Paint::slot(EXT),
            Paint::slot(EXT + 2),
            Paint::slot(EXT + 3),
            Paint::Palette {
                slot: slot(Token::Text),
                alpha: TINT.colour(1).alpha()
            },
            Paint::Palette {
                slot: EXT + 2,
                alpha: 128
            },
            Paint::Palette {
                slot: slot(Token::Accent),
                alpha: SOFT0.alpha()
            },
            Paint::slot(EXT + 5 + 20),
            Paint::Palette {
                slot: slot(Token::Text),
                alpha: OVER.colour(2).alpha()
            },
            Paint::Palette {
                slot: slot(Token::Accent),
                alpha: OVER.colour(3).alpha()
            },
        ]
    );
    let mut fixed_look = None;
    drop(Win::new(&catalogs, &dots, |lease, themes| {
        let slate = themes.add_scheme(lease, SLATE);
        let block = themes.fixed_chrome(lease, slate).expect("room");
        let look = themes.look().with_chrome(block);
        fixed_look = Some(look);
        Some(look)
    }));
    let look = fixed_look.expect("set");
    let slot = |token| match look.paint(token) {
        Paint::Palette { slot, .. } => slot,
        Paint::Literal(_) => unreachable!(),
    };
    assert_ne!(slot(Token::Text), ChromeBlock::AMBIENT.base());
    let soft_alpha = soft.alpha();
    assert_eq!(
        painted(),
        [
            Paint::slot(slot(Token::Text)),
            Paint::Palette {
                slot: slot(Token::Text),
                alpha: soft_alpha
            },
            Paint::slot(slot(Token::Text)),
            Paint::Palette {
                slot: slot(Token::Text),
                alpha: TINT.colour(1).alpha()
            },
            Paint::Palette {
                slot: slot(Token::Text),
                alpha: ((u32::from(soft_alpha) * 128 + 127) / 255) as u8
            },
            Paint::Palette {
                slot: slot(Token::Accent),
                alpha: SOFT0.alpha()
            },
            Paint::slot(slot(Token::Bg)),
            Paint::Palette {
                slot: slot(Token::Text),
                alpha: OVER.colour(2).alpha()
            },
            Paint::Palette {
                slot: slot(Token::Accent),
                alpha: OVER.colour(3).alpha()
            },
        ]
    );
}

/// The value a scheme gives a chrome colour shows in a scope that fixes its
/// accent, as in the rest of the window, and a palette switch that rewrites
/// the extension leaves it; the accent colour beside it draws its token in
/// the scope's block, whatever value the scheme gives it.
#[test]
fn a_schemes_own_chrome_value_shows_under_a_fixed_accent() {
    let dots = [Dot::of(RIMS.colour(0)), Dot::of(RIMS.colour(1))];
    let mut look = None;
    let mut w = Win::new(&[&RIMS], &dots, |lease, themes| {
        let rims = themes.add_scheme(lease, RIMS_SCHEME);
        assert!(themes.set_scheme(lease, rims));
        let block = themes.fixed_accent(lease, None, Some(rims)).expect("room");
        look = Some(themes.look().with_accent(block));
        look
    });
    let rim = look.expect("set").paint(Token::PrimaryRim);
    assert_ne!(rim, w.themes.look().paint(Token::PrimaryRim), "the control");
    assert_eq!(painted(), [Paint::slot(EXT), rim]);
    let grid = RIM_VALUES[0].expect("given");
    let given = RIMS_SCHEME.with(Token::ChartGrid, grid).entries()[Token::ChartGrid as usize];
    let themes = w.themes;
    let teal = themes.add_palette(&mut w.lease(), TEAL);
    let _ = w.frame();
    assert!(themes.set_palette(&mut w.lease(), teal));
    let (_, writes) = w.frame();
    let written = |write: &&(u32, Vec<PaletteEntry>)| {
        (write.0..write.0 + write.1.len() as u32).contains(&u32::from(EXT))
    };
    let ext = (writes.iter().find(written)).expect("the rim follows, so it is written");
    assert_eq!(slots(ext, EXT, 1)[0], given, "the scheme's value, kept");
}

/// A sealed look has no scope, so no extension: it draws the fallback in
/// its blocks with no state read.
#[test]
fn mixed_falls_back_to_alpha() {
    let look = Look::sealed(&kui_widgets::probe::FEEL);
    let dots = [Dot::of(SOFT0), Dot::of(SERIES3), Dot::of(PLOT_BG)];
    drop(Win::new(&[&CHART_SHAPE], &dots, |_, _| Some(look)));
    let slot = |token| match look.paint(token) {
        Paint::Palette { slot, .. } => slot,
        Paint::Literal(_) => unreachable!(),
    };
    assert_eq!(
        painted(),
        [
            Paint::Palette {
                slot: slot(Token::Accent),
                alpha: 61
            },
            Paint::slot(slot(Token::AccentLo)),
            Paint::slot(slot(Token::Bg)),
        ]
    );
}

/// `paint_at` multiplies its alpha into a fallback's own, rounded, so a
/// dimmed soft series keeps its percent; an extension slot holds the mix
/// already, so there the alpha is the dim alone.
#[test]
fn paint_at_multiplies() {
    let dots = [
        Dot::dim(SOFT0, 255),
        Dot::dim(SOFT0, 128),
        Dot::dim(SOFT0, 0),
        Dot::dim(SERIES0, 128),
    ];
    let look = Look::sealed(&kui_widgets::probe::FEEL);
    let accent = match look.paint(Token::Accent) {
        Paint::Palette { slot, .. } => slot,
        Paint::Literal(_) => unreachable!(),
    };
    drop(Win::new(&[&CHART_SHAPE], &dots, |_, _| Some(look)));
    let at = |alpha| Paint::Palette {
        slot: accent,
        alpha,
    };
    assert_eq!(painted(), [at(61), at(31), at(0), at(128)]);
    drop(Win::new(&[&CHART_SHAPE], &dots, |_, _| None));
    let ext = |slot, alpha| Paint::Palette { slot, alpha };
    assert_eq!(
        painted(),
        [
            ext(EXT + 8, 255),
            ext(EXT + 8, 128),
            ext(EXT + 8, 0),
            ext(EXT, 128)
        ]
    );
}

/// A scheme or palette switch repaints nothing: the dots' paints name
/// slots, so the next frame publishes the palette and visits no node.
#[test]
fn scheme_switch_zero_visits_with_colours() {
    let dots: Vec<Dot> = (0..21).map(|i| Dot::of(CHART_SHAPE.colour(i))).collect();
    let mut w = Win::new(&[&CHART_SHAPE], &dots, |_, _| None);
    let slots: Vec<Paint> = (0..21).map(|i| Paint::slot(EXT + i)).collect();
    assert_eq!(painted(), slots, "each dot paints its extension slot");
    let themes = w.themes;
    let (slate, teal) = {
        let mut lease = w.lease();
        (
            themes.add_scheme(&mut lease, SLATE),
            themes.add_palette(&mut lease, TEAL),
        )
    };
    assert!(themes.set_scheme(&mut w.lease(), slate));
    let (visits, writes) = w.frame();
    assert_eq!(visits, Visits::default(), "a scheme switch visits nothing");
    assert_eq!(writes.len(), 1);
    assert!(themes.set_palette(&mut w.lease(), teal));
    let (visits, _) = w.frame();
    assert_eq!(visits, Visits::default(), "a palette switch visits nothing");
    assert!(painted().is_empty(), "no dot repainted");
}

/// A colour read records no edge: a dot's Paint lane reads nothing.
#[test]
fn colour_read_records_no_edge() {
    let dots = [Dot::of(SERIES0), Dot::of(SOFT0), Dot::dim(PLOT_BG, 9)];
    let w = Win::new(&[&CHART_SHAPE], &dots, |_, _| None);
    let nodes = w.dots();
    assert_eq!(nodes.len(), 3);
    for node in nodes {
        assert_eq!(
            w.phases.reads(node, PAINT).count(),
            0,
            "{node:?} read nothing in Paint"
        );
    }
}

/// A second install in one window stops a debug build: it would lay the
/// catalogs' slots again under the first install's scopes.
#[test]
#[cfg_attr(debug_assertions, should_panic(expected = "installs its theme once"))]
fn second_install_refused() {
    let mut phases = Phases::new(Config::default(), || {}, ());
    let mut lease = phases.lease();
    let first = THEME.install_with(&mut lease, &[&CHART_SHAPE]);
    let second = THEME.install_with(&mut lease, &[]);
    assert_eq!(second, first, "a release build hands back the first");
}

/// The window keeps its install's themes, which a handler finds by type.
#[test]
fn the_window_keeps_its_themes() {
    let mut phases = Phases::new(Config::default(), || {}, ());
    let mut lease = phases.lease();
    assert_eq!(Themes::of_window(&lease), None);
    let themes = THEME.install_with(&mut lease, &[&CHART_SHAPE]);
    assert_eq!(Themes::of_window(&lease), Some(themes));
}

/// Once the window's themes are removed, the window has none, and it may
/// install again: it then keeps the new ones.
#[test]
fn install_after_the_themes_are_removed() {
    let mut phases = Phases::new(Config::default(), || {}, ());
    let mut lease = phases.lease();
    let old = THEME.install_with(&mut lease, &[&CHART_SHAPE]);
    assert!(lease.remove_state(old.state()));
    assert_eq!(Themes::of_window(&lease), None, "removed");
    let new = THEME.install_with(&mut lease, &[&CHART_SHAPE]);
    assert_ne!(new, old);
    assert_eq!(Themes::of_window(&lease), Some(new));
}

/// Two catalogs' values are equal only for the same catalog static: one
/// with the same id is another catalog, which the window would not find
/// the values for. A scheme's text names the catalog, not its parts.
#[test]
fn catalog_values_equal_by_catalog() {
    let one = CatalogColours::new(&CHROME_ONLY, &NO_VALUES);
    let same = CatalogColours::new(&CHROME_ONLY, &NO_VALUES);
    let twin = CatalogColours::new(&CHROME_TWIN, &NO_VALUES);
    assert_eq!(CHROME_TWIN.id(), CHROME_ONLY.id());
    assert_eq!(one, same, "equal values for the same catalog");
    assert_ne!(one, twin, "the same id, another catalog");
    let text = format!("{one:?}");
    assert!(
        text.starts_with("CatalogColours { catalog: \"chrome only\", id: ")
            && text.ends_with(", values: [None, None, None] }"),
        "{text}"
    );
}

/// A colour handle is 6 bytes and holds no pointer.
#[test]
fn colour_is_six_bytes() {
    assert_eq!(size_of::<Colour>(), 6);
    assert_eq!(SERIES3.catalog(), CatalogId::TEST);
    assert_eq!(SERIES3.local(), 3);
    assert_eq!((SERIES3.token(), SERIES3.alpha()), (Token::AccentLo, 255));
    assert_eq!((SOFT1.token(), SOFT1.alpha()), (Token::Warning, 61));
}

/// Catalogs of `counts` colours each, leaked for the window's life.
fn many(counts: &[usize]) -> Vec<&'static Catalog> {
    counts
        .iter()
        .enumerate()
        .map(|(c, &count)| {
            let specs: Vec<ColourSpec> = (0..count)
                .map(|i| {
                    let name: &'static str = Box::leak(format!("c{c}.{i}").into_boxed_str());
                    ColourSpec::token(name, Token::Text)
                })
                .collect();
            let specs: &'static [ColourSpec] = Box::leak(specs.into_boxed_slice());
            let id = CatalogId::app(50 + u8::try_from(c).expect("few"));
            let catalog = Catalog::new(id, "many", &[], &[]).with_colours(specs);
            &*Box::leak(Box::new(catalog))
        })
        .collect()
}

/// A window's catalogs hold 256 colours at most: exactly 256 fit, the
/// first fixed block after them.
#[test]
fn two_hundred_fifty_six_colours_fit() {
    let catalogs = many(&[200, 56]);
    let mut phases = Phases::new(Config::default(), || {}, ());
    let mut lease = phases.lease();
    let themes = THEME.install_with(&mut lease, &catalogs);
    let block = themes
        .fixed_chrome(&mut lease, kui_widgets::SchemeId::INSTALLED)
        .expect("room");
    assert_eq!(block.base(), EXT + 256);
}

/// The 257th colour is refused at install.
#[test]
#[should_panic(expected = "more than 256 colours")]
fn install_refuses_257_colours() {
    let catalogs = many(&[200, 57]);
    let mut phases = Phases::new(Config::default(), || {}, ());
    let mut lease = phases.lease();
    let _ = THEME.install_with(&mut lease, &catalogs);
}
