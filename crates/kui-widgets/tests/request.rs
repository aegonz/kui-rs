//! The request presenter (design 1.7, section 7) at exact sample times,
//! with no window loop: what stands in the content's place, the status
//! line, Retry, the content's nodes, and what each change costs.

use std::fmt;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use kui_core::cells::{Latest, LatestTx, Local, Word};
use kui_core::input::{Button as Pointer, Input, Modifiers, Pending, Point, Stamp};
use kui_core::layout::SizedBox;
use kui_core::node::{CatalogId, NodeFlags, NodeId, NodeKind};
use kui_core::phase::{
    Action, ActionCx, BUILD, Config, Lease, MEASURE, Marks, PAINT, PLACE, PROPS, Phases, StateId,
    TextConfig,
};
use kui_core::remote::{Failure, HasReach, Reach, Remote, ReqId};
use kui_counters::alloc::{Counting, Snapshot};
use kui_records::{
    DeltaCapacity, FrameDelta, GlyphRec, LineRec, Paint, Paint32, QuadRec, Record, SlotRef,
};
use kui_text::testing::{PLEX_SANS, PLEX_SANS_FAMILY, TEST_ICONS};
use kui_text::{DeclaredStyles, FontLibrary, StyleId, SystemFonts, TextOverflow, TextStyle};
use kui_types::icon::{IconId, IconWeight, IconWeights};
use kui_widgets::feel::{Fill, Layer, Recipe};
use kui_widgets::probe::{FEEL, PALETTE, SCHEME};
use kui_widgets::{
    Click, Component, EmptyView, Feel, FieldState, GLYPHS, Glyph, GlyphRoles, Label, Loading, Part,
    Request, RequestView, RequestWords, ScrollState, Skeleton, StatusAt, Text, TextField, Theme,
    Themes, Token, Tone, Ui,
};

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

const MS: Duration = Duration::from_millis(1);
const S: Duration = Duration::from_secs(1);
/// A 120 Hz refresh.
const REFRESH: Duration = Duration::from_nanos(8_333_333);
/// The page's width, in points.
const WIDTH: f32 = 480.0;
/// The presenter's height, in points.
const PANEL: f32 = 240.0;
const CAP: DeltaCapacity = DeltaCapacity {
    arena_bytes: 256 << 10,
    segments: 256,
    runs: 1024,
    edits: 256,
    ids: 512,
};

/// The widgets catalog's kind `local`.
const fn kind(local: u8) -> NodeKind {
    NodeKind::of(CatalogId::WIDGETS, local)
}

/// The kinds the tests find nodes by (the widgets catalog's numbers).
const BUTTON: u8 = 1;
const LABEL: u8 = 4;
const TEXT_FIELD: u8 = 7;
const SPINNER: u8 = 34;
const SKELETON: u8 = 37;
const STATUS: u8 = 40;

/// Every glyph is the test set's first icon.
const ROLES_OF: [(Glyph, IconId); GLYPHS] = {
    let first = IconId {
        set: kui_types::catalog::CatalogId::TEST,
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
static BLOCK_FACE: [Layer; 1] = [Layer::Face(Fill::Flat(Token::Bay))];
static BLOCK: Recipe = Recipe::flat(&BLOCK_FACE, Token::Text);
/// The probe's feel with icons and a flat skeleton block.
static TESTED: Feel = FEEL
    .derive("requests")
    .with_glyphs(&ROLES)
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

/// The items' names: the value is a list of their numbers.
const NAMES: [&str; 8] = [
    "Item one",
    "Item two",
    "Item three",
    "Item four",
    "Item five",
    "Item six",
    "Item seven",
    "Item eight",
];

kui_core::state! {
    struct Page {
        items: Local<Remote<Vec<u8>, String>>,
        link: Local<Reach>,
        updated_at: Local<String>,
        /// The requests the app has numbered.
        next: Local<u64>,
        /// How often the app's reload ran.
        reloads: Local<u32>,
        /// The text of the reference label the words are compared with.
        probe: Local<Text>,
        /// Another remote and its link, which the presenter shows once
        /// `switched`.
        others: Local<Remote<Vec<u8>, String>>,
        other_link: Local<Reach>,
        switched: Local<bool>,
        /// The node the last node-aware reload was run from.
        from: Local<Option<NodeId>>,
        /// The state whose remote the presenter shows with `Show::Lone`.
        lone: Local<Option<StateId<Lone>>>,
        /// The link in a `Latest` cell, as a link's state is, for
        /// `Show::Latest`.
        latest_link: Latest<ReachWord>,
    }
}

/// A reach as one word, for a `Latest` cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ReachWord(Reach);

/// Each reach, by its word.
const REACHES: [Reach; 5] = [
    Reach::Live,
    Reach::Connecting,
    Reach::Stale,
    Reach::Offline,
    Reach::Stopped,
];

impl Word for ReachWord {
    fn to_word(self) -> u64 {
        let at = REACHES.iter().position(|&reach| reach == self.0);
        u64::try_from(at.expect("a listed reach")).expect("a small index")
    }

    fn from_word(word: u64) -> Self {
        Self(REACHES[usize::try_from(word).expect("a small index")])
    }
}

impl HasReach for ReachWord {
    fn reach(&self) -> Reach {
        self.0
    }
}

kui_core::state! {
    /// A remote alone: removed, the state that takes its place takes its
    /// remote's source id too.
    struct Lone {
        items: Local<Remote<Vec<u8>, String>>,
    }
}

/// A lone remote's Retry: the page counts the reload, and the remote's
/// call, which numbers its requests from 1 again, starts request 1.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Again {
    st: StateId<Page>,
    lone: StateId<Lone>,
}

impl Click for Again {
    fn click(&self, lease: &mut Lease<'_>) {
        let _ = lease.update(self.st, |page, marks| page.reloads.edit(marks, |n| *n += 1));
        let _ = lease.update(self.lone, |lone, marks| {
            lone.items.edit(marks, |items| items.begin(ReqId::new(1)));
        });
    }
}

/// The app's reload: a new request, answered later.
fn reload(page: &mut Page, marks: &mut Marks) {
    page.reloads.edit(marks, |n| *n += 1);
    let req = page.next.edit(marks, |n| {
        *n += 1;
        ReqId::new(*n)
    });
    page.items.edit(marks, |items| items.begin(req));
}

/// The app's reload of a service that has stopped, through
/// `Call::start_or_fail`: the refusal settles the request at once.
fn reload_or_fail(page: &mut Page, marks: &mut Marks) {
    reload(page, marks);
    page.items.edit(marks, |items| {
        let req = items.pending().expect("just started");
        items.finish(req, Err(Failure::Closed));
    });
}

/// The app's reload through `Call::try_start`: counted, and refused with
/// nothing started while a request is pending.
fn reload_unless_busy(page: &mut Page, marks: &mut Marks) {
    if page.items.current().is_pending() {
        page.reloads.edit(marks, |n| *n += 1);
        return;
    }
    reload(page, marks);
}

/// The app's reload, run from `node`: it notes the node.
fn reload_from(cx: &mut ActionCx<'_>, page: StateId<Page>, node: NodeId, (): ()) {
    let _ = cx.update(page, |page, marks| {
        page.from.set(marks, Some(node));
        reload(page, marks);
    });
}

/// A reload that acts on where it was run, as a dialog's and a pop-up's
/// guards do: run from a node it notes the node; run with none it is the
/// plain reload.
#[derive(Debug, Clone, Copy, PartialEq)]
struct ReloadFrom(StateId<Page>);

impl Click for ReloadFrom {
    fn click(&self, lease: &mut Lease<'_>) {
        lease.fire(&Action::on(self.0, reload), ());
    }

    fn click_from(&self, lease: &mut Lease<'_>, node: NodeId) {
        lease.fire(&Action::new(self.0, node, reload_from), ());
    }
}

/// The content: a text field and the items in a scroll.
#[derive(Clone, Copy, PartialEq)]
struct Listing {
    field: StateId<FieldState>,
    scroll: StateId<ScrollState>,
    style: StyleId,
    /// The field's: one line, never cut.
    field_style: StyleId,
    /// The idle view's words; none when empty.
    idle: &'static str,
}

impl RequestView<Vec<u8>> for Listing {
    fn view(&self, ui: &mut Ui<'_>, items: &Vec<u8>) {
        ui.column().stretch().show(|ui| {
            ui.add(TextField::new(self.field, self.field_style));
            ui.sized(SizedBox::height(40.0)).show(|ui| {
                ui.scroll(self.scroll).vertical().show(|ui| {
                    ui.column().show(|ui| {
                        for &item in items {
                            ui.keyed(u64::from(item), |ui| {
                                ui.add(Label::text(NAMES[usize::from(item)], self.style));
                            });
                        }
                    });
                });
            });
        });
    }

    fn is_empty(&self, items: &Vec<u8>) -> bool {
        items.is_empty()
    }

    fn empty(&self, ui: &mut Ui<'_>) {
        ui.add(EmptyView::new(Glyph::Search, "No items", self.style));
    }

    fn idle(&self, ui: &mut Ui<'_>) {
        if !self.idle.is_empty() {
            ui.add(Label::text(self.idle, self.style));
        }
    }
}

/// How the page asks.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Show {
    /// A spinner while loading; Retry starts a request.
    Spinner,
    /// Skeleton rows while loading.
    Rows,
    /// Retry on a service that has stopped: it fails at once.
    Stopped,
    /// A plain function as the view, the status line above, the app's
    /// own words, and no Retry.
    Plain,
    /// No status line, and an idle view of the app's.
    Hidden,
    /// A spinner while loading; Retry runs a reload that acts on where it
    /// was run.
    FromNode,
    /// The remote of the page's `lone` state, with Retry (none before
    /// there is one).
    Lone,
    /// As `Spinner`, its reach read from the page's `latest_link`.
    Latest,
    /// As `Spinner`, Retry refused while a request is pending, as a
    /// `Call::try_start` is.
    Busy,
    /// As `Spinner`, with no Retry.
    NoRetry,
}

/// A plain view: one skeleton row per item.
#[expect(clippy::ptr_arg, reason = "a plain view takes the remote's own value")]
fn plain(ui: &mut Ui<'_>, items: &Vec<u8>) {
    let rows = u8::try_from(items.len()).unwrap_or(u8::MAX);
    ui.add(Skeleton::rows(rows));
}

/// The app's words for its own errors.
fn said_by_app(failure: &Failure<String>, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    match failure {
        Failure::App(error) => write!(f, "the app says {error}"),
        other => fmt::Display::fmt(other, f),
    }
}

/// Words of the app's own.
static OTHER: RequestWords = RequestWords {
    could_not_refresh: "Refresh failed:",
    could_not_load: "Nothing loaded",
    ..RequestWords::ENGLISH
};

#[derive(PartialEq)]
struct View {
    st: StateId<Page>,
    listing: Listing,
    show: Show,
    style: StyleId,
}

impl Component for View {
    fn view(&self, ui: &mut Ui<'_>) {
        let st = self.st;
        let probe = ui.read(&ui.state(st).probe).clone();
        let switched = *ui.read(&ui.state(st).switched);
        let retry = match self.show {
            Show::Stopped => Action::on(st, reload_or_fail),
            Show::Busy => Action::on(st, reload_unless_busy),
            _ => Action::on(st, reload),
        };
        let loading = match self.show {
            Show::Rows => Loading::Rows(3),
            _ => Loading::Spinner,
        };
        let listing = self.listing;
        ui.column().stretch().show(|ui| {
            ui.sized(SizedBox::height(PANEL))
                .show(|ui| match self.show {
                    Show::Plain => {
                        ui.add(
                            Request::with(Page::items(st), plain, self.style)
                                .status(StatusAt::Above)
                                .words(&OTHER)
                                .describe(said_by_app),
                        );
                    }
                    Show::Hidden => {
                        let listing = Listing {
                            idle: "Nothing asked yet",
                            ..listing
                        };
                        ui.add(
                            Request::of(Page::items(st), listing, self.style)
                                .retry(retry)
                                .status(StatusAt::Hidden),
                        );
                    }
                    Show::FromNode => {
                        ui.add(
                            Request::of(Page::items(st), listing, self.style)
                                .retry(ReloadFrom(st))
                                .reach(Page::link(st))
                                .updated(Page::updated_at(st)),
                        );
                    }
                    Show::Spinner | Show::Rows | Show::Stopped | Show::Busy => {
                        let (items, link) = if switched {
                            (Page::others(st), Page::other_link(st))
                        } else {
                            (Page::items(st), Page::link(st))
                        };
                        ui.add(
                            Request::of(items, listing, self.style)
                                .retry(retry)
                                .reach(link)
                                .updated(Page::updated_at(st))
                                .loading(loading),
                        );
                    }
                    Show::NoRetry => {
                        ui.add(
                            Request::of(Page::items(st), listing, self.style)
                                .reach(Page::link(st))
                                .updated(Page::updated_at(st)),
                        );
                    }
                    Show::Latest => {
                        ui.add(
                            Request::of(Page::items(st), listing, self.style)
                                .retry(retry)
                                .reach(Page::latest_link(st))
                                .updated(Page::updated_at(st)),
                        );
                    }
                    Show::Lone => {
                        let lone = *ui.read(&ui.state(st).lone);
                        if let Some(lone) = lone {
                            ui.add(
                                Request::of(Lone::items(lone), listing, self.style)
                                    .retry(Again { st, lone }),
                            );
                        }
                    }
                });
            ui.row().show(|ui| {
                ui.add(Label::text(probe, self.style));
            });
        });
    }
}

struct Window {
    phases: Phases,
    themes: Themes,
    delta: FrameDelta,
    pending: Pending,
    st: StateId<Page>,
    scroll: StateId<ScrollState>,
    /// The writer of the page's `latest_link`.
    link_tx: LatestTx<ReachWord>,
    t0: Instant,
    /// The last frame's sample, from `t0`.
    now: Duration,
}

impl Window {
    fn new(show: Show) -> Self {
        let mut declared = DeclaredStyles::new();
        let style = declared.declare(&TextStyle::default().font_size(13.0).single_line());
        let field_style = declared.declare(
            &TextStyle::default()
                .font_size(13.0)
                .max_lines(1)
                .overflow(TextOverflow::Visible),
        );
        let config = Config {
            nodes: 512,
            rows: 128,
            ..Config::default()
        }
        .with_text(TextConfig::new(fonts(), declared));
        let mut unrooted = Phases::unrooted(config, || {}, |_| {});
        unrooted.set_viewport((WIDTH * 2.0) as u32, 800, 2.0);
        let mut lease = unrooted.lease();
        let themes = Theme::new(SCHEME, PALETTE, &TESTED).install(&mut lease);
        let field = lease.insert_state(FieldState::new);
        let scroll = lease.insert_state(ScrollState::new);
        let (latest_link, link_tx) = Latest::new(lease.changes(), ReachWord(Reach::Live));
        let st = lease.insert_state(|cx| Page {
            items: cx.local(Remote::Idle),
            link: cx.local(Reach::Live),
            updated_at: cx.local(String::new()),
            next: cx.local(0),
            reloads: cx.local(0),
            probe: cx.local(Text::from("")),
            others: cx.local(Remote::Idle),
            other_link: cx.local(Reach::Live),
            switched: cx.local(false),
            from: cx.local(None),
            lone: cx.local(None),
            latest_link,
        });
        let listing = Listing {
            field,
            scroll,
            style,
            field_style,
            idle: "",
        };
        let view = View {
            st,
            listing,
            show,
            style,
        };
        let mut window = Self {
            phases: unrooted.root(themes.root(view)),
            themes,
            delta: FrameDelta::with_capacity(CAP),
            pending: Pending::default(),
            st,
            scroll,
            link_tx,
            t0: Instant::now(),
            now: Duration::ZERO,
        };
        let _ = window.frame(Duration::ZERO);
        window
    }

    /// A page with a value and its time, at rest.
    fn loaded(show: Show) -> Self {
        let mut window = Self::new(show);
        window.write(|page, marks| {
            page.updated_at.set(marks, "12:04".into());
        });
        window.answer(&[0, 1, 2, 3, 4, 5]);
        window
    }

    /// One frame sampled at `t0 + at`: the visits of Build, Measure, Place,
    /// Paint and Props.
    fn frame(&mut self, at: Duration) -> [u64; 5] {
        self.now = at;
        let before = self.phases.visits();
        self.delta.reset();
        let _ = self
            .phases
            .frame_sampled(false, self.t0 + at, &mut self.delta);
        let made = self.phases.visits().since(before);
        [BUILD, MEASURE, PLACE, PAINT, PROPS].map(|lane| made.lane(lane))
    }

    /// A frame one refresh after the last.
    fn next(&mut self) -> [u64; 5] {
        self.frame(self.now + REFRESH)
    }

    /// Write the page's state (no frame).
    fn write(&mut self, write: impl FnOnce(&mut Page, &mut Marks)) {
        let mut lease = self.phases.lease();
        let _ = lease.update(self.st, write);
    }

    /// A lone state in the place of `gone` (removed), or of none, for the
    /// presenter to show (no frame).
    fn lone(&mut self, gone: Option<StateId<Lone>>) -> StateId<Lone> {
        let mut lease = self.phases.lease();
        if let Some(gone) = gone {
            assert!(lease.remove_state(gone));
        }
        let lone = lease.insert_state(|cx| Lone {
            items: cx.local(Remote::Idle),
        });
        let _ = lease.update(self.st, |page, marks| page.lone.set(marks, Some(lone)));
        lone
    }

    /// Write a lone state's remote (no frame).
    fn write_lone(
        &mut self,
        lone: StateId<Lone>,
        write: impl FnOnce(&mut Remote<Vec<u8>, String>),
    ) {
        let mut lease = self.phases.lease();
        let _ = lease.update(lone, |lone, marks| lone.items.edit(marks, write));
    }

    /// A lone state's remote's source id.
    fn lone_src(&mut self, lone: StateId<Lone>) -> u32 {
        let lease = self.phases.lease();
        lease.state(lone).expect("a lone state").items.src()
    }

    /// The app numbers and starts a request (as an automatic refresh does),
    /// then a frame.
    fn begin(&mut self) -> [u64; 5] {
        self.write(|page, marks| {
            let req = page.next.edit(marks, |n| {
                *n += 1;
                ReqId::new(*n)
            });
            page.items.edit(marks, |items| items.begin(req));
        });
        self.next()
    }

    /// The pending request settles with `result`, then a frame.
    fn settle(&mut self, result: Result<Vec<u8>, Failure<String>>) -> [u64; 5] {
        self.write(|page, marks| {
            page.items.edit(marks, |items| {
                let req = items.pending().expect("a pending request");
                items.finish(req, result);
            });
        });
        self.next()
    }

    /// A request that answers `value`.
    fn answer(&mut self, value: &[u8]) {
        let _ = self.begin();
        let _ = self.settle(Ok(value.to_vec()));
    }

    /// A request that fails with `failure`.
    fn fail(&mut self, failure: Failure<String>) {
        let _ = self.begin();
        let _ = self.settle(Err(failure));
    }

    /// The link's reach is `reach` (no frame).
    fn reach(&mut self, reach: Reach) {
        self.write(|page, marks| {
            page.link.set(marks, reach);
        });
    }

    /// The page's remote.
    fn remote(&mut self) -> Remote<Vec<u8>, String> {
        let lease = self.phases.lease();
        let page = lease.state(self.st).expect("the page");
        page.items.get(&lease).clone()
    }

    /// How often the app's reload ran.
    fn reloads(&mut self) -> u32 {
        let lease = self.phases.lease();
        *lease.state(self.st).expect("the page").reloads.get(&lease)
    }

    /// `root` and every node under it, in tree order.
    fn under(&self, root: NodeId) -> Vec<NodeId> {
        let nodes = self.phases.nodes();
        let (mut out, mut stack) = (Vec::new(), vec![root]);
        while let Some(id) = stack.pop() {
            out.push(id);
            let kids: Vec<NodeId> = nodes.children(id).expect("mounted").iter().collect();
            stack.extend(kids.into_iter().rev());
        }
        out
    }

    /// The nodes of the widgets catalog's kind `local`, in tree order.
    fn of_kind(&self, local: u8) -> Vec<NodeId> {
        let kind = kind(local);
        let nodes = self.phases.nodes();
        let all = self.under(self.phases.root()).into_iter();
        all.filter(|&id| nodes.node(id).expect("mounted").kind() == kind)
            .collect()
    }

    /// The words the presenter shows, in tree order: its labels and a
    /// block's reason (drawn by the status line's widget, which holds no
    /// wake), not the reference label.
    fn labels(&self) -> Vec<NodeId> {
        let (label, said) = (kind(LABEL), kind(STATUS));
        let nodes = self.phases.nodes();
        let mut labels: Vec<NodeId> = self
            .under(self.phases.root())
            .into_iter()
            .filter(|&id| {
                let node = nodes.node(id).expect("mounted");
                node.kind() == label
                    || (node.kind() == said && !node.flags().contains(NodeFlags::WAKES))
            })
            .collect();
        labels.pop();
        labels
    }

    /// The status line: the words widget that holds a dropped link.
    fn status(&self) -> NodeId {
        let nodes = self.phases.nodes();
        let wakes = |id: &NodeId| {
            let node = nodes.node(*id).expect("mounted");
            node.flags().contains(NodeFlags::WAKES)
        };
        self.of_kind(STATUS)
            .into_iter()
            .find(wakes)
            .expect("a status line")
    }

    /// The records of `R`'s kind `node` holds now.
    fn records<R: Record + Copy>(&self, node: NodeId) -> Vec<R> {
        let mut delta = FrameDelta::with_capacity(CAP);
        self.phases.replay(&mut delta);
        let mut out = Vec::new();
        for write in delta.segments() {
            if write.id.index() != node.index() {
                continue;
            }
            for run in delta.runs_of(write) {
                out.extend_from_slice(delta.run_records::<R>(run).unwrap_or_default());
            }
        }
        out
    }

    /// `node`'s text: its glyphs' places from the first, and their inks.
    fn text(&self, node: NodeId) -> (Vec<f32>, Vec<Paint32>) {
        let glyphs = self.records::<GlyphRec>(node);
        let first = glyphs.first().map_or(0.0, |glyph| glyph.origin[0]);
        let places = glyphs.iter().map(|glyph| glyph.origin[0] - first).collect();
        (places, glyphs.iter().map(GlyphRec::color).collect())
    }

    /// `node`'s glyphs: their places from the first, and their atlas
    /// slots (one per glyph and size in the window).
    fn glyphs(&self, node: NodeId) -> Vec<(f32, SlotRef)> {
        let glyphs = self.records::<GlyphRec>(node);
        let first = glyphs.first().map_or(0.0, |glyph| glyph.origin[0]);
        glyphs
            .iter()
            .map(|glyph| (glyph.origin[0] - first, glyph.slot))
            .collect()
    }

    /// The glyphs a label of `words` in the presenter's style draws (the
    /// reference). Shows it for a frame.
    fn drawn(&mut self, words: &str) -> Vec<(f32, SlotRef)> {
        let words = Text::shared(Arc::from(words));
        self.write(|page, marks| {
            page.probe.set(marks, words);
        });
        let _ = self.frame(self.now);
        let probe = *self.of_kind(LABEL).last().expect("the reference");
        self.glyphs(probe)
    }

    /// Whether `node` draws `words`: the same glyphs at the same places as a
    /// label of them in the same style. Shows the reference for a frame.
    fn says(&mut self, node: NodeId, words: &str) -> bool {
        let said = self.glyphs(node);
        let want = self.drawn(words);
        said == want && (said.is_empty() == words.trim().is_empty())
    }

    /// `node`'s look: its quads, and its glyphs' inks.
    fn look(&self, node: NodeId) -> (Vec<QuadRec>, Vec<Paint32>) {
        (self.records::<QuadRec>(node), self.text(node).1)
    }

    /// Whether the spinner `node` draws its figure now.
    fn spins(&self, node: NodeId) -> bool {
        !self.records::<LineRec>(node).is_empty()
    }

    /// The alpha of the spinner `node`'s brightest spoke now: at full
    /// strength, between 1 - 0.8 / 7 of the ink's own and all of it,
    /// whatever the turn; 0 when it draws nothing.
    fn brightest(&self, node: NodeId) -> u8 {
        let alpha = |line: &LineRec| match line.color_paint() {
            Some(Paint::Palette { alpha, .. }) => alpha,
            Some(Paint::Literal(color)) => color.a,
            None => 0,
        };
        self.records::<LineRec>(node)
            .iter()
            .map(alpha)
            .max()
            .unwrap_or(0)
    }

    /// The colour of `token` in the window's palette.
    fn ink(&self, token: Token) -> Paint32 {
        self.themes.look().paint(token).word()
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

    /// A click in the middle of `node`, then a frame.
    fn click(&mut self, node: NodeId) -> [u64; 5] {
        let [x0, y0, x1, y1] = self.bounds(node);
        let at = Point::new(0.5 * (x0 + x1), 0.5 * (y0 + y1));
        let at_time = self.t0 + self.now;
        let stamp = Stamp::at(at_time);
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
        self.phases.dispatch(&mut self.pending, at_time);
        self.next()
    }

    /// How many nodes are mounted.
    fn mounted(&self) -> usize {
        self.under(self.phases.root()).len()
    }

    /// When the window next wakes for a Paint, from `t0`.
    fn wake(&self) -> Option<Duration> {
        self.phases.next_paint_wake().map(|at| at - self.t0)
    }
}

/// C9-1 (the table with no value). In the content's place: the app's idle
/// view, a loading figure, or a block with its words, Retry and a spinner
/// beside it.
#[test]
fn with_no_value_each_state_has_its_block() {
    let mut window = Window::new(Show::Spinner);
    window.write(|page, marks| {
        page.updated_at.set(marks, "12:04".into());
    });
    assert_eq!(window.labels(), [], "idle: the app's idle view, here none");
    assert_eq!(window.of_kind(SPINNER).len(), 1, "the status line's own");

    // A first try: a spinner in the content's place, after 300 ms.
    let _ = window.begin();
    let spinners = window.of_kind(SPINNER);
    assert_eq!(spinners.len(), 2, "the content's and the status line's");
    assert!(!window.spins(spinners[0]), "nothing before 300 ms");
    let _ = window.frame(window.now + 300 * MS);
    assert!(window.spins(spinners[0]), "the spinner at 300 ms");
    assert!(
        !window.spins(spinners[1]),
        "the status line's draws nothing"
    );
    let status = window.status();
    assert!(window.says(status, ""), "no status line without a value");

    // It fails: the error block, its reason, and Retry.
    let _ = window.settle(Err(Failure::TimedOut));
    let [title, reason] = window.labels()[..] else {
        panic!("a title and a reason: {:?}", window.labels());
    };
    assert!(window.says(title, "Could not load"));
    assert!(window.says(reason, "the request timed out"));
    assert_eq!(window.of_kind(BUTTON).len(), 1, "Retry");
    assert_eq!(window.of_kind(SPINNER).len(), 2, "one beside Retry");

    // Offline, with a failure: the offline block, and Retry.
    window.reach(Reach::Offline);
    let _ = window.next();
    let [title, text] = window.labels()[..] else {
        panic!("a title and a line: {:?}", window.labels());
    };
    assert!(window.says(title, "Offline"));
    assert!(window.says(text, "It loads once the connection is back."));
    assert_eq!(window.of_kind(BUTTON).len(), 1, "Retry");

    // Stopped: the stopped block, the reason and Retry.
    window.reach(Reach::Stopped);
    let _ = window.next();
    let [title, reason] = window.labels()[..] else {
        panic!("a title and a reason: {:?}", window.labels());
    };
    assert!(window.says(title, "Not available"));
    assert!(window.says(reason, "the request timed out"));
    assert_eq!(window.of_kind(BUTTON).len(), 1, "Retry");

    // A first try while offline: the offline block at once, with no Retry.
    let mut window = Window::new(Show::Spinner);
    window.reach(Reach::Offline);
    let _ = window.begin();
    let [title, _] = window.labels()[..] else {
        panic!("a title and a line: {:?}", window.labels());
    };
    assert!(window.says(title, "Offline"));
    assert_eq!(window.of_kind(BUTTON), [], "nothing has failed");
    assert_eq!(window.of_kind(SPINNER).len(), 1, "no loading figure");

    // Skeleton rows in place of the spinner.
    let mut window = Window::new(Show::Rows);
    let _ = window.begin();
    assert_eq!(window.of_kind(SKELETON).len(), 1);
    assert_eq!(window.of_kind(SPINNER).len(), 1, "the status line's only");
}

/// C9-1 (the table with a value). The value whole, and one status line:
/// its words, its ink, and Retry only while a refresh has failed.
#[test]
fn with_a_value_each_state_has_its_line() {
    let mut window = Window::loaded(Show::Spinner);
    let status = window.status();
    let muted = window.ink(Token::Muted);
    let negative = window.ink(Tone::Negative.ink());
    let inks = |window: &Window| {
        let mut inks = window.text(status).1;
        inks.dedup();
        inks
    };
    assert!(window.says(status, "Updated 12:04"));
    assert_eq!(inks(&window), [muted]);
    assert_eq!(window.of_kind(BUTTON), [], "no Retry");
    assert_eq!(window.labels().len(), 6, "the items");
    // As tall as a key in its style, at the presenter's foot.
    let [_, top, _, bottom] = window.bounds(status);
    assert_eq!(bottom, PANEL);
    assert!(bottom - top >= 30.0, "the probe's key is at least 30");

    window.fail(Failure::TimedOut);
    assert!(window.says(status, "Could not refresh: the request timed out."));
    assert_eq!(inks(&window), [negative]);
    let [retry] = window.of_kind(BUTTON)[..] else {
        panic!("Retry");
    };
    let [_, y0, _, y1] = window.bounds(status);
    assert_eq!((y0, y1), (top, bottom), "Retry moves nothing");
    let [_, y0, _, y1] = window.bounds(retry);
    assert_eq!((y0, y1), (top, bottom), "Retry fills the line");
    let _ = window.begin();
    assert!(
        window.says(status, "Could not refresh: the request timed out."),
        "a retry keeps the failure"
    );
    assert_eq!(window.of_kind(BUTTON).len(), 1, "and Retry");
    let _ = window.settle(Ok(vec![0, 1, 2, 3, 4, 5]));
    assert_eq!(window.of_kind(BUTTON), [], "Retry goes with the failure");

    window.reach(Reach::Connecting);
    let _ = window.next();
    assert!(window.says(status, "Updated 12:04"), "not before a second");
    let _ = window.frame(window.now + S);
    assert!(window.says(status, "Reconnecting. Loaded at 12:04."));
    assert_eq!(inks(&window), [muted]);
    window.reach(Reach::Offline);
    let _ = window.next();
    assert!(window.says(status, "Offline. Loaded at 12:04."));
    window.reach(Reach::Stopped);
    let _ = window.next();
    assert!(window.says(status, "The service has stopped. Loaded at 12:04."));
    assert_eq!(inks(&window), [negative]);
    window.reach(Reach::Live);
    window.write(|page, marks| {
        page.updated_at.set(marks, String::new());
    });
    let _ = window.next();
    assert!(window.says(status, ""), "no time, no words");

    // An empty value: the empty view, with the same status line.
    window.answer(&[]);
    let [empty] = window.labels()[..] else {
        panic!("the empty view's title: {:?}", window.labels());
    };
    assert!(window.says(empty, "No items"));
    assert_eq!(window.status(), status);
}

/// C9-2. A refresh, a failure, a retry, a lost link and a stopped service
/// keep the content's nodes, its focus and its scroll.
#[test]
fn the_content_keeps_its_nodes_focus_and_scroll() {
    let mut window = Window::loaded(Show::Spinner);
    let field = window.of_kind(TEXT_FIELD)[0];
    let content = window
        .phases
        .nodes()
        .node(field)
        .and_then(|node| node.parent())
        .expect("the content's column");
    let nodes = window.under(content);
    {
        let mut lease = window.phases.lease();
        lease.focus(Some(field));
        ScrollState::set_offset(&mut lease, window.scroll, 0.0, 12.0);
    }
    // A program's focus lands at the next dispatch.
    let at = window.t0 + window.now;
    window.phases.dispatch(&mut window.pending, at);
    let _ = window.next();
    assert_eq!(window.phases.focused(), Some(field));
    let kept = |window: &mut Window, step: &str| {
        assert_eq!(window.under(content), nodes, "{step}: the same nodes");
        assert_eq!(window.phases.focused(), Some(field), "{step}: focus");
        let lease = window.phases.lease();
        let offset = ScrollState::get_offset(&lease, window.scroll);
        assert_eq!(offset, [0.0, 12.0], "{step}: scroll");
    };
    let _ = window.begin();
    kept(&mut window, "a refresh");
    let _ = window.settle(Ok(vec![0, 1, 2, 3, 4, 5]));
    kept(&mut window, "its answer");
    window.fail(Failure::TimedOut);
    kept(&mut window, "a failure");
    let _ = window.begin();
    kept(&mut window, "a retry");
    window.reach(Reach::Offline);
    let _ = window.next();
    let _ = window.frame(window.now + S);
    kept(&mut window, "offline");
    window.reach(Reach::Stopped);
    let _ = window.next();
    kept(&mut window, "stopped");
    window.reach(Reach::Live);
    let _ = window.settle(Ok(vec![0, 1, 2, 3, 4, 5]));
    kept(&mut window, "back");
}

/// C9-3 (M11). A refresh with an equal value: the frame of each change runs
/// one Build, the presenter's, and two Paints, the status line's and its
/// spinner's; the calling view builds nothing, nothing is laid out, and
/// nothing is mounted.
#[test]
fn a_refresh_with_an_equal_value_costs_one_build_and_two_paints() {
    let mut window = Window::loaded(Show::Spinner);
    let mounted = window.mounted();
    for _ in 0..3 {
        assert_eq!(window.begin(), [1, 0, 0, 2, 0], "it starts");
        assert_eq!(window.mounted(), mounted);
        assert_eq!(window.next(), [0; 5], "nothing between");
        assert_eq!(
            window.settle(Ok(vec![0, 1, 2, 3, 4, 5])),
            [1, 0, 0, 2, 0],
            "it answers"
        );
        assert_eq!(window.mounted(), mounted);
        assert_eq!(window.wake(), None);
    }
}

/// C9-4. A press on Retry shows its spinner in that frame, gives the key
/// its blocked look, and a second press does nothing; the next refresh
/// waits its 300 ms again.
#[test]
fn a_press_on_retry_shows_its_spinner_at_once() {
    let mut window = Window::loaded(Show::Spinner);
    window.fail(Failure::TimedOut);
    let [retry] = window.of_kind(BUTTON)[..] else {
        panic!("Retry");
    };
    let spinner = window.of_kind(SPINNER)[0];
    let _ = window.click(retry);
    assert_eq!(window.reloads(), 1);
    assert!(window.remote().is_pending());
    assert!(window.spins(spinner), "in the press's frame");
    let _ = window.click(retry);
    assert_eq!(window.reloads(), 1, "a second press does nothing");
    let _ = window.settle(Ok(vec![0, 1, 2]));
    assert!(!window.spins(spinner), "answered");
    assert_eq!(window.of_kind(BUTTON), [], "Retry goes");

    let _ = window.begin();
    let started = window.now;
    assert!(!window.spins(spinner), "an automatic refresh waits");
    assert_eq!(window.wake(), Some(started + 300 * MS));
    let _ = window.frame(started + 299 * MS);
    assert!(!window.spins(spinner));
    let _ = window.frame(started + 300 * MS);
    assert!(window.spins(spinner), "300 ms into it");
}

/// Retry runs the app's action from its own key, as a key does: an action
/// that acts on where it was run (a dialog's or a pop-up's guard) sees
/// the key's node, and its plain run never happens.
#[test]
fn retry_runs_the_apps_action_from_its_own_key() {
    let mut window = Window::loaded(Show::FromNode);
    window.fail(Failure::TimedOut);
    let [retry] = window.of_kind(BUTTON)[..] else {
        panic!("Retry");
    };
    let _ = window.click(retry);
    assert_eq!(window.reloads(), 1);
    let lease = window.phases.lease();
    let from = *lease.state(window.st).expect("the page").from.get(&lease);
    assert_eq!(from, Some(retry), "run from the key's node");
}

/// C9-5. Retry on a service that has stopped fails at once and says so:
/// the block's reason is the new failure's. kui-widgets cannot reach
/// kui-tokio, so the app here settles the request as `Call::start_or_fail`
/// does; kui-tokio's own test of it is `tests/call.rs`,
/// `a_server_that_has_gone_refuses_the_next_start_closed_changing_nothing`.
#[test]
fn retry_on_a_stopped_service_shows_the_failure() {
    let mut window = Window::new(Show::Stopped);
    window.fail(Failure::TimedOut);
    window.reach(Reach::Stopped);
    let _ = window.next();
    let [_, reason] = window.labels()[..] else {
        panic!("a title and a reason: {:?}", window.labels());
    };
    assert!(window.says(reason, "the request timed out"));
    let [retry] = window.of_kind(BUTTON)[..] else {
        panic!("Retry");
    };
    let _ = window.click(retry);
    assert_eq!(window.reloads(), 1);
    assert!(matches!(
        window.remote(),
        Remote::Failed {
            error: Failure::Closed,
            ..
        }
    ));
    let [_, reason] = window.labels()[..] else {
        panic!("a title and a reason: {:?}", window.labels());
    };
    assert!(window.says(reason, "the service has stopped"));
    assert_eq!(window.of_kind(BUTTON).len(), 1, "Retry stays");
}

/// C9-6. A request that fails and retries by itself ten times keeps its
/// error block in every frame: the same nodes, never a loading figure. Once
/// warm, a retry's frames allocate nothing and lay nothing out: the reason
/// is drawn from the remote, not built.
#[test]
fn a_failing_request_that_retries_keeps_its_error_block() {
    let mut window = Window::new(Show::Rows);
    window.fail(Failure::TimedOut);
    let block = window.labels();
    assert_eq!(block.len(), 2, "a title and a reason");
    let retry = window.of_kind(BUTTON);
    assert_eq!(retry.len(), 1);
    for round in 0..10 {
        for step in ["retries", "fails"] {
            let before = Snapshot::now();
            let made = if step == "retries" {
                window.begin()
            } else {
                window.settle(Err(Failure::TimedOut))
            };
            let allocs = Snapshot::now().since(before).allocs();
            if round > 0 {
                assert_eq!(allocs, 0, "{round}: it {step}");
            }
            assert_eq!(made[2], 0, "{round}: it {step}: nothing placed");
            for _ in 0..3 {
                assert_eq!(window.labels(), block, "{round}: it {step}");
                assert_eq!(window.of_kind(BUTTON), retry, "{round}: it {step}");
                assert_eq!(window.of_kind(SKELETON), [], "{round}: it {step}");
                let _ = window.next();
            }
        }
    }
}

/// C9-7. The link drops for 900 ms: the status line never changes. For
/// 1.1 s: it changes once, a second into the drop, and back once the link
/// is back; nothing is laid out again, and the line paints only when its
/// reach changes and when the second is up.
#[test]
fn a_short_drop_never_changes_the_line() {
    for (drop, changes, paints) in [(900 * MS, 0, 2), (1_100 * MS, 2, 3)] {
        let mut window = Window::loaded(Show::Spinner);
        let status = window.status();
        let shown = window.text(status);
        window.reach(Reach::Connecting);
        let from = window.now + REFRESH;
        let (mut last, mut changed, mut laid) = (shown.clone(), Vec::new(), 0);
        let mut painted = 0;
        let mut at = from;
        let mut back = false;
        while at < from + 3 * S {
            if !back && at >= from + drop {
                window.reach(Reach::Live);
                back = true;
            }
            let made = window.frame(at);
            laid += made[1] + made[2];
            painted += made[3];
            let now = window.text(status);
            if now != last {
                changed.push(at - from);
                last = now;
            }
            at += REFRESH;
        }
        assert_eq!(laid, 0, "{drop:?}: nothing laid out");
        assert_eq!(painted, paints, "{drop:?}: the line's Paints");
        assert_eq!(changed.len(), changes, "{drop:?}: {changed:?}");
        assert_eq!(last, shown, "{drop:?}: the line it had");
        if changes > 0 {
            assert!(
                changed[0] >= S && changed[0] < S + REFRESH,
                "a second in: {changed:?}"
            );
        }
        assert_eq!(window.wake(), None, "{drop:?}: no wake left");
    }
}

/// C9-8 (M12). The whole story with a scripted server, step by step: what
/// each step's frame runs, then 600 refreshes at rest that run nothing.
#[test]
fn the_whole_story_costs_what_it_says() {
    let mut window = Window::new(Show::Spinner);
    window.write(|page, marks| {
        page.updated_at.set(marks, "12:04".into());
    });
    let _ = window.next();
    let mut steps = Vec::new();
    // Each step: its name, its frame's Builds and Paints, and the change in
    // the nodes mounted.
    let mut step = |window: &mut Window, name: &'static str, run: fn(&mut Window) -> [u64; 5]| {
        let mounted = window.mounted();
        let made = run(window);
        let count = |n: usize| i64::try_from(n).expect("a few nodes");
        let change = count(window.mounted()) - count(mounted);
        steps.push((name, [made[0], made[3]], change));
    };
    step(&mut window, "first load starts", Window::begin);
    step(&mut window, "its answer", |w| w.settle(Ok(vec![0, 1, 2])));
    step(&mut window, "a refresh starts", Window::begin);
    step(&mut window, "its answer", |w| w.settle(Ok(vec![0, 1, 2])));
    step(&mut window, "a refresh starts", Window::begin);
    step(&mut window, "it fails", |w| {
        w.settle(Err(Failure::TimedOut))
    });
    step(&mut window, "Retry", |w| {
        let retry = w.of_kind(BUTTON)[0];
        w.click(retry)
    });
    step(&mut window, "its spinner turns", Window::next);
    step(&mut window, "its answer", |w| w.settle(Ok(vec![0, 1, 2])));
    step(&mut window, "the link is lost", |w| {
        w.reach(Reach::Offline);
        w.next()
    });
    step(&mut window, "a second later", |w| w.frame(w.now + S));
    step(&mut window, "the link is back", |w| {
        w.reach(Reach::Live);
        w.next()
    });
    assert_eq!(
        steps,
        // Builds are the presenter's view, when it runs, and one per node
        // mounted; a node removed costs none. Paints are the new nodes
        // that draw, and the nodes whose reads changed: the status line,
        // the spinners and Retry.
        [
            // The presenter, and the loading spinner in its centring box;
            // the spinner, the status line and its spinner read the remote.
            ("first load starts", [3, 3], 2),
            // The presenter and the content's nine first nodes (its column,
            // the field, the 40 pt box, the scroll's two, its column and
            // three labels), less the loading spinner and its box. Paints:
            // the field, the scroll's frame and port (they draw nothing
            // here), the three labels; the status line and its spinner.
            ("its answer", [10, 8], 7),
            // The presenter alone; the status line and its spinner.
            ("a refresh starts", [1, 2], 0),
            ("its answer", [1, 2], 0),
            ("a refresh starts", [1, 2], 0),
            // Retry is mounted; it, the line and the spinner paint.
            ("it fails", [2, 3], 1),
            // Retry takes the blocked look; its spinner shows at once.
            ("Retry", [1, 3], 0),
            ("its spinner turns", [0, 1], 0),
            // Retry goes: nothing paints in its place.
            ("its answer", [1, 2], -1),
            // The line alone, in Paint: held, then said, then back.
            ("the link is lost", [0, 1], 0),
            ("a second later", [0, 1], 0),
            ("the link is back", [0, 1], 0),
        ]
    );
    assert_eq!(window.wake(), None, "no wake at rest");
    for refresh in 0..600 {
        assert_eq!(window.next(), [0; 5], "refresh {refresh} at rest");
    }
}

/// C9-4, the key's look. While the request its press started is pending,
/// Retry has the blocked look; a press that settles at once (a stopped
/// service) leaves the key as any pressed key is. With a value (the status
/// line's Retry) and without (the block's).
#[test]
fn retry_looks_blocked_while_its_request_is_pending() {
    for loaded in [true, false] {
        let [mut pending, mut settled] = [Show::Spinner, Show::Stopped].map(|show| {
            let mut window = if loaded {
                Window::loaded(show)
            } else {
                Window::new(show)
            };
            window.fail(Failure::TimedOut);
            window
        });
        let a = pending.of_kind(BUTTON)[0];
        let b = settled.of_kind(BUTTON)[0];
        assert_eq!(
            pending.look(a),
            settled.look(b),
            "{loaded}: one look before"
        );
        let _ = pending.click(a);
        let _ = settled.click(b);
        for window in [&mut pending, &mut settled] {
            let _ = window.frame(window.now + 500 * MS);
        }
        assert!(pending.remote().is_pending(), "{loaded}");
        assert!(!settled.remote().is_pending(), "{loaded}");
        assert_ne!(pending.look(a), settled.look(b), "{loaded}: blocked");
    }
}

/// C9-4 with no value: a press on the block's Retry shows the spinner
/// beside it in the press's frame, and the block stays; an automatic retry
/// waits its 300 ms.
#[test]
fn a_press_on_the_blocks_retry_shows_its_spinner_at_once() {
    let mut window = Window::new(Show::Spinner);
    window.fail(Failure::TimedOut);
    let block = window.labels();
    let [retry] = window.of_kind(BUTTON)[..] else {
        panic!("Retry");
    };
    let beside = window.of_kind(SPINNER)[0];
    assert!(!window.spins(beside), "nothing pending");
    let _ = window.click(retry);
    assert!(window.remote().is_pending());
    assert!(window.spins(beside), "in the press's frame");
    assert_eq!(window.labels(), block, "the block stays");
    let _ = window.settle(Err(Failure::TimedOut));
    assert!(!window.spins(beside), "answered");

    let _ = window.begin();
    let started = window.now;
    assert!(!window.spins(beside), "an automatic retry waits");
    let _ = window.frame(started + 300 * MS);
    assert!(window.spins(beside), "300 ms into it");
}

/// A plain function as the view, the status line above it, the app's own
/// words and failure words; with no action, no Retry anywhere.
#[test]
fn a_plain_view_above_in_the_apps_words_has_no_retry() {
    let mut window = Window::new(Show::Plain);
    window.fail(Failure::App("the disk is full".into()));
    let [title, reason] = window.labels()[..] else {
        panic!("a title and a reason: {:?}", window.labels());
    };
    assert!(window.says(title, "Nothing loaded"));
    assert!(window.says(reason, "the app says the disk is full"));
    assert_eq!(window.of_kind(BUTTON), [], "no Retry without an action");
    assert_eq!(window.of_kind(SPINNER).len(), 1, "the status line's alone");

    window.answer(&[0, 1]);
    let [view] = window.of_kind(SKELETON)[..] else {
        panic!("the plain view");
    };
    let status = window.status();
    let [_, top, _, bottom] = window.bounds(status);
    assert_eq!(top, 0.0, "the line above");
    assert!(window.bounds(view)[1] >= bottom, "the view under it");
    window.fail(Failure::App("the disk is full".into()));
    assert!(window.says(status, "Refresh failed: the app says the disk is full."));
    assert_eq!(window.of_kind(BUTTON), [], "no Retry without an action");
}

/// No status line: none is mounted, nor its spinner or Retry.
#[test]
fn a_hidden_status_line_mounts_nothing() {
    let mut window = Window::loaded(Show::Hidden);
    assert_eq!(window.of_kind(STATUS), []);
    assert_eq!(window.of_kind(SPINNER), []);
    window.fail(Failure::TimedOut);
    assert_eq!(window.of_kind(BUTTON), [], "the app says it its own way");
    assert_eq!(window.labels().len(), 6, "the items stay");
}

/// `words` cut as a line of at most `bytes` bytes is: at a character,
/// ended with an ellipsis.
fn cut(words: &str, bytes: usize) -> String {
    let mut end = bytes - '\u{2026}'.len_utf8();
    while !words.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\u{2026}", &words[..end])
}

/// A failure of words that draw a glyph each and take no width: combining
/// marks on one letter, `marks` of them. Only a cut by bytes stops them.
fn stacked(marks: usize) -> String {
    format!("x{}", "\u{301}".repeat(marks))
}

/// A failure's words longer than the line's reserve are cut to it at a
/// character, with an ellipsis, though they would fit its width: the
/// line's Paint never draws past what its node reserved.
#[test]
fn a_long_failure_is_cut_to_the_lines_reserve() {
    let mut window = Window::loaded(Show::Spinner);
    let status = window.status();
    let error = stacked(150);
    let words = format!("Could not refresh: {error}.");
    let before = window.phases.paint_stats().over_reserve;
    window.fail(Failure::App(error));
    let after = window.phases.paint_stats().over_reserve;
    assert_eq!(after, before, "no Paint past its reserve");
    // The premise: uncut, the words draw more glyphs than the line
    // reserves, within its width.
    let whole = window.drawn(&words);
    let [left, _, right, _] = window.bounds(status);
    assert!(whole.len() > 96, "{} glyphs", whole.len());
    assert!(whole.last().expect("glyphs").0 < right - left, "they fit");
    assert!(window.says(status, &cut(&words, 96)));
}

/// A block's reason longer than its reserve is cut to it the same way.
#[test]
fn a_long_reason_is_cut_to_the_blocks_reserve() {
    let mut window = Window::new(Show::Spinner);
    let error = stacked(300);
    let before = window.phases.paint_stats().over_reserve;
    window.fail(Failure::App(error.clone()));
    let after = window.phases.paint_stats().over_reserve;
    assert_eq!(after, before, "no Paint past its reserve");
    let [_, reason] = window.labels()[..] else {
        panic!("a title and a reason: {:?}", window.labels());
    };
    let whole = window.drawn(&error);
    let [left, _, right, _] = window.bounds(reason);
    assert!(whole.len() > 256, "{} glyphs", whole.len());
    assert!(whole.last().expect("glyphs").0 <= right - left, "they fit");
    assert!(window.says(reason, &cut(&error, 256)));
}

/// A drop seen while a value showed is forgotten while there is none: a
/// drop after the value is back is held its whole second again.
#[test]
fn a_hold_is_forgotten_while_there_is_no_value() {
    let mut window = Window::loaded(Show::Spinner);
    let status = window.status();
    window.reach(Reach::Connecting);
    let _ = window.next();
    window.write(|page, marks| {
        page.items.set(marks, Remote::Idle);
    });
    let _ = window.next();
    window.reach(Reach::Live);
    let _ = window.frame(window.now + 2 * S);
    window.reach(Reach::Connecting);
    let _ = window.next();
    // The hold starts at the first Paint with a value.
    window.answer(&[0, 1]);
    let back = window.now;
    assert!(window.says(status, "Updated 12:04"), "held");
    let _ = window.frame(back + S);
    assert!(window.says(status, "Reconnecting. Loaded at 12:04."));
}

/// Idle, and with no value, the status line reads no reach: a link that
/// comes and goes paints nothing there and arms no wake.
#[test]
fn with_no_value_the_line_reads_no_reach() {
    let mut window = Window::new(Show::Spinner);
    for reach in [Reach::Connecting, Reach::Offline, Reach::Stale, Reach::Live] {
        window.reach(reach);
        assert_eq!(window.next(), [0; 5], "idle, {reach:?}");
        assert_eq!(window.wake(), None, "idle, {reach:?}");
    }
    // The offline block: the presenter reads the reach, the line does not,
    // and nothing waits.
    window.reach(Reach::Offline);
    let _ = window.begin();
    assert_eq!(window.wake(), None, "the offline block");
    let _ = window.frame(window.now + 2 * S);
    assert_eq!(window.wake(), None, "the offline block, later");
}

/// A press is remembered with its remote: the presenter given another
/// remote, whose request has the press's number, does not take it for the
/// press. Its key does not look blocked, and a press on it runs the app's
/// action.
#[test]
fn another_remotes_request_is_not_the_press() {
    let mut window = Window::loaded(Show::Spinner);
    window.fail(Failure::TimedOut);
    let retry = window.of_kind(BUTTON)[0];
    let _ = window.click(retry);
    let _ = window.frame(window.now + 500 * MS);
    let blocked = window.look(retry);
    let pressed = window.remote().pending().expect("Retry's request");
    assert_eq!(window.reloads(), 1);
    window.write(|page, marks| {
        page.others.edit(marks, |others| {
            others.begin(ReqId::new(1));
            others.finish(ReqId::new(1), Ok(vec![0, 1]));
            others.begin(ReqId::new(2));
            others.finish(ReqId::new(2), Err(Failure::TimedOut));
            others.begin(pressed);
        });
        page.switched.set(marks, true);
    });
    let _ = window.next();
    let _ = window.frame(window.now + 500 * MS);
    assert_eq!(window.of_kind(BUTTON), [retry], "the same key");
    assert_ne!(window.look(retry), blocked, "not the press's request");
    let _ = window.click(retry);
    assert_eq!(window.reloads(), 2, "a press runs the app's action");
}

/// A state put in the place of a removed one, its remote taking the
/// removed remote's source id and its call numbering from 1 again, has no
/// request taken for the press made on the removed one: its retry waits
/// its 300 ms, Retry does not look blocked, and a press runs the app's
/// action. The press's request is answered first: a spinner that stays on
/// across the swap keeps its wait (the spinner's rule), which is right.
#[test]
fn a_replaced_states_request_is_not_the_press() {
    let mut window = Window::new(Show::Lone);
    let gone = window.lone(None);
    window.write_lone(gone, |items| {
        items.begin(ReqId::new(1));
        let _ = items.finish(ReqId::new(1), Err(Failure::TimedOut));
    });
    let _ = window.next();
    let [retry] = window.of_kind(BUTTON)[..] else {
        panic!("Retry");
    };
    let _ = window.click(retry);
    assert_eq!(window.reloads(), 1);
    let _ = window.frame(window.now + 500 * MS);
    let blocked = window.look(retry);
    let freed = window.lone_src(gone);
    window.write_lone(gone, |items| {
        let _ = items.finish(ReqId::new(1), Err(Failure::TimedOut));
    });
    let _ = window.next();
    assert!(!window.spins(window.of_kind(SPINNER)[0]), "answered");

    let lone = window.lone(Some(gone));
    assert_eq!(
        window.lone_src(lone),
        freed,
        "the remote's source id is reused"
    );
    window.write_lone(lone, |items| {
        items.begin(ReqId::new(1));
        let _ = items.finish(ReqId::new(1), Err(Failure::TimedOut));
        items.begin(ReqId::new(1));
    });
    let _ = window.next();
    let started = window.now;
    assert_eq!(window.of_kind(BUTTON), [retry], "the same key");
    let spinner = window.of_kind(SPINNER)[0];
    assert!(!window.spins(spinner), "an automatic retry waits");
    let _ = window.frame(started + 500 * MS);
    assert!(window.spins(spinner), "500 ms into it");
    assert_ne!(window.look(retry), blocked, "not the press's request");
    let _ = window.click(retry);
    assert_eq!(window.reloads(), 2, "a press runs the app's action");
}

/// A request begun again under the number a press's request had, as an
/// app's new `Call` on the same cell numbers from 1 again, is not the
/// press's: its spinner waits as an automatic retry's does, the key does
/// not look blocked, and a press runs the app's action.
#[test]
fn a_request_begun_again_under_the_number_of_the_press_is_not_the_press() {
    let mut window = Window::new(Show::Lone);
    let lone = window.lone(None);
    window.write_lone(lone, |items| {
        items.begin(ReqId::new(1));
        let _ = items.finish(ReqId::new(1), Err(Failure::TimedOut));
    });
    let _ = window.next();
    let [retry] = window.of_kind(BUTTON)[..] else {
        panic!("Retry");
    };
    let _ = window.click(retry);
    assert_eq!(window.reloads(), 1);
    let _ = window.frame(window.now + 500 * MS);
    let blocked = window.look(retry);
    window.write_lone(lone, |items| {
        let _ = items.finish(ReqId::new(1), Err(Failure::TimedOut));
    });
    let _ = window.next();
    assert_ne!(window.look(retry), blocked, "answered");

    window.write_lone(lone, |items| items.begin(ReqId::new(1)));
    let _ = window.next();
    let started = window.now;
    let spinner = window.of_kind(SPINNER)[0];
    assert!(!window.spins(spinner), "an automatic retry waits");
    let _ = window.frame(started + 500 * MS);
    assert!(window.spins(spinner), "500 ms into it");
    assert_ne!(window.look(retry), blocked, "not the press's request");
    let _ = window.click(retry);
    assert_eq!(window.reloads(), 2, "a press runs the app's action");
    let _ = window.click(retry);
    assert_eq!(
        window.reloads(),
        2,
        "and the request it started over the automatic one is its own"
    );
}

/// An app's edit of the remote while the press's request is pending (here
/// a stale answer through a plain `edit`, which marks the cell and changes
/// nothing) ends the press's hold, as `Pressed` says: the key stops looking
/// blocked, a press runs the app's action again, and the spinner's delay is
/// 300 ms again. The spinner the press showed at once does not blink: it
/// is drawn at full strength in every frame through the change, within
/// the first 300 ms and after it (at full strength the brightest spoke is
/// at least 1 - 0.8 / 7 of the ink's alpha, whatever the turn; a figure
/// fading in starts from nothing).
#[test]
fn an_apps_edit_ends_the_press_and_its_spinner_stays() {
    // Two windows pressed alike; the app edits the first one's remote.
    let [mut edited, mut held] = [(); 2].map(|()| {
        let mut window = Window::loaded(Show::Spinner);
        window.fail(Failure::TimedOut);
        window
    });
    // Each window's own ids: a handle names its window's nodes only.
    let [retry, key] = [&edited, &held].map(|window| {
        let [retry] = window.of_kind(BUTTON)[..] else {
            panic!("Retry");
        };
        retry
    });
    let spinner = edited.of_kind(SPINNER)[0];
    let _ = edited.click(retry);
    let _ = held.click(key);
    let pressed = edited.now;
    let full = edited.brightest(spinner);
    assert!(full > 0, "in the press's frame");
    // A count of margin for the alphas' rounding.
    let at_full =
        |window: &Window| (u32::from(window.brightest(spinner)) + 1) * 100 >= u32::from(full) * 88;
    for window in [&mut edited, &mut held] {
        let _ = window.frame(pressed + 100 * MS);
    }
    assert!(at_full(&edited));
    assert_eq!(edited.look(retry), held.look(key));

    let req = edited.remote().pending().expect("the press's request");
    edited.write(|page, marks| {
        page.items.edit(marks, |items| {
            let stale = ReqId::new(req.get() - 1);
            assert!(!items.finish(stale, Err(Failure::TimedOut)), "stale");
        });
    });
    while edited.now < pressed + 700 * MS {
        let _ = edited.next();
        let _ = held.next();
        let after = edited.now - pressed;
        assert!(at_full(&edited), "{after:?} after the press");
    }
    assert_eq!(edited.remote().pending(), Some(req), "still pending");
    assert_eq!(held.remote().pending(), Some(req));
    assert_ne!(edited.look(retry), held.look(key), "the hold has ended");
    let _ = held.click(key);
    assert_eq!(held.reloads(), 1, "held: a press does nothing");
    let _ = edited.click(retry);
    assert_eq!(edited.reloads(), 2, "ended: a press runs the app's action");
}

/// A press whose action starts no request (the app's `try_start` refused
/// as busy while an automatic retry is pending) takes none for its own:
/// the automatic retry's spinner waits its 300 ms. A press once that has
/// settled starts a request, and its spinner shows at once.
#[test]
fn a_press_that_starts_no_request_takes_none_for_its_own() {
    let mut window = Window::new(Show::Busy);
    window.fail(Failure::TimedOut);
    let [retry] = window.of_kind(BUTTON)[..] else {
        panic!("Retry");
    };
    let spinner = window.of_kind(SPINNER)[0];
    let _ = window.begin();
    let started = window.now;
    let _ = window.click(retry);
    assert_eq!(window.reloads(), 1, "the press ran the app's action");
    assert_eq!(
        window.remote().pending(),
        Some(ReqId::new(2)),
        "which started nothing"
    );
    assert!(
        !window.spins(spinner),
        "the automatic retry's spinner waits"
    );
    let _ = window.frame(started + 500 * MS);
    assert!(window.spins(spinner), "500 ms into it");
    let _ = window.settle(Err(Failure::TimedOut));
    assert!(!window.spins(spinner), "settled");
    let _ = window.click(retry);
    assert_eq!(window.remote().pending(), Some(ReqId::new(3)));
    assert!(window.spins(spinner), "the press's own: at once");
}

/// A Request without the app's action shows no Retry key and owns no
/// state for its press; one with it owns that one state.
#[test]
fn a_request_without_retry_owns_no_state() {
    let [mut with, mut without] = [Show::Spinner, Show::NoRetry].map(Window::new);
    assert_eq!(
        with.phases.state_count(),
        without.phases.state_count() + 1,
        "the press's state alone"
    );
    for window in [&mut with, &mut without] {
        window.fail(Failure::TimedOut);
    }
    assert_eq!(with.of_kind(BUTTON).len(), 1, "Retry");
    assert!(without.of_kind(BUTTON).is_empty(), "no Retry");
}

/// A reach read through a lens on a `Latest` cell, as a link's state is:
/// with a value, a store is read in Paint and said on the line after its
/// hold; with none, the offline block takes the content's place, and a
/// store alone takes it away.
#[test]
fn a_reach_in_a_latest_cell_is_read() {
    let mut window = Window::loaded(Show::Latest);
    let status = window.status();
    assert!(window.says(status, "Updated 12:04"));
    assert!(window.link_tx.store(ReachWord(Reach::Offline)));
    let made = window.next();
    assert_eq!(made[0], 0, "no Build: the line reads it in Paint");
    assert!(window.says(status, "Updated 12:04"), "not before a second");
    let _ = window.frame(window.now + S);
    assert!(window.says(status, "Offline. Loaded at 12:04."));
    assert!(window.link_tx.store(ReachWord(Reach::Live)));
    let _ = window.next();
    assert!(window.says(status, "Updated 12:04"));

    let mut window = Window::new(Show::Latest);
    assert!(window.link_tx.store(ReachWord(Reach::Offline)));
    let _ = window.begin();
    let [title, _] = window.labels()[..] else {
        panic!("a title and a line: {:?}", window.labels());
    };
    assert!(window.says(title, "Offline"));
    assert!(window.link_tx.store(ReachWord(Reach::Live)));
    let _ = window.next();
    assert!(window.labels().is_empty(), "loading: {:?}", window.labels());
}

/// A hold begun on one link starts again on another: the presenter given
/// another link 900 ms into a drop says the drop a second after it got it.
#[test]
fn a_hold_starts_again_on_another_link() {
    let mut window = Window::loaded(Show::Spinner);
    let status = window.status();
    window.reach(Reach::Connecting);
    let _ = window.next();
    let from = window.now;
    let _ = window.frame(from + 900 * MS);
    window.write(|page, marks| {
        page.others.edit(marks, |others| {
            others.begin(ReqId::new(1));
            others.finish(ReqId::new(1), Ok(vec![0, 1]));
        });
        page.other_link.set(marks, Reach::Connecting);
        page.switched.set(marks, true);
    });
    let _ = window.next();
    let switched = window.now;
    let _ = window.frame(from + 1_500 * MS);
    assert!(window.says(status, "Updated 12:04"), "held on the new link");
    let _ = window.frame(switched + S);
    assert!(window.says(status, "Reconnecting. Loaded at 12:04."));
}

/// An app that numbers its requests from 0: no press yet, so its first
/// request waits its 300 ms.
#[test]
fn a_request_numbered_zero_is_not_a_press() {
    let mut window = Window::new(Show::Spinner);
    window.write(|page, marks| {
        page.items.edit(marks, |items| items.begin(ReqId::new(0)));
    });
    let _ = window.next();
    let started = window.now;
    let spinner = window.of_kind(SPINNER)[0];
    assert!(!window.spins(spinner), "it waits");
    let _ = window.frame(started + 300 * MS);
    assert!(window.spins(spinner), "300 ms into it");
}

/// A block's reason is drawn in the muted ink, as an empty view's line is.
#[test]
fn the_blocks_reason_is_muted() {
    let mut window = Window::new(Show::Spinner);
    window.fail(Failure::TimedOut);
    let [_, reason] = window.labels()[..] else {
        panic!("a title and a reason: {:?}", window.labels());
    };
    let inks = window.text(reason).1;
    let muted = window.ink(Token::Muted);
    assert!(!inks.is_empty());
    assert!(inks.iter().all(|&ink| ink == muted), "{inks:?}");
}

/// Before any request the app's own idle view stands in the content's
/// place; a request started takes it away.
#[test]
fn before_any_request_the_apps_idle_view_shows() {
    let mut window = Window::new(Show::Hidden);
    let [idle] = window.labels()[..] else {
        panic!("the idle view's words: {:?}", window.labels());
    };
    assert!(window.says(idle, "Nothing asked yet"));
    let _ = window.begin();
    assert_eq!(window.labels(), [], "loading: a spinner, no words");
}

/// A stopped service is told at once, never held: from a live link, and
/// from a drop still in its hold.
#[test]
fn a_stopped_service_is_told_at_once() {
    for before in [Reach::Live, Reach::Connecting] {
        let mut window = Window::loaded(Show::Spinner);
        let status = window.status();
        window.reach(before);
        let _ = window.next();
        let _ = window.frame(window.now + 200 * MS);
        window.reach(Reach::Stopped);
        let _ = window.next();
        let said = window.says(status, "The service has stopped. Loaded at 12:04.");
        assert!(said, "{before:?}");
    }
}

/// While the line tells a failure it reads no time: a new time paints
/// nothing there.
#[test]
fn a_failed_line_reads_no_time() {
    let mut window = Window::loaded(Show::Spinner);
    window.fail(Failure::TimedOut);
    let _ = window.next();
    window.write(|page, marks| {
        page.updated_at.set(marks, "12:05".into());
    });
    assert_eq!(window.next(), [0; 5]);
}
