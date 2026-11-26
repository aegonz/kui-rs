//! What a widget draws with: its [`Look`], the handle every widget's
//! props carry ([`Themed`]), and the [`Theme`] a window installs.
//!
//! A scope is a registered state ([`Scope`]) whose cells hold its feel's
//! recipes, one per part and finish, and its layouts, one per part. A
//! widget reads the cell of what it draws (Paint the recipe, Measure the
//! layout), so a feel switch re-runs exactly the readers of the cells it
//! changes. The handle names the scope and the palette blocks its tokens
//! resolve into; it is in the props, so incremental equals fresh: a fresh
//! window built from the same theme state binds the same handles and
//! reads the same cells.

use std::ops::Deref;

use kui_core::cells::Local;
use kui_core::phase::{
    CursorCx, EventCx, Lease, Marks, Rd, StateCx, StateId, Untracked, lane::Lane,
};
use kui_records::Paint;
use kui_types::Color;

use crate::feel::{FINISHES, Feel, Finish, Layout, PARTS, Part, Recipe, ScrollMetrics};
use crate::theme::{self, AccentBlock, ChromeBlock, Palette, Scheme, Token};
use crate::themes::Themes;

/// A recipe in a scope's cell: compared by address, since a cell write
/// compares by `PartialEq` and recipes are `'static` and interned, so one
/// compare is one pointer compare.
#[derive(Debug, Clone, Copy)]
pub struct RecipeRef(pub &'static Recipe);

impl PartialEq for RecipeRef {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self.0, other.0)
    }
}

/// A layout in a scope's cell, compared by address, then by value.
///
/// A feel whose part has another static of the same room (as
/// [`Feel::fits`] compares a part's finishes) measures nothing. Six
/// compares a part, on a feel switch alone.
#[derive(Debug, Clone, Copy)]
pub struct LayoutRef(pub &'static Layout);

impl PartialEq for LayoutRef {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self.0, other.0) || *self.0 == *other.0
    }
}

kui_core::state! {
    /// A scope: the recipes and layouts its widgets read, as cells.
    pub struct Scope {
        /// Each part's recipe in each finish, by `Part` then `Finish`.
        paint: Box<[Local<RecipeRef>]>,
        /// Each part's layout, by `Part`.
        layout: Box<[Local<LayoutRef>]>,
        /// Scrollbar track/thumb geometry metrics for this feel.
        scroll: Local<ScrollMetrics>,
        /// The feel it holds now: no phase reads it.
        feel: Untracked<&'static Feel>,
    }
}

impl Scope {
    /// Part `part`'s recipe in finish `finish`, read in `rd`'s lane: a
    /// feel switch that changes it re-runs that lane.
    pub fn recipe<'f, L: Lane>(
        &'f self,
        rd: &Rd<'f, L>,
        part: Part,
        finish: Finish,
    ) -> &'static Recipe {
        rd.local(&self.paint[part as usize * FINISHES + finish as usize])
            .0
    }

    /// Part `part`'s layout, read in `rd`'s lane (Measure): equal in value
    /// to the held feel's, not always the same static, since its cell
    /// keeps an equal layout ([`LayoutRef`]).
    pub fn layout<'f, L: Lane>(&'f self, rd: &Rd<'f, L>, part: Part) -> &'static Layout {
        rd.local(&self.layout[part as usize]).0
    }

    /// Scrollbar metrics for the held feel, read in `rd`'s lane: a feel switch
    /// that changes them re-runs that lane.
    pub fn scroll_metrics<'f, L: Lane>(&'f self, rd: &Rd<'f, L>) -> ScrollMetrics {
        *rd.local(&self.scroll)
    }

    /// The feel it holds, read outside the phases.
    pub fn feel(&self, lease: &Lease<'_>) -> &'static Feel {
        self.feel.get(lease)
    }

    /// A scope's cells holding `feel`'s recipes and layouts.
    pub(crate) fn new(cx: &mut StateCx<'_, Self>, feel: &'static Feel) -> Self {
        Self {
            paint: (0..PARTS * FINISHES)
                .map(|i| {
                    cx.local(RecipeRef(
                        feel.recipe(Part::ALL[i / FINISHES], Finish::ALL[i % FINISHES]),
                    ))
                })
                .collect(),
            layout: Part::ALL
                .iter()
                .map(|&part| cx.local(LayoutRef(feel.recipe(part, Finish::Neutral).layout)))
                .collect(),
            scroll: cx.local(feel.scroll_metrics()),
            feel: Untracked::new(feel),
        }
    }

    /// Hold `feel`: write only the cells whose recipe or layout is another
    /// ([`RecipeRef`], [`LayoutRef`]), each write marking its readers in
    /// the lanes they read it in, so Paint re-runs on the readers of a
    /// changed recipe and Measure on those of a changed layout alone. The
    /// feel it holds already writes nothing and compares nothing.
    pub(crate) fn hold(&mut self, marks: &mut Marks, feel: &'static Feel) {
        if std::ptr::eq(*self.feel.get_mut(), feel) {
            return;
        }
        for (i, cell) in self.paint.iter_mut().enumerate() {
            let recipe = feel.recipe(Part::ALL[i / FINISHES], Finish::ALL[i % FINISHES]);
            cell.set(marks, RecipeRef(recipe));
        }
        for (cell, &part) in self.layout.iter_mut().zip(&Part::ALL) {
            cell.set(marks, LayoutRef(feel.recipe(part, Finish::Neutral).layout));
        }
        self.scroll.set(marks, feel.scroll_metrics());
        *self.feel.get_mut() = feel;
    }
}

/// A widget's look: the scope whose feel it draws, and its palette blocks.
///
/// The blocks are where its tokens resolve. It is about 16 bytes, carried
/// in the widget's props ([`Themed`]), so a moved widget that changes
/// scope is rebound and re-reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Look {
    scope: Option<StateId<Scope>>,
    chrome: ChromeBlock,
    accent: AccentBlock,
}

impl Look {
    /// No theme: a view of plain components and containers works with
    /// it, and a themed widget stops, naming the missing install.
    pub const BARE: Self = Self {
        scope: None,
        chrome: ChromeBlock::AMBIENT,
        accent: AccentBlock::AMBIENT,
    };

    /// Its scope's state.
    ///
    /// # Panics
    ///
    /// When it is [`Self::BARE`]: no theme was installed for the window
    /// ([`Theme::install`], [`crate::Root::set_look`]).
    pub fn scope(self) -> StateId<Scope> {
        self.scope.expect(
            "a themed widget has no theme: install one with `Theme::install` and give the root \
             its look with `Root::set_look`",
        )
    }

    /// Its scope, read in `rd`: no edge, its cells' reads record theirs.
    pub fn read<'f, L: Lane>(self, rd: &Rd<'f, L>) -> &'f Scope {
        rd.state(self.scope())
    }

    /// Part `part`'s recipe in finish `finish`, read in `rd`'s lane: a feel
    /// switch that changes it re-runs that lane.
    ///
    /// Widgets read recipes through this method rather than [`Self::read`] so
    /// sealed looks can resolve statically without widget edits.
    #[inline]
    pub fn recipe<L: Lane>(self, rd: &Rd<'_, L>, part: Part, finish: Finish) -> &'static Recipe {
        self.read(rd).recipe(rd, part, finish)
    }

    /// Part `part`'s layout, read in `rd`'s lane (Measure): equal in value to
    /// the held feel's, not always the same static, since its cell keeps an
    /// equal layout ([`LayoutRef`]).
    #[inline]
    pub fn layout<L: Lane>(self, rd: &Rd<'_, L>, part: Part) -> &'static Layout {
        self.read(rd).layout(rd, part)
    }

    /// Scrollbar geometry metrics for the held feel, read in `rd`'s lane: a
    /// feel switch that changes them re-runs that lane.
    ///
    /// Widgets read scrollbar metrics through this method rather than
    /// [`Self::read`] so sealed looks can resolve statically without widget
    /// edits.
    #[inline]
    pub fn scroll_metrics<L: Lane>(self, rd: &Rd<'_, L>) -> ScrollMetrics {
        self.read(rd).scroll_metrics(rd)
    }

    /// The look of scope `scope` with the ambient blocks.
    pub(crate) const fn of(scope: StateId<Scope>) -> Self {
        Self {
            scope: Some(scope),
            chrome: ChromeBlock::AMBIENT,
            accent: AccentBlock::AMBIENT,
        }
    }

    /// Its scope's state, if it has one.
    pub(crate) const fn scope_id(self) -> Option<StateId<Scope>> {
        self.scope
    }

    /// This look with its chrome tokens resolved in `chrome` (a fixed
    /// block from [`Themes::fixed_chrome`], or [`ChromeBlock::AMBIENT`]).
    #[must_use]
    pub const fn with_chrome(mut self, chrome: ChromeBlock) -> Self {
        self.chrome = chrome;
        self
    }

    /// This look with its accent tokens resolved in `accent` (a fixed
    /// block from [`Themes::fixed_accent`], or [`AccentBlock::AMBIENT`]).
    #[must_use]
    pub const fn with_accent(mut self, accent: AccentBlock) -> Self {
        self.accent = accent;
        self
    }

    /// This look with the scope of `scope` (another look, from
    /// [`Themes::add_scope`]), keeping its own blocks.
    #[must_use]
    pub const fn with_scope_of(mut self, scope: Self) -> Self {
        self.scope = scope.scope;
        self
    }

    /// The block its chrome tokens resolve in.
    pub const fn chrome(self) -> ChromeBlock {
        self.chrome
    }

    /// The block its accent tokens resolve in.
    pub const fn accent(self) -> AccentBlock {
        self.accent
    }

    /// The palette slot `token` resolves to in this look's blocks.
    pub const fn paint(self, token: Token) -> Paint {
        theme::paint(token, self.chrome, self.accent)
    }
}

/// A widget's props as the builder binds them: the widget and the look it
/// was named under. It derefs to the widget.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Themed<W> {
    /// The widget.
    pub widget: W,
    /// Its look.
    pub look: Look,
}

impl<W> Deref for Themed<W> {
    type Target = W;

    fn deref(&self) -> &W {
        &self.widget
    }
}

/// A widget's props, read in a lane: what [`Rd::props`] reads, as the
/// builder binds them.
pub trait WidgetProps<'f> {
    /// The node's widget `W` and its look; the read joins the lane to the
    /// props mask, as [`Rd::props`]'s does.
    ///
    /// # Panics
    ///
    /// As [`Rd::props`]: when the node's props are not a `Themed<W>`.
    fn widget<W: 'static>(&self) -> &'f Themed<W>;
}

impl<'f, L: Lane> WidgetProps<'f> for Rd<'f, L> {
    fn widget<W: 'static>(&self) -> &'f Themed<W> {
        self.props::<Themed<W>>()
    }
}

/// A widget's props, read in a handler or the cursor query.
pub trait WidgetInput<'a> {
    /// The node's widget `W` and its look, untracked; `None` for a node a
    /// reconcile did not make (and, in a release build, props of another
    /// type, which stop a debug build).
    fn widget<W: 'static>(&self) -> Option<&'a Themed<W>>;
}

impl<'a> WidgetInput<'a> for EventCx<'a> {
    fn widget<W: 'static>(&self) -> Option<&'a Themed<W>> {
        self.props::<Themed<W>>()
    }
}

impl<'a> WidgetInput<'a> for CursorCx<'a> {
    fn widget<W: 'static>(&self) -> Option<&'a Themed<W>> {
        self.props::<Themed<W>>()
    }
}

/// A window's theme: a scheme, a palette and a feel.
///
/// Construct with [`Theme::new`] and read through [`Theme::scheme`],
/// [`Theme::palette`], and [`Theme::feel`]; fields stay private so future
/// bundle additions remain backwards-compatible:
///
/// ```compile_fail
/// use kui_widgets::{Feel, Palette, Scheme, Theme};
/// let _ = Theme {
///     scheme: Scheme::DARK_TITANIUM,
///     palette: Palette::PERSIMMON,
///     feel: &Feel::RUBBER,
/// };
/// ```
#[derive(Debug, Clone, Copy)]
pub struct Theme {
    scheme: Scheme,
    palette: Palette,
    feel: &'static Feel,
}

impl Theme {
    /// The theme of `scheme`, `palette` and `feel`.
    #[must_use]
    pub const fn new(scheme: Scheme, palette: Palette, feel: &'static Feel) -> Self {
        Self {
            scheme,
            palette,
            feel,
        }
    }

    /// Its colours' scheme.
    #[must_use]
    pub const fn scheme(&self) -> Scheme {
        self.scheme
    }

    /// Its accent family.
    #[must_use]
    pub const fn palette(&self) -> Palette {
        self.palette
    }

    /// Its feel.
    #[must_use]
    pub const fn feel(&self) -> &'static Feel {
        self.feel
    }

    /// The window's layer background, the scheme's [`Token::Bg`]: its
    /// clear colour and the layer behind every segment. The app passes it
    /// as kui-app's `WindowOptions::background` at startup, so the window
    /// and the theme cannot drift apart.
    pub const fn layer_background(&self) -> Color {
        self.scheme.layer_background()
    }

    /// Install it in a window, once: write the chrome and accent blocks
    /// into the palette, insert the root scope, and register the scheme,
    /// palette and feel as the window's first ([`Themes`]). The root's
    /// look is [`Themes::look`], which [`crate::Root::set_look`] gives the
    /// window's root; the handle registers more and switches them. A
    /// second install would make a second registry over the same ambient
    /// blocks.
    ///
    /// # Panics
    ///
    /// When the feel does not fit ([`Feel::fits`]): a part over its cap
    /// would draw past its widgets' reserves on the frame path. Never for
    /// the built-in blocks, which fit below [`theme::APP_SLOTS`].
    pub fn install(&self, lease: &mut Lease<'_>) -> Themes {
        Themes::install(self, lease)
    }
}
