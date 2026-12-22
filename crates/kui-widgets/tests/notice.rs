//! The loading and notice pieces at exact sample times, with no window
//! loop: a skeleton's delay and its stillness, a notice's face, its keys,
//! and an empty view's parts.

use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use kui_core::cells::Local;
use kui_core::input::{
    Button as Pointer, Input, Key, Modifiers, NamedKey, Pending, Point, Stamp, Text as InputText,
};
use kui_core::layout::{EdgeInsets, Size};
use kui_core::node::NodeId;
use kui_core::phase::{
    Action, ActionCx, BUILD, Body, Config, Lease, MEASURE, Marks, PAINT, PLACE, PROPS, Phases,
    StateId, TextConfig,
};
use kui_records::{DeltaCapacity, FrameDelta, GlyphRec, Paint, QuadRec};
use kui_text::testing::{PLEX_SANS, PLEX_SANS_FAMILY, TEST_ICONS};
use kui_text::{DeclaredStyles, FontLibrary, StyleId, SystemFonts, TextStyle};
use kui_types::catalog::CatalogId;
use kui_types::icon::{IconId, IconWeight, IconWeights};
use kui_widgets::feel::{Fill, Layer, Layout, PartRow, Recipe};
use kui_widgets::probe::{FEEL, PALETTE, SCHEME};
use kui_widgets::{
    Button, ButtonBody, Click, Component, EmptyView, Feel, Finish, GLYPHS, Glyph, GlyphKey,
    GlyphKeyBody, GlyphRoles, IconBody, LabelBody, Notice, Part, Skeleton, SkeletonBody, Theme,
    Themes, Token, Tone, Ui,
};

const MS: Duration = Duration::from_millis(1);
/// The page's width, in points.
const WIDTH: f32 = 320.0;
const CAP: DeltaCapacity = DeltaCapacity {
    arena_bytes: 256 << 10,
    segments: 128,
    runs: 512,
    edits: 128,
    ids: 256,
};

/// Every glyph is the test set's first icon.
const ROLES_OF: [(Glyph, IconId); GLYPHS] = {
    let first = IconId {
        set: CatalogId::TEST,
        index: 0,
    };
    let mut roles = [(Glyph::Disclosure, first); GLYPHS];
    let mut at = 0;
    while at < GLYPHS {
        roles[at].0 = Glyph::ALL[at];
        at += 1;
    }
    roles
};
const WEIGHTS: IconWeights = IconWeights {
    regular: IconWeight::Regular,
    small: IconWeight::Regular,
};
static ROLES: GlyphRoles = GlyphRoles::new(&[&TEST_ICONS], WEIGHTS, &ROLES_OF);

/// A face of one flat colour: one quad, whose fill names the finish.
const fn face(token: Token) -> [Layer; 1] {
    [Layer::Face(Fill::Flat(token))]
}
static FACES: [[Layer; 1]; 6] = [
    face(Token::Bay),
    face(Token::Muted),
    face(Token::Accent),
    face(Token::Success),
    face(Token::Danger),
    face(Token::Warning),
];
static BLOCK: Recipe = Recipe::flat(&FACES[0], Token::Text);
static NOTICE_NEUTRAL: Recipe = Recipe::flat(&FACES[1], Token::Text);
static NOTICE_PRIMARY: Recipe = Recipe::flat(&FACES[2], Token::Text);
static NOTICE_POSITIVE: Recipe = Recipe::flat(&FACES[3], Token::Text);
static NOTICE_NEGATIVE: Recipe = Recipe::flat(&FACES[4], Token::Text);
static NOTICE_WARNING: Recipe = Recipe::flat(&FACES[5], Token::Text);

/// The probe's feel with icons, a flat skeleton block and a flat notice
/// face for each finish.
static TESTED: Feel = FEEL
    .derive("loading")
    .with_glyphs(&ROLES)
    .part(Part::SKELETON, &BLOCK)
    .row(
        Part::NOTICE,
        PartRow::of([
            &NOTICE_NEUTRAL,
            &NOTICE_PRIMARY,
            &NOTICE_POSITIVE,
            &NOTICE_NEGATIVE,
            &NOTICE_WARNING,
        ]),
    );
/// The same, its close key taller than its action key.
static TALL_CLOSE: Feel = TESTED
    .derive("loading, tall close key")
    .part(Part::MICRO_KEY, &TALL_MICRO_KEY);
static TALL_MICRO_KEY: Recipe = Recipe {
    layout: &Layout {
        insets: EdgeInsets::ZERO,
        min: Size::new(44.0, 44.0),
    },
    ..*FEEL.recipe(Part::MICRO_KEY, Finish::Neutral)
};
/// The same, with no icons.
static BARE: Feel = FEEL
    .derive("loading, no icons")
    .part(Part::SKELETON, &BLOCK);

fn fonts() -> Arc<FontLibrary> {
    static LIB: OnceLock<Arc<FontLibrary>> = OnceLock::new();
    Arc::clone(LIB.get_or_init(|| {
        let builder = FontLibrary::builder()
            .system_fonts(SystemFonts::None)
            .font_data(PLEX_SANS)
            .default_family(PLEX_SANS_FAMILY);
        Arc::new(builder.icon_sets(&[&TEST_ICONS]).build())
    }))
}

kui_core::state! {
    struct Page {
        closed: Local<u32>,
        acted: Local<u32>,
        /// The node a node-aware action was last run from.
        from: Local<Option<NodeId>>,
    }
}

fn close(page: &mut Page, marks: &mut Marks) {
    page.closed.edit(marks, |closed| *closed += 1);
}

fn act(page: &mut Page, marks: &mut Marks) {
    page.acted.edit(marks, |acted| *acted += 1);
}

fn ran_from(cx: &mut ActionCx<'_>, page: StateId<Page>, node: NodeId, (): ()) {
    cx.update(page, |page, marks| {
        page.from.set(marks, Some(node));
    });
}

fn forget(page: &mut Page, marks: &mut Marks) {
    page.from.set(marks, None);
}

/// An action that acts on where it was run, as a dialog's and a pop-up's
/// guards do: run from a node it keeps the node; run with none it counts
/// as the plain action.
#[derive(Debug, Clone, Copy, PartialEq)]
struct FromNode(StateId<Page>);

impl Click for FromNode {
    fn click(&self, lease: &mut Lease<'_>) {
        lease.fire(&Action::on(self.0, act), ());
    }

    fn click_from(&self, lease: &mut Lease<'_>, node: NodeId) {
        lease.fire(&Action::new(self.0, node, ran_from), ());
    }
}

/// What the page shows.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Show {
    /// A skeleton of this many rows, after the default delay.
    Rows(u8),
    /// Three rows at once.
    AtOnce,
    /// A notice of this tone, with an action and a close key.
    Notice(Tone),
    /// A positive notice with a close key, in a row: no width bound.
    NoticeInRow,
    /// A bare positive notice with a close key, and an action or not.
    Bare(bool),
    /// An action key alone, as a notice labels it.
    Action,
    /// A close key, enabled or not.
    Key(bool),
    /// A close key whose action acts on where it was run.
    KeyFromNode,
    /// An empty view with its text and action.
    Empty,
}

#[derive(PartialEq)]
struct View {
    st: StateId<Page>,
    show: Show,
    style: StyleId,
}

impl Component for View {
    fn view(&self, ui: &mut Ui<'_>) {
        let (st, style) = (self.st, self.style);
        ui.column().show(|ui| match self.show {
            Show::Rows(rows) => {
                ui.add(Skeleton::rows(rows));
            }
            Show::AtOnce => {
                ui.add(Skeleton::rows(3).after(Duration::ZERO));
            }
            Show::Notice(tone) => {
                ui.add(
                    Notice::new(tone, "Saved a minute ago.", style)
                        .action("Undo", Action::on(st, act))
                        .close(Action::on(st, close)),
                );
            }
            Show::NoticeInRow => {
                ui.row().show(|ui| {
                    ui.add(
                        Notice::new(Tone::Positive, "Saved.", style).close(Action::on(st, close)),
                    );
                });
            }
            Show::Bare(action) => {
                let notice =
                    Notice::new(Tone::Positive, "Saved.", style).close(Action::on(st, close));
                if action {
                    ui.add(notice.action("Undo", Action::on(st, act)).bare());
                } else {
                    ui.add(notice.bare());
                }
            }
            Show::Action => {
                ui.row().show(|ui| {
                    ui.add(Button::labeled("Undo", style, Action::on(st, act)));
                });
            }
            Show::Key(enabled) => {
                ui.row().show(|ui| {
                    ui.add(
                        GlyphKey::new(Glyph::Close, "Close", Action::on(st, close))
                            .enabled(enabled),
                    );
                });
            }
            Show::KeyFromNode => {
                ui.row().show(|ui| {
                    ui.add(GlyphKey::new(Glyph::Close, "Close", FromNode(st)));
                });
            }
            Show::Empty => {
                ui.add(
                    EmptyView::new(Glyph::Search, "No results", style)
                        .text("Try another word.", style)
                        .action("Clear the search", style, Action::on(st, act)),
                );
            }
        });
    }
}

struct Window {
    phases: Phases,
    themes: Themes,
    delta: FrameDelta,
    pending: Pending,
    st: StateId<Page>,
    t0: Instant,
}

impl Window {
    fn new(feel: &'static Feel, show: Show) -> Self {
        Self::sized(feel, show, 13.0)
    }

    /// The same, its text `font` points high.
    fn sized(feel: &'static Feel, show: Show, font: f32) -> Self {
        let mut declared = DeclaredStyles::new();
        let style = declared.declare(&TextStyle::default().font_size(font).single_line());
        let config = Config {
            nodes: 256,
            rows: 64,
            ..Config::default()
        }
        .with_text(TextConfig::new(fonts(), declared));
        let mut unrooted = Phases::unrooted(config, || {}, |_| {});
        unrooted.set_viewport((WIDTH * 2.0) as u32, 400, 2.0);
        let mut lease = unrooted.lease();
        let themes = Theme::new(SCHEME, PALETTE, feel).install(&mut lease);
        let st = lease.insert_state(|cx| Page {
            closed: cx.local(0),
            acted: cx.local(0),
            from: cx.local(None),
        });
        let mut window = Self {
            phases: unrooted.root(themes.root(View { st, show, style })),
            themes,
            delta: FrameDelta::with_capacity(CAP),
            pending: Pending::default(),
            st,
            t0: Instant::now(),
        };
        let _ = window.frame(Duration::ZERO);
        window
    }

    /// One frame sampled at `t0 + at`: the visits of Build, Measure, Place,
    /// Paint and Props.
    fn frame(&mut self, at: Duration) -> [u64; 5] {
        let before = self.phases.visits();
        self.delta.reset();
        let _ = self
            .phases
            .frame_sampled(false, self.t0 + at, &mut self.delta);
        let made = self.phases.visits().since(before);
        [BUILD, MEASURE, PLACE, PAINT, PROPS].map(|lane| made.lane(lane))
    }

    /// When the window next wakes for a Paint, from `t0`.
    fn wake(&self) -> Option<Duration> {
        self.phases.next_paint_wake().map(|at| at - self.t0)
    }

    /// The nodes whose body is a `B`, in tree order.
    fn nodes<B: Body>(&self) -> Vec<NodeId> {
        let nodes = self.phases.nodes();
        let (mut out, mut stack) = (Vec::new(), vec![self.phases.root()]);
        while let Some(id) = stack.pop() {
            if self.phases.body::<B>(id).is_some() {
                out.push(id);
            }
            let kids: Vec<NodeId> = nodes.children(id).expect("mounted").iter().collect();
            stack.extend(kids.into_iter().rev());
        }
        out
    }

    /// `node`'s box in the window: `[x0, y0, x1, y1]`.
    fn bounds(&self, node: NodeId) -> [f32; 4] {
        let nodes = self.phases.nodes();
        let [_, _, w, h] = self.phases.rect(node).expect("laid out");
        let (mut x, mut y, mut at) = (0.0, 0.0, Some(node));
        while let Some(id) = at {
            let rect = self.phases.rect(id).expect("laid out");
            x += rect[0];
            y += rect[1];
            at = nodes.node(id).and_then(|node| node.parent());
        }
        [x, y, x + w, y + h]
    }

    /// The records of `R`'s kind every node holds now, with the node.
    fn records<R: kui_records::Record + Copy>(&self) -> Vec<(u32, R)> {
        let mut delta = FrameDelta::with_capacity(CAP);
        self.phases.replay(&mut delta);
        let mut out = Vec::new();
        for write in delta.segments() {
            for run in delta.runs_of(write) {
                let records = delta.run_records::<R>(run).unwrap_or_default();
                out.extend(records.iter().map(|&record| (write.id.index(), record)));
            }
        }
        out
    }

    /// The quads `node` holds now.
    fn quads(&self, node: NodeId) -> Vec<QuadRec> {
        let quads = self.records::<QuadRec>().into_iter();
        quads
            .filter(|&(at, _)| at == node.index())
            .map(|(_, quad)| quad)
            .collect()
    }

    /// `token` in the window's palette.
    fn paint(&self, token: Token) -> Paint {
        self.themes.look().paint(token)
    }

    /// A click in the middle of `node`, and the frame after it.
    fn click(&mut self, node: NodeId) {
        let [x0, y0, x1, y1] = self.bounds(node);
        let at = Point::new(0.5 * (x0 + x1), 0.5 * (y0 + y1));
        let stamp = Stamp::at(Instant::now());
        for input in [
            Input::Down {
                button: Pointer::Primary,
                at,
                modifiers: Modifiers::NONE,
                stamp,
            },
            Input::Up {
                button: Pointer::Primary,
                at,
                modifiers: Modifiers::NONE,
                stamp,
            },
        ] {
            self.pending.push(input);
        }
        self.phases.dispatch(&mut self.pending, Instant::now());
        let _ = self.frame(Duration::from_secs(1));
    }

    /// A press and release of `key`, and the frame after it.
    fn key(&mut self, key: NamedKey) {
        for pressed in [true, false] {
            self.pending.push(Input::Key {
                key: Key::Named(key),
                code: None,
                pressed,
                repeat: false,
                modifiers: Modifiers::NONE,
                text: InputText::EMPTY,
                command: None,
                stamp: Stamp::at(Instant::now()),
            });
        }
        self.phases.dispatch(&mut self.pending, Instant::now());
        let _ = self.frame(Duration::from_secs(1));
    }

    /// How often the close key and the action ran.
    fn counts(&mut self) -> (u32, u32) {
        let lease = self.phases.lease();
        let page = lease.state(self.st).expect("the page");
        (*page.closed.get(&lease), *page.acted.get(&lease))
    }

    /// The node a node-aware action was last run from, and forgets it.
    fn ran_from(&mut self) -> Option<NodeId> {
        let mut lease = self.phases.lease();
        let from = *lease.state(self.st).expect("the page").from.get(&lease);
        lease.fire(&Action::on(self.st, forget), ());
        from
    }
}

/// C8-2. A skeleton draws nothing for its first 300 ms, with one wake at
/// their end; then it draws its rows once, and asks for no frame again:
/// no shimmer.
#[test]
fn a_skeleton_shows_after_its_delay_and_then_stays_still() {
    let mut window = Window::new(&TESTED, Show::Rows(3));
    let node = window.nodes::<SkeletonBody>()[0];
    assert_eq!(window.quads(node), [], "nothing before 300 ms");
    assert_eq!(
        window.wake(),
        Some(300 * MS),
        "one wake, at the delay's end"
    );
    assert_eq!(window.frame(100 * MS), [0; 5], "no frame during the delay");
    assert_eq!(window.frame(300 * MS), [0, 0, 0, 1, 0]);
    assert_eq!(window.quads(node).len(), 3, "a block a row");
    assert_eq!(window.wake(), None, "still once shown");
    for at in [400, 1_000, 60_000] {
        assert_eq!(window.frame(at * MS), [0; 5], "{at} ms: no frame");
    }
    let mut window = Window::new(&TESTED, Show::AtOnce);
    let node = window.nodes::<SkeletonBody>()[0];
    assert_eq!(window.quads(node).len(), 3, "shown at once");
    assert_eq!(window.wake(), None);
    assert_eq!(window.frame(MS), [0; 5]);
}

/// A skeleton's rows: 12 points high, 8 apart, as wide as it is but
/// ragged, the last of several at 60 %; its height is theirs, and a count
/// out of range is clamped.
#[test]
fn a_skeletons_rows_are_ragged_text() {
    let mut window = Window::new(&TESTED, Show::Rows(4));
    let _ = window.frame(300 * MS);
    let node = window.nodes::<SkeletonBody>()[0];
    let [_, _, width, height] = window.phases.rect(node).expect("laid out");
    assert_eq!((width, height), (WIDTH, 4.0 * 12.0 + 3.0 * 8.0));
    let rects: Vec<[f32; 4]> = window.quads(node).iter().map(|quad| quad.rect).collect();
    assert_eq!(
        rects,
        [
            [0.0, 0.0, WIDTH, 12.0],
            [0.0, 20.0, (WIDTH * 0.94 * 2.0).round() / 2.0, 32.0],
            [0.0, 40.0, (WIDTH * 0.86 * 2.0).round() / 2.0, 52.0],
            [0.0, 60.0, (WIDTH * 0.6 * 2.0).round() / 2.0, 72.0],
        ]
    );
    let fill = window.paint(Token::Bay);
    assert!(
        window
            .quads(node)
            .iter()
            .all(|q| q.fill_paint() == Some(fill))
    );
    for (rows, drawn) in [(0, 1), (1, 1), (16, 16), (40, 16)] {
        let mut window = Window::new(&TESTED, Show::Rows(rows));
        let _ = window.frame(300 * MS);
        let node = window.nodes::<SkeletonBody>()[0];
        assert_eq!(window.quads(node).len(), drawn, "{rows} rows");
    }
}

/// A resize during the delay keeps the delay's end (the first frame's
/// time, not the resize's); once shown, a resize redraws the rows at the
/// new width and asks for no frame after.
#[test]
fn a_resized_skeleton_keeps_its_delay_and_once_shown_stays_still() {
    let mut window = Window::new(&TESTED, Show::Rows(3));
    let node = window.nodes::<SkeletonBody>()[0];
    window.phases.set_viewport(560, 400, 2.0);
    let _ = window.frame(100 * MS);
    assert_eq!(window.quads(node), [], "still hidden");
    assert_eq!(window.wake(), Some(300 * MS), "the delay keeps its end");
    let _ = window.frame(300 * MS);
    assert_eq!(window.quads(node)[0].rect[2], 280.0);
    window.phases.set_viewport(480, 400, 2.0);
    let _ = window.frame(400 * MS);
    assert_eq!(
        window.quads(node)[0].rect[2],
        240.0,
        "drawn at the new width"
    );
    assert_eq!(window.wake(), None, "and still");
    assert_eq!(window.frame(1_000 * MS), [0; 5]);
}

/// A notice's face is the theme's `NOTICE` in its tone's finish, behind
/// the whole strip; its close key and its action each run their own.
#[test]
fn a_notices_face_takes_its_tone_and_its_keys_run_their_actions() {
    for (tone, token) in [
        (Tone::Plain, Token::Muted),
        (Tone::Muted, Token::Muted),
        (Tone::Accent, Token::Accent),
        (Tone::Positive, Token::Success),
        (Tone::Negative, Token::Danger),
        (Tone::Warning, Token::Warning),
    ] {
        let window = Window::new(&TESTED, Show::Notice(tone));
        let fill = Some(window.paint(token));
        let faces: Vec<(u32, QuadRec)> = (window.records::<QuadRec>().into_iter())
            .filter(|(_, quad)| quad.fill_paint() == fill)
            .collect();
        let [(_, face)] = faces[..] else {
            panic!("{tone:?}: one face, not {faces:?}");
        };
        let key = window.nodes::<GlyphKeyBody<Action<Page, ()>>>()[0];
        let [_, y0, _, y1] = window.bounds(key);
        assert_eq!(face.rect[2], WIDTH, "{tone:?}: as wide as the page");
        assert!(
            face.rect[1] <= y0 - 6.0 && face.rect[3] >= y1 + 6.0,
            "{tone:?}: behind its keys"
        );
    }
    let mut window = Window::new(&TESTED, Show::Notice(Tone::Negative));
    let key = window.nodes::<GlyphKeyBody<Action<Page, ()>>>()[0];
    window.click(key);
    assert_eq!(window.counts(), (1, 0), "the close key closes");
    let action = window.nodes::<ButtonBody<Action<Page, ()>>>()[0];
    window.click(action);
    assert_eq!(window.counts(), (1, 1), "the action acts");
}

/// A notice with no width bound (in a row) hugs what it holds: its face
/// runs from its left edge to its close key's right edge and the inset
/// beyond, and its text still takes its own width.
#[test]
fn a_notice_in_a_row_hugs_what_it_holds() {
    let window = Window::new(&TESTED, Show::NoticeInRow);
    let fill = Some(window.paint(Token::Success));
    let faces: Vec<(u32, QuadRec)> = (window.records::<QuadRec>().into_iter())
        .filter(|(_, quad)| quad.fill_paint() == fill)
        .collect();
    let [(_, face)] = faces[..] else {
        panic!("one face, not {faces:?}");
    };
    let key = window.nodes::<GlyphKeyBody<Action<Page, ()>>>()[0];
    let [_, _, x1, _] = window.bounds(key);
    assert_eq!(face.rect[2], x1 + 8.0, "to the key and its inset");
    assert!(face.rect[2] < WIDTH, "not the page's width");
    let label = window.nodes::<LabelBody>()[0];
    let [l0, _, l1, _] = window.bounds(label);
    assert!(l1 - l0 > 0.0, "the text keeps its width: {l0}..{l1}");
}

/// Design 1.4 R3. A bare notice, a toast's content, draws no face and has
/// no insets: its glyph starts at its left edge, the tone shows in the
/// glyph alone, and it stands as high as its action key, with an action or
/// without one: in a small text style, where the key has its feel's least
/// height, and in larger ones, where its text sets it. Under a feel whose
/// close key is the taller of the two, it stands as high as that one.
#[test]
fn a_bare_notice_has_no_face_no_insets_and_one_height() {
    let fonts = [10.0, 13.0, 26.0];
    for (font, action) in fonts.into_iter().flat_map(|f| [(f, true), (f, false)]) {
        let page = Window::sized(&TESTED, Show::Action, font);
        let [_, k0, _, k1] = page.bounds(page.nodes::<ButtonBody<Action<Page, ()>>>()[0]);
        let key = k1 - k0;
        let least = TESTED.layout(Part::KEY).min.height;
        assert_eq!(key > least, font > 10.0, "font {font}: {key} over {least}");
        let window = Window::sized(&TESTED, Show::Bare(action), font);
        let toned = Some(window.paint(Token::Success));
        let faces: Vec<(u32, QuadRec)> = (window.records::<QuadRec>().into_iter())
            .filter(|(_, quad)| quad.fill_paint() == toned)
            .collect();
        assert_eq!(faces, [], "action {action}: no face");
        let icon = window.nodes::<IconBody<Glyph>>()[0];
        let nodes = window.phases.nodes();
        let row = nodes.node(icon).and_then(|node| node.parent());
        let [i0, ..] = window.bounds(icon);
        let [_, y0, _, y1] = window.bounds(row.expect("the notice's row"));
        assert_eq!(i0, 0.0, "action {action}: no insets");
        assert_eq!(
            y1 - y0,
            key,
            "font {font}, action {action}: as high as its key"
        );
        if action {
            let [_, a0, _, a1] = window.bounds(window.nodes::<ButtonBody<Action<Page, ()>>>()[0]);
            assert_eq!(a1 - a0, key, "font {font}: its key keeps its height");
        }
        let ink = |node: NodeId| {
            let glyphs = window.records::<GlyphRec>().into_iter();
            let mut inks = glyphs.filter(|&(at, _)| at == node.index());
            inks.next().map(|(_, glyph)| glyph.color())
        };
        assert_eq!(ink(icon), Some(window.paint(Token::Success).word()));
        let label = window.nodes::<LabelBody>()[0];
        assert_eq!(ink(label), Some(window.paint(Token::Text).word()));
    }
    for action in [true, false] {
        let window = Window::new(&TALL_CLOSE, Show::Bare(action));
        let close = window.nodes::<GlyphKeyBody<Action<Page, ()>>>()[0];
        let row = window
            .phases
            .nodes()
            .node(close)
            .and_then(|key| key.parent());
        let [_, y0, _, y1] = window.bounds(row.expect("the notice's row"));
        let [_, c0, _, c1] = window.bounds(close);
        assert_eq!((y1 - y0, c1 - c0), (44.0, 44.0), "action {action}");
    }
}

/// A glyph key takes focus by Tab, draws its ring then, and runs on Space
/// and on Enter; disabled, Tab passes it by.
#[test]
fn a_glyph_key_takes_focus_and_runs_from_the_keyboard() {
    let mut window = Window::new(&TESTED, Show::Key(true));
    let key = window.nodes::<GlyphKeyBody<Action<Page, ()>>>()[0];
    let unfocused = window.quads(key).len();
    window.key(NamedKey::Tab);
    assert_eq!(window.phases.focused(), Some(key), "Tab reaches the key");
    assert!(window.quads(key).len() > unfocused, "and it draws its ring");
    window.key(NamedKey::Space);
    assert_eq!(window.counts(), (1, 0), "Space runs it");
    window.key(NamedKey::Enter);
    assert_eq!(window.counts(), (2, 0), "Enter runs it");
    let mut window = Window::new(&TESTED, Show::Key(false));
    let key = window.nodes::<GlyphKeyBody<Action<Page, ()>>>()[0];
    window.key(NamedKey::Tab);
    assert_ne!(window.phases.focused(), Some(key), "disabled: not a stop");
    window.key(NamedKey::Space);
    assert_eq!(window.counts(), (0, 0));
}

/// A glyph key draws the feel's glyph on its face and runs its action on a
/// click; disabled it runs nothing, and under a feel with no icons it is a
/// blank key.
#[test]
fn a_glyph_key_draws_its_glyph_and_runs_unless_disabled() {
    let glyphs = |window: &Window, node: NodeId| {
        let glyphs = window.records::<GlyphRec>().into_iter();
        glyphs.filter(|&(at, _)| at == node.index()).count()
    };
    let mut window = Window::new(&TESTED, Show::Key(true));
    let key = window.nodes::<GlyphKeyBody<Action<Page, ()>>>()[0];
    let [x0, y0, x1, y1] = window.bounds(key);
    assert_eq!((x1 - x0, y1 - y0), (24.0, 24.0), "16 points and its insets");
    assert_eq!(glyphs(&window, key), 1);
    window.click(key);
    assert_eq!(window.counts(), (1, 0));
    let mut window = Window::new(&TESTED, Show::Key(false));
    let key = window.nodes::<GlyphKeyBody<Action<Page, ()>>>()[0];
    window.click(key);
    assert_eq!(window.counts(), (0, 0), "disabled");
    let window = Window::new(&BARE, Show::Key(true));
    let key = window.nodes::<GlyphKeyBody<Action<Page, ()>>>()[0];
    assert_eq!(glyphs(&window, key), 0, "no icons: blank");
    assert!(!window.quads(key).is_empty(), "but a key");
}

/// A glyph key runs its action from its own node, by a click, Space and
/// Enter, as a key does: an action that acts on where it was run, as a
/// dialog's and a pop-up's guards do, sees the key, and its plain run (no
/// node, no guard) never happens.
#[test]
fn a_glyph_key_runs_its_action_from_its_own_node() {
    let mut window = Window::new(&TESTED, Show::KeyFromNode);
    let key = window.nodes::<GlyphKeyBody<FromNode>>()[0];
    window.click(key);
    assert_eq!(window.ran_from(), Some(key), "a click runs it from the key");
    window.key(NamedKey::Tab);
    assert_eq!(window.phases.focused(), Some(key));
    window.key(NamedKey::Space);
    assert_eq!(window.ran_from(), Some(key), "and Space");
    window.key(NamedKey::Enter);
    assert_eq!(window.ran_from(), Some(key), "and Enter");
    assert_eq!(window.counts(), (0, 0), "never with no node");
}

/// An empty view stands its glyph, title, text and action in a column in
/// the middle of its room, and its action runs.
#[test]
fn an_empty_view_centres_its_parts_and_its_action_runs() {
    let mut window = Window::new(&TESTED, Show::Empty);
    let action = window.nodes::<ButtonBody<Action<Page, ()>>>()[0];
    let [x0, _, x1, _] = window.bounds(action);
    assert!(
        (0.5 * (x0 + x1) - 0.5 * WIDTH).abs() <= 0.5,
        "centred: {x0}..{x1}"
    );
    assert!(window.records::<GlyphRec>().len() > 3, "a glyph and words");
    window.click(action);
    assert_eq!(window.counts(), (0, 1));
}
