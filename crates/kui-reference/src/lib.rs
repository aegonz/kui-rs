//! KUI's reference app (`RA0`, M1 "first app"): written purely on the public
//! app authoring surface through a single import (`use kui::prelude::*;`), with
//! `kui` as its sole KUI dependency (`crates/kui-core/tests/dependency_gate.rs`).
//!
//! Screen contents (`2026-11-21-plan-amendment.md` §5):
//! - One resizable window on the Dark Titanium / Persimmon / Soft Rubber theme
//!   with zero looping animations so idle draws zero frames;
//! - A counter section (`Increment` button + fixed-width readout label);
//! - A two-field Latin single-line form (`Symbol` and `Note` `TextField`s with
//!   typing, Backspace/Delete, arrows, Home/End, `Cmd+A`, Shift-selection, and
//!   Enter submit) + a primary `Submit` button and status readout;
//! - A clipped scrolling list of `1,000` keyed row components (`ListRow`)
//!   driven by wheel and trackpad momentum (`Scroll`);
//! - `Tab` / `Shift+Tab` focus traversal across Increment -> Symbol -> Note ->
//!   Submit.

use std::sync::{Arc, OnceLock};

use kui::prelude::*;

/// The deck: the window's ground, under every widget (w-design §6's
/// elevation 0).
///
/// The dark `--kui-bg` of the design prototype, `#14161a`.
pub const DECK: Color = Color::rgb(0x14, 0x16, 0x1a);

/// Number of keyed label rows inside the scrolling list.
pub const LIST_COUNT: usize = 1_000;

/// Pre-reserved UTF-8 byte capacity per form [`TextField`] so steady typing
/// does not reallocate.
pub const FIELD_CAPACITY: usize = 256;

/// Default window content size in logical points.
pub const WINDOW_SIZE: Size = Size::new(1280.0, 800.0);

/// Initial readout shown before the form has been submitted.
const INITIAL_SUBMITTED: &str = "No submissions yet";

/// Declared text styles shared by [`Reference`] and its child components.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AppStyles {
    /// Section and screen heading (18 pt bold, single line).
    pub heading: StyleId,
    /// Primary control, list row, and text-field body style (14 pt, single
    /// line, non-ellipsized so [`TextField`] clips horizontally cleanly).
    pub body: StyleId,
    /// Prominent live counter readout (16 pt bold, single line).
    pub value: StyleId,
    /// Panel captions and form labels (12 pt, single line).
    pub caption: StyleId,
}

impl AppStyles {
    /// Declare all styles needed by [`Reference`] into `styles`.
    #[must_use]
    pub fn declare(styles: &mut DeclaredStyles) -> Self {
        let heading = styles.declare(&TextStyle::default().font_size(18.0).bold().max_lines(1));
        let body = styles.declare(&TextStyle::default().font_size(14.0).max_lines(1));
        let value = styles.declare(&TextStyle::default().font_size(16.0).bold().max_lines(1));
        let caption = styles.declare(&TextStyle::default().font_size(12.0).max_lines(1));
        Self {
            heading,
            body,
            value,
            caption,
        }
    }
}

state! {
    /// Window-scoped model state for the M1 reference app (`RA0`).
    ///
    /// Formatted counter and submission readouts live in inline fixed-capacity
    /// [`InlineText`] cells so steady clicks and submits allocate zero heap
    /// bytes.
    pub struct AppState {
        /// Counter value incremented by the counter button.
        pub count: Local<u32>,
        /// Stack-formatted counter label readout (`"Count: N"`).
        pub count_text: Local<InlineText<32>>,
        /// First Latin single-line form field (`Symbol`).
        pub symbol: FieldState,
        /// Second Latin single-line form field (`Note`).
        pub note: FieldState,
        /// Total number of form submissions completed.
        pub submissions: Local<u32>,
        /// Stack-formatted last submission readout (`"#N: SYM / NOTE"`).
        pub last_submitted: Local<InlineText<96>>,
    }
}

/// Window-scoped state handles installed by [`setup`] or [`setup_snapshot`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AppHandles {
    /// Counter and form state.
    pub app: StateId<AppState>,
    /// 1,000-label list scroll offset state.
    pub scroll: StateId<ScrollState>,
}

/// Complete plain snapshot of the M1 app's model and scroll state, used to
/// seed a fresh window for incremental-equals-fresh checks.
#[derive(Debug, Clone, PartialEq)]
pub struct AppSnapshot {
    /// Current counter value.
    pub count: u32,
    /// Current `Symbol` field value (text, selection, and horizontal scroll).
    pub symbol: FieldValue,
    /// Current `Note` field value (text, selection, and horizontal scroll).
    pub note: FieldValue,
    /// Number of completed submissions.
    pub submissions: u32,
    /// Displayed submission summary text.
    pub last_submitted: InlineText<96>,
    /// Current scroll offset `[x, y]` of the 1,000-label list in logical points.
    pub scroll_offset: [f32; 2],
}

/// Format the counter readout on the stack (`0` heap allocations).
#[must_use]
pub fn format_count(count: u32) -> InlineText<32> {
    InlineText::format_truncating(format_args!("Count: {count}"))
}

/// Format a submission readout on the stack (`0` heap allocations).
#[must_use]
pub fn format_submitted(submissions: u32, symbol: &str, note: &str) -> InlineText<96> {
    let sym = if symbol.is_empty() { "-" } else { symbol };
    let note_str = if note.is_empty() { "-" } else { note };
    InlineText::format_truncating(format_args!("#{submissions}: {sym} / {note_str}"))
}

fn increment(cx: &mut ActionCx<'_>, st: StateId<AppState>, (): (), (): ()) {
    let _ = cx.update(st, |app, marks| {
        let next = app.count.edit(marks, |n| {
            *n = n.wrapping_add(1);
            *n
        });
        let _ = app.count_text.set(marks, format_count(next));
    });
}

fn submit(cx: &mut ActionCx<'_>, st: StateId<AppState>, (): (), (): ()) {
    let _ = cx.update(st, |app, marks| {
        let sym: InlineText<32> = app.symbol.edit(marks, |v| {
            let captured = InlineText::from_str_truncating(v.text());
            let _ = v.clear();
            captured
        });
        let note: InlineText<48> = app.note.edit(marks, |v| {
            let captured = InlineText::from_str_truncating(v.text());
            let _ = v.clear();
            captured
        });
        let next = app.submissions.edit(marks, |n| {
            *n = n.wrapping_add(1);
            *n
        });
        let _ = app
            .last_submitted
            .set(marks, format_submitted(next, sym.as_str(), note.as_str()));
    });
}

/// Shared immutable labels for the 1,000 list rows, built once per process so
/// warm builds copy a shared handle with zero heap allocations.
fn row_label(index: usize) -> Text {
    static LABELS: OnceLock<Box<[Text]>> = OnceLock::new();
    let table = LABELS.get_or_init(|| {
        (0..LIST_COUNT)
            .map(|i| Text::shared(format!("Row {i:04} - Telemetry feed")))
            .collect::<Vec<_>>()
            .into_boxed_slice()
    });
    table[index].share()
}

/// The top-level M1 reference screen component.
///
/// Reads no mutable cell in [`Component::view`], so counter clicks, typing,
/// submissions, and scrolling trigger zero top-level rebuilds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reference {
    /// Installed state handles (populated by [`setup`] before frame 1).
    pub handles: Option<AppHandles>,
    /// Declared styles from [`options_with_fonts`] or [`options_system`].
    pub styles: AppStyles,
}

impl Reference {
    /// Construct a [`Reference`] screen wired to `styles` (handles are attached
    /// by [`setup`] before the first frame).
    #[must_use]
    pub const fn new(styles: AppStyles) -> Self {
        Self {
            handles: None,
            styles,
        }
    }
}

impl Component for Reference {
    fn view(&self, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        let Some(handles) = self.handles else {
            return;
        };
        let styles = self.styles;
        ui.surface(Surface::deck().padding(EdgeInsets::all(16.0)), |ui| {
            ui.column(Flex::column().gap(14.0).cross(Cross::Stretch), |ui| {
                ui.add(Label::text("KUI Reference - M1", styles.heading));
                ui.add(Divider::horizontal());
                ui.flex(1)
                    .row(Flex::row().gap(16.0).cross(Cross::Stretch), |ui| {
                        ui.sized(SizedBox::width(360.0), |ui| {
                            ui.column(Flex::column().gap(12.0).cross(Cross::Stretch), |ui| {
                                ui.add(CounterPanel {
                                    app: handles.app,
                                    styles,
                                });
                                ui.add(FormPanel {
                                    app: handles.app,
                                    styles,
                                });
                            });
                        });
                        ui.flex(1).add(ListPanel {
                            scroll: handles.scroll,
                            styles,
                        });
                    });
            });
        });
    }
}

/// Counter panel: an `Increment` button beside a fixed-box live counter
/// readout (ADR-027 size boundary so digit width changes never relayout the
/// parent column).
#[derive(Clone, Copy, PartialEq, Eq)]
struct CounterPanel {
    app: StateId<AppState>,
    styles: AppStyles,
}

impl Component for CounterPanel {
    fn view(&self, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        let styles = self.styles;
        let inc = Action::new(self.app, (), increment);
        ui.surface(Surface::raised().padding(EdgeInsets::all(14.0)), |ui| {
            ui.column(
                Flex::column()
                    .gap(10.0)
                    .main_size(MainSize::Min)
                    .cross(Cross::Stretch),
                |ui| {
                    ui.add(Label::text("Counter", styles.caption).ink(Token::Muted));
                    ui.row(
                        Flex::row()
                            .gap(12.0)
                            .main_size(MainSize::Min)
                            .cross(Cross::Center),
                        |ui| {
                            ui.add(Button::labeled("Increment", styles.body, inc));
                            ui.sized(SizedBox::fixed(Size::new(160.0, 26.0)), |ui| {
                                ui.add(
                                    Label::of(self.app, |s| &s.count_text, styles.value)
                                        .align(Align2::LEFT_CENTER),
                                );
                            });
                        },
                    );
                },
            );
        });
    }
}

/// Two-field Latin single-line form panel with primary `Submit` button and
/// fixed-height submission readout.
#[derive(Clone, Copy, PartialEq, Eq)]
struct FormPanel {
    app: StateId<AppState>,
    styles: AppStyles,
}

impl Component for FormPanel {
    fn view(&self, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        const FORM_COLUMNS: [Track; 2] = [Track::Fixed(64.0), Track::Fraction(1)];
        let styles = self.styles;
        let on_submit = Action::new(self.app, (), submit);
        ui.surface(Surface::raised().padding(EdgeInsets::all(14.0)), |ui| {
            ui.column(
                Flex::column()
                    .gap(10.0)
                    .main_size(MainSize::Min)
                    .cross(Cross::Stretch),
                |ui| {
                    ui.add(Label::text("Order Form", styles.caption).ink(Token::Muted));
                    ui.grid(GridLayout::new(&FORM_COLUMNS).gap(10.0), |ui| {
                        ui.add(Label::text("Symbol", styles.caption).ink(Token::Muted));
                        ui.add(
                            TextField::of(self.app, |s| &s.symbol, |s| &mut s.symbol, styles.body)
                                .placeholder("AAPL")
                                .width(220.0)
                                .on_submit(on_submit),
                        );
                        ui.add(Label::text("Note", styles.caption).ink(Token::Muted));
                        ui.add(
                            TextField::of(self.app, |s| &s.note, |s| &mut s.note, styles.body)
                                .placeholder("Limit order")
                                .width(220.0)
                                .on_submit(on_submit),
                        );
                    });
                    ui.add(Spacer::height(2.0));
                    ui.row(Flex::row().gap(12.0).cross(Cross::Center), |ui| {
                        ui.add(Button::labeled("Submit", styles.body, on_submit).primary());
                        ui.flex(1).sized(SizedBox::height(20.0), |ui| {
                            ui.add(
                                Label::of(self.app, |s| &s.last_submitted, styles.caption)
                                    .ink(Token::Muted)
                                    .align(Align2::LEFT_CENTER),
                            );
                        });
                    });
                },
            );
        });
    }
}

/// Right-hand panel housing the clipped scrolling list of [`LIST_COUNT`] keyed
/// [`ListRow`] components inside a recessed [`Elevation::Bay`] viewport.
#[derive(Clone, Copy, PartialEq, Eq)]
struct ListPanel {
    scroll: StateId<ScrollState>,
    styles: AppStyles,
}

impl Component for ListPanel {
    fn view(&self, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        let styles = self.styles;
        ui.surface(Surface::raised().padding(EdgeInsets::all(14.0)), |ui| {
            ui.column(Flex::column().gap(10.0).cross(Cross::Stretch), |ui| {
                ui.add(Label::text("Labels (1,000)", styles.caption).ink(Token::Muted));
                ui.flex(1)
                    .scroll(Scroll::new(self.scroll).chassis(Elevation::Bay), |ui| {
                        ui.padding(EdgeInsets::symmetric(10.0, 8.0), |ui| {
                            ui.column(
                                Flex::column()
                                    .gap(4.0)
                                    .main_size(MainSize::Min)
                                    .cross(Cross::Stretch),
                                |ui| {
                                    for i in 0..LIST_COUNT {
                                        #[expect(
                                            clippy::cast_possible_truncation,
                                            reason = "LIST_COUNT is 1_000, well within u32"
                                        )]
                                        let index = i as u32;
                                        ui.key(i as u64).add(ListRow {
                                            index,
                                            style: styles.body,
                                        });
                                    }
                                },
                            );
                        });
                    });
            });
        });
    }
}

/// One keyed row in the 1,000-label list (`w-design.md:94`: list rows are
/// components so equal rows skip whole on rebuilds).
#[derive(Clone, Copy, PartialEq, Eq)]
struct ListRow {
    index: u32,
    style: StyleId,
}

impl Component for ListRow {
    fn view(&self, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        ui.add(Label::text(row_label(self.index as usize), self.style));
    }
}

/// Wrap [`Reference`] in the window [`Root`] body.
#[must_use]
pub const fn root(styles: AppStyles) -> Root<Reference> {
    Root::new(Reference::new(styles))
}

/// Install the M1 theme (Dark Titanium / Persimmon / Soft Rubber) and initial
/// window-scoped [`AppState`] + [`ScrollState`] on `window` before frame 1.
///
/// # Panics
///
/// When `window`'s root body is not [`Root<Reference>`].
pub fn setup(window: &mut CoreWindow) -> AppHandles {
    setup_with_state(window, None)
}

/// Install the M1 theme and populate `window` from `snap`, for building a fresh
/// window that matches an incremental window's exact model state.
///
/// # Panics
///
/// When `window`'s root body is not [`Root<Reference>`].
pub fn setup_snapshot(window: &mut CoreWindow, snap: &AppSnapshot) -> AppHandles {
    setup_with_state(window, Some(snap))
}

fn setup_with_state(window: &mut CoreWindow, snap: Option<&AppSnapshot>) -> AppHandles {
    let mut lease = window.lease();
    let themes =
        Theme::new(Scheme::DARK_TITANIUM, Palette::PERSIMMON, Feel::RUBBER).install(&mut lease);
    assert!(Root::<Reference>::set_look(&mut lease, themes.look()));
    let app = lease.insert_state(|cx| AppState {
        count: cx.local(snap.map_or(0, |s| s.count)),
        count_text: cx.local(format_count(snap.map_or(0, |s| s.count))),
        symbol: FieldState::with_capacity(cx, FIELD_CAPACITY),
        note: FieldState::with_capacity(cx, FIELD_CAPACITY),
        submissions: cx.local(snap.map_or(0, |s| s.submissions)),
        last_submitted: cx.local(snap.map_or_else(
            || InlineText::from_str_truncating(INITIAL_SUBMITTED),
            |s| s.last_submitted,
        )),
    });
    if let Some(s) = snap {
        let _ = lease.update(app, |st, marks| {
            st.symbol.edit(marks, |v| *v = s.symbol.clone());
            st.note.edit(marks, |v| *v = s.note.clone());
        });
    }
    let scroll = match snap {
        Some(s) => {
            lease.insert_state(|cx| ScrollState::at(cx, s.scroll_offset[0], s.scroll_offset[1]))
        }
        None => lease.insert_state(ScrollState::new),
    };
    let handles = AppHandles { app, scroll };
    let root_id = lease.root();
    lease
        .body_mut::<Root<Reference>>(root_id)
        .expect("window root is Root<Reference>")
        .component
        .handles = Some(handles);
    handles
}

/// Read the complete model and scroll snapshot from `window`.
///
/// # Panics
///
/// When `handles.app` is no longer live in `window`.
#[must_use]
pub fn snapshot(window: &mut CoreWindow, handles: AppHandles) -> AppSnapshot {
    let lease = window.lease();
    let app = lease.state(handles.app).expect("AppState installed");
    AppSnapshot {
        count: *app.count.get(&lease),
        symbol: app.symbol.get(&lease).clone(),
        note: app.note.get(&lease).clone(),
        submissions: *app.submissions.get(&lease),
        last_submitted: *app.last_submitted.get(&lease),
        scroll_offset: ScrollState::get_offset(&lease, handles.scroll),
    }
}

/// Build [`WindowOptions`] and [`AppStyles`] backed by an explicit
/// [`FontLibrary`] (bundled IBM Plex Sans in headless tests, or curated system
/// fonts via [`options_system`]).
#[must_use]
pub fn options_with_fonts(fonts: Arc<FontLibrary>) -> (WindowOptions, AppStyles) {
    let mut declared = DeclaredStyles::new();
    let styles = AppStyles::declare(&mut declared);
    let config = Config::default().with_text(TextConfig::new(fonts, declared));
    let mut options = WindowOptions {
        title: "KUI reference".to_owned(),
        size: WINDOW_SIZE,
        resizable: true,
        config,
        background: DECK,
        ..WindowOptions::default()
    };
    let clear = &mut options.renderer.clear;
    (clear.r, clear.g, clear.b, clear.a) =
        PaletteEntry::from_color(DECK).rgba.map(f64::from).into();
    (options, styles)
}

/// Build [`WindowOptions`] and [`AppStyles`] backed by the process-cached
/// curated host font library (`SystemFonts::Curated`).
#[must_use]
pub fn options_system() -> (WindowOptions, AppStyles) {
    static SYSTEM_FONTS: OnceLock<Arc<FontLibrary>> = OnceLock::new();
    let fonts = SYSTEM_FONTS.get_or_init(|| {
        Arc::new(
            FontLibraryBuilder::default()
                .system_fonts(SystemFonts::Curated)
                .build(),
        )
    });
    options_with_fonts(Arc::clone(fonts))
}

/// The window the app opens: its title, resizable 1280×800 size in points,
/// curated system fonts, and the deck as both its layer's background and its
/// renderer's clear.
#[must_use]
pub fn options() -> WindowOptions {
    options_system().0
}
