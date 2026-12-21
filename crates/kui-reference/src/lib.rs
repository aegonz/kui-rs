//! KUI's reference app (`RA0`, M1 "first app"): written purely on the public
//! app authoring surface (`use kui::prelude::*;`), with `kui` as its sole KUI
//! dependency (`crates/kui-core/tests/dependency_gate.rs`). Its whole bootstrap is
//! [`app`]: the window, its theme and its styles in one `kui::App`, which
//! also gives the window its background, its clear colour and the deck under
//! the view.
//!
//! Screen contents:
//! - One resizable window on the Dark Titanium / Persimmon / Soft Rubber theme
//!   with zero looping animations so idle draws zero frames;
//! - A counter section (`Increment` button + fixed-width readout label);
//! - A two-field Latin single-line form (`Name` and `Note` `TextField`s with
//!   typing, Backspace/Delete, arrows, Home/End, `Cmd+A`, Shift-selection, and
//!   Enter submit) + a primary `Submit` button and status readout;
//! - A clipped scrolling list of `1,000` keyed row components (`ListRow`)
//!   driven by wheel and trackpad momentum (`Scroll`);
//! - `Tab` / `Shift+Tab` focus traversal across Increment -> Name -> Note ->
//!   Submit.
//!
//! What it keeps across launches ([`run`]): its window's place and size
//! (the facade's `persist` session, with no line of its own), and in its
//! own store ([`Keep`], `reference.json` in its data folder) the counter
//! and the two fields' text. The submissions start over at each launch.
//! A run that keeps no session (`KUI_SESSION=off`, as measuring runs set)
//! keeps none of these either: it opens at the defaults and writes nothing.
//! They are written as the window closes, so a crash or a force quit loses
//! that run's changes.
//!
//! [`monitor`] is a second screen: a system-monitor dashboard whose tile kinds
//! switch tiers as the window resizes (`cargo run -p kui-reference --example
//! dashboard`).

pub mod monitor;

use std::path::Path;
use std::sync::{Arc, OnceLock};

use kui::app::{LastLaunch, LaunchCx};
use kui::persist::{OpenError, Persisted, Store, StoreOptions};
use kui::prelude::*;
use serde::{Deserialize, Serialize};

/// The window's theme: Dark Titanium chrome, Persimmon accent, Soft Rubber feel.
pub const THEME: Theme = kui::theme_rubber::THEME;

/// Number of keyed label rows inside the scrolling list.
pub const LIST_COUNT: u32 = 1_000;

/// Pre-reserved UTF-8 byte capacity per form [`TextField`] so steady typing
/// does not reallocate.
pub const FIELD_CAPACITY: usize = 256;

/// Default window content size in logical points.
pub const WINDOW_SIZE: Size = Size::new(1280.0, 800.0);

/// Initial readout shown before the form has been submitted.
pub const INITIAL_SUBMITTED: &str = "No submissions yet";

/// Declared text styles shared by [`Reference`] and its child components.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AppStyles {
    /// Section and screen heading (18 pt bold, single line).
    pub heading: StyleId,
    /// Primary control and list row style (14 pt, single line).
    pub body: StyleId,
    /// Prominent live counter readout (16 pt bold, single line).
    pub value: StyleId,
    /// Panel captions and form labels (12 pt, single line).
    pub caption: StyleId,
    /// The text fields' style: [`Self::body`]'s size on one line that is
    /// never cut, [`TextOverflow::Visible`], as a [`TextField`] needs (it
    /// scrolls its line).
    pub field: StyleId,
}

impl AppStyles {
    /// The styles' ids: style `i` of [`Self::styles`] is `App::style_id(i)`.
    pub const IDS: Self = Self {
        heading: App::style_id(0),
        body: App::style_id(1),
        value: App::style_id(2),
        caption: App::style_id(3),
        field: App::style_id(4),
    };

    /// The styles [`app`] declares, in the order of [`Self::IDS`].
    #[must_use]
    pub fn styles() -> [TextStyle; 5] {
        let body = TextStyle::default().font_size(14.0).max_lines(1);
        [
            TextStyle::default().font_size(18.0).bold().max_lines(1),
            body,
            TextStyle::default().font_size(16.0).bold().max_lines(1),
            TextStyle::default().font_size(12.0).max_lines(1),
            body.overflow(TextOverflow::Visible),
        ]
    }
}

/// The reference window: [`THEME`], its title, [`WINDOW_SIZE`], resizable,
/// and [`AppStyles`]. `main` runs it; the headless tests open its options
/// ([`App::options`]) with the bundled font.
pub fn app() -> App {
    App::new(THEME)
        .title("KUI reference")
        .size(WINDOW_SIZE.width, WINDOW_SIZE.height)
        .resizable(true)
        .styles(&AppStyles::styles())
}

/// Run the reference app until its window closes: [`app`]'s window, its
/// root [`Reference::keeping`] over the app's scope, [`Keep`] (`main`).
///
/// The scope comes from `kui::app::run_scoped`, as the facade has no
/// scoped run of its own yet (B2f's `Setup::scope()`); the window and its
/// session are [`App::run`]'s.
///
/// # Errors
///
/// As [`App::run`]'s.
pub fn run() -> Result<(), RunError> {
    let app = app();
    kui::app::run_scoped(
        app.options(),
        Keep::open,
        move |cx, keep| app.setup(cx, |setup| Reference::keeping(setup, keep)),
        |_, _| {},
    )
}

/// What the reference app keeps across launches, in `reference.json` in
/// its data folder: the counter and the two fields' text.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Kept {
    /// The counter's value.
    pub count: u32,
    /// The `Name` field's text.
    pub name: String,
    /// The `Note` field's text.
    pub note: String,
}

impl Persisted for Kept {
    const NAME: &'static str = "reference";
    const VERSION: u32 = 1;
}

/// The reference app's scope: the store of what it keeps ([`Kept`]), when
/// the run keeps anything.
#[derive(Debug)]
pub struct Keep {
    store: Option<Store<Kept>>,
}

impl Keep {
    /// The scope's closure ([`run`]): [`Self::open_in`] with the run's
    /// session and the app's data folder.
    pub fn open(cx: &mut LaunchCx<'_>) -> Self {
        Self::open_in(cx.last_launch(), cx.identity().data_dir())
    }

    /// The store in `dir`, unless the run keeps no session or there is no
    /// `dir`. A run that restores no window restores none of the app's
    /// state either, so a measuring run opens the same screen every time
    /// and writes nothing.
    ///
    /// - `last` is [`LastLaunch::Off`] when the run keeps no session:
    ///   kui-app's `session` feature is off, the window's session is
    ///   `None`, `KUI_SESSION=off`, the app has no data folder, or the
    ///   window's session could not be read. The last one also leaves this
    ///   store closed for the run, though it is a file of its own.
    /// - After a launch that died restoring the window
    ///   ([`LastLaunch::DiedRestoring`]), the store still opens: what it
    ///   holds is a count and two texts that are cut to the fields.
    /// - Another instance of the app holds the folder: the store opens
    ///   read-only, this run starts from what that instance last saved,
    ///   and keeps nothing ([`Self::keep`]). A file a newer build wrote
    ///   opens read-only too, at the defaults, and is left as it is.
    /// - A store that cannot open (its folder cannot be made, or this
    ///   process has it open) keeps nothing this run; [`Self::try_open_in`]
    ///   says why.
    #[must_use]
    pub fn open_in(last: LastLaunch, dir: Option<&Path>) -> Self {
        Self::try_open_in(last, dir).unwrap_or(Self { store: None })
    }

    /// [`Self::open_in`], with the reason a store that cannot open gives:
    /// for one, [`OpenError::AlreadyOpen`] while this process holds the
    /// folder's store, or after its last handle dropped while the final
    /// save outran the open's wait (half a second); [`OpenError::Folder`]
    /// when the folder cannot be made. A run that keeps no session, or has
    /// no `dir`, opens no store and is no error.
    ///
    /// # Errors
    ///
    /// The store's [`OpenError`] when it could not open.
    pub fn try_open_in(last: LastLaunch, dir: Option<&Path>) -> Result<Self, OpenError> {
        let store = match (last, dir) {
            (LastLaunch::Off, _) | (_, None) => None,
            (_, Some(dir)) => Some(Store::open(dir, StoreOptions::default())?.0),
        };
        Ok(Self { store })
    }

    /// Whether this run keeps anything: its store is open.
    #[must_use]
    pub const fn is_open(&self) -> bool {
        self.store.is_some()
    }

    /// What the last launch kept, or the defaults with no store open.
    #[must_use]
    pub fn kept(&self) -> Kept {
        self.store
            .as_ref()
            .map_or_else(Kept::default, |store| store.read(Kept::clone))
    }

    /// Keep `kept`, with a store open that this run may write: its save
    /// thread writes it, and the run's exit flush makes it durable. A
    /// read-only store (another instance, or a newer build's file) takes
    /// nothing, so its run's exit flush has nothing to refuse.
    pub fn keep(&self, kept: Kept) {
        if let Some(store) = &self.store
            && !store.is_read_only()
        {
            store.set(kept);
        }
    }
}

/// `text` cut to [`FIELD_CAPACITY`] bytes, on a character's boundary: a
/// kept text that a hand edit made longer than a field holds.
fn clamped(text: &str) -> &str {
    &text[..text.floor_char_boundary(FIELD_CAPACITY)]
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
        /// First Latin single-line form field (`Name`).
        pub name: FieldState,
        /// Second Latin single-line form field (`Note`).
        pub note: FieldState,
        /// Total number of form submissions completed.
        pub submissions: Local<u32>,
        /// Stack-formatted last submission readout (`"#N: NAME / NOTE"`).
        pub last_submitted: Local<InlineText<96>>,
    }
}

/// Format the counter readout on the stack (`0` heap allocations).
#[must_use]
pub fn format_count(count: u32) -> InlineText<32> {
    InlineText::format_truncating(format_args!("Count: {count}"))
}

/// Format a submission readout on the stack (`0` heap allocations).
#[must_use]
pub fn format_submitted(submissions: u32, name: &str, note: &str) -> InlineText<96> {
    let name_str = if name.is_empty() { "-" } else { name };
    let note_str = if note.is_empty() { "-" } else { note };
    InlineText::format_truncating(format_args!("#{submissions}: {name_str} / {note_str}"))
}

fn increment(app: &mut AppState, marks: &mut Marks) {
    let next = app.count.edit(marks, |n| {
        *n = n.wrapping_add(1);
        *n
    });
    app.count_text.set(marks, format_count(next));
}

fn submit(app: &mut AppState, marks: &mut Marks) {
    let name: InlineText<32> = app.name.edit(marks, |v| {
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
    app.last_submitted
        .set(marks, format_submitted(next, name.as_str(), note.as_str()));
}

/// Shared immutable labels for the 1,000 list rows, built once per process so
/// warm builds copy a shared handle with zero heap allocations.
fn row_label(index: usize) -> Text {
    static LABELS: OnceLock<Box<[Text]>> = OnceLock::new();
    let table = LABELS.get_or_init(|| {
        (0..LIST_COUNT)
            .map(|i| Text::shared(Arc::<str>::from(format!("Row {i:04} - Telemetry feed"))))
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
    app: StateId<AppState>,
    scroll: StateId<ScrollState>,
    styles: AppStyles,
}

impl Reference {
    /// Create the screen's window-scoped state and construct the screen over
    /// it: [`app`]'s root.
    #[must_use]
    pub fn new(cx: &mut Setup<'_, '_>) -> Self {
        let app = cx.insert_state(|cx| AppState {
            count: cx.local(0),
            count_text: cx.local(format_count(0)),
            name: FieldState::with_capacity(cx, FIELD_CAPACITY),
            note: FieldState::with_capacity(cx, FIELD_CAPACITY),
            submissions: cx.local(0),
            last_submitted: cx.local(InlineText::from_str_truncating(INITIAL_SUBMITTED)),
        });
        let scroll = cx.insert_state(ScrollState::new);
        Self {
            app,
            scroll,
            styles: AppStyles::IDS,
        }
    }

    /// [`Self::new`], starting from what `keep` kept (the counter and the
    /// fields' text, each field's cut to [`FIELD_CAPACITY`] bytes) and
    /// keeping them again as the window closes: the fields' text as shown,
    /// an open input-method composition included. With no store open it is
    /// [`Self::new`]: the defaults, and nothing kept.
    #[must_use]
    pub fn keeping(cx: &mut Setup<'_, '_>, keep: &Arc<Keep>) -> Self {
        let screen = Self::new(cx);
        if !keep.is_open() {
            return screen;
        }
        let kept = keep.kept();
        let _ = cx.update(screen.app, |app, marks| {
            let _ = app.count.set(marks, kept.count);
            let _ = app.count_text.set(marks, format_count(kept.count));
            let _ = app.name.set_text(marks, clamped(&kept.name));
            let _ = app.note.set_text(marks, clamped(&kept.note));
        });
        let keep = Arc::clone(keep);
        cx.on_close(move |lease| {
            if let Some(app) = lease.state(screen.app) {
                keep.keep(Kept {
                    count: *app.count.get(lease),
                    name: app.name.text(lease).to_owned(),
                    note: app.note.text(lease).to_owned(),
                });
            }
        });
        screen
    }

    /// Counter and form state handle.
    #[must_use]
    pub const fn app(&self) -> StateId<AppState> {
        self.app
    }

    /// 1,000-label list scroll offset state handle.
    #[must_use]
    pub const fn scroll(&self) -> StateId<ScrollState> {
        self.scroll
    }
}

impl Component for Reference {
    fn view(&self, ui: &mut Ui<'_>) {
        let Self {
            app,
            scroll,
            styles,
        } = *self;
        ui.padding(EdgeInsets::all(16.0)).show(|ui| {
            ui.column().gap(14.0).stretch().show(|ui| {
                ui.add(Label::text("KUI Reference - M1", styles.heading));
                ui.add(Divider::horizontal());
                ui.row().gap(16.0).stretch().flex(1).show(|ui| {
                    ui.sized(SizedBox::width(360.0)).show(|ui| {
                        ui.column().gap(12.0).stretch().show(|ui| {
                            ui.add(CounterPanel { app, styles });
                            ui.add(FormPanel { app, styles });
                        });
                    });
                    ui.add(ListPanel { scroll, styles }.flex(1));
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
    fn view(&self, ui: &mut Ui<'_>) {
        let styles = self.styles;
        let inc = Action::on(self.app, increment);
        ui.surface(Elevation::Raised)
            .padding(EdgeInsets::all(14.0))
            .show(|ui| {
                ui.column().gap(10.0).hug().stretch().show(|ui| {
                    ui.add(Label::text("Counter", styles.caption).ink(Token::Muted));
                    ui.row().gap(12.0).hug().center().show(|ui| {
                        ui.add(Button::labeled("Increment", styles.body, inc));
                        ui.sized(SizedBox::fixed(Size::new(160.0, 26.0)))
                            .show(|ui| {
                                ui.add(
                                    Label::of(AppState::count_text(self.app), styles.value)
                                        .align(Align2::LEFT_CENTER),
                                );
                            });
                    });
                });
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
    fn view(&self, ui: &mut Ui<'_>) {
        const FORM_COLUMNS: [Track; 2] = [Track::Fixed(64.0), Track::Fraction(1)];
        let styles = self.styles;
        let on_submit = Action::on(self.app, submit);
        ui.surface(Elevation::Raised)
            .padding(EdgeInsets::all(14.0))
            .show(|ui| {
                ui.column().gap(10.0).hug().stretch().show(|ui| {
                    ui.add(Label::text("Entry Form", styles.caption).ink(Token::Muted));
                    ui.grid(&FORM_COLUMNS[..]).gap(10.0).show(|ui| {
                        ui.add(Label::text("Name", styles.caption).ink(Token::Muted));
                        ui.add(
                            TextField::of(AppState::name(self.app), styles.field)
                                .placeholder("Untitled")
                                .width(220.0)
                                .on_submit(on_submit),
                        );
                        ui.add(Label::text("Note", styles.caption).ink(Token::Muted));
                        ui.add(
                            TextField::of(AppState::note(self.app), styles.field)
                                .placeholder("Optional")
                                .width(220.0)
                                .on_submit(on_submit),
                        );
                    });
                    ui.add(Spacer::height(2.0));
                    ui.row().gap(12.0).center().show(|ui| {
                        ui.add(Button::labeled("Submit", styles.body, on_submit).primary());
                        ui.sized(SizedBox::height(20.0)).flex(1).show(|ui| {
                            ui.add(
                                Label::of(AppState::last_submitted(self.app), styles.caption)
                                    .ink(Token::Muted)
                                    .align(Align2::LEFT_CENTER),
                            );
                        });
                    });
                });
            });
    }
}

/// Right-hand panel housing the clipped scrolling list of [`LIST_COUNT`] keyed
/// [`ListRow`] components inside a recessed [`Elevation::Sunken`] viewport.
#[derive(Clone, Copy, PartialEq, Eq)]
struct ListPanel {
    scroll: StateId<ScrollState>,
    styles: AppStyles,
}

impl Component for ListPanel {
    fn view(&self, ui: &mut Ui<'_>) {
        let styles = self.styles;
        ui.surface(Elevation::Raised)
            .padding(EdgeInsets::all(14.0))
            .show(|ui| {
                ui.column().gap(10.0).stretch().show(|ui| {
                    ui.add(Label::text("Labels (1,000)", styles.caption).ink(Token::Muted));
                    ui.scroll(self.scroll)
                        .chassis(Elevation::Sunken)
                        .flex(1)
                        .show(|ui| {
                            ui.padding(EdgeInsets::symmetric(10.0, 8.0)).show(|ui| {
                                ui.column().gap(4.0).hug().stretch().show(|ui| {
                                    for i in 0..LIST_COUNT {
                                        ui.add(
                                            ListRow {
                                                index: i,
                                                style: styles.body,
                                            }
                                            .key(u64::from(i)),
                                        );
                                    }
                                });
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
    fn view(&self, ui: &mut Ui<'_>) {
        ui.add(Label::text(row_label(self.index as usize), self.style));
    }
}
