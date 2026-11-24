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
use kui_core::phase::{CursorCx, EventCx, Lease, Rd, StateId, Untracked, lane::Lane};
use kui_records::Paint;
use kui_types::Color;

use crate::feel::{FINISHES, Feel, Finish, Layout, PARTS, Part, Recipe};
use crate::theme::{self, Block, Palette, Scheme, Token};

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

/// A layout in a scope's cell, compared by address as [`RecipeRef`].
#[derive(Debug, Clone, Copy)]
pub struct LayoutRef(pub &'static Layout);

impl PartialEq for LayoutRef {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self.0, other.0)
    }
}

kui_core::state! {
    /// A scope: the recipes and layouts its widgets read, as cells.
    pub struct Scope {
        /// Each part's recipe in each finish, by `Part` then `Finish`.
        paint: Box<[Local<RecipeRef>]>,
        /// Each part's layout, by `Part`.
        layout: Box<[Local<LayoutRef>]>,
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

    /// Part `part`'s layout, read in `rd`'s lane (Measure).
    pub fn layout<'f, L: Lane>(&'f self, rd: &Rd<'f, L>, part: Part) -> &'static Layout {
        rd.local(&self.layout[part as usize]).0
    }

    /// The feel it holds, read outside the phases.
    pub fn feel(&self, lease: &Lease<'_>) -> &'static Feel {
        self.feel.get(lease)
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
    chrome: Block,
    accent: Block,
}

impl Look {
    /// No theme: a view of plain components and containers works with
    /// it, and a themed widget stops, naming the missing install.
    pub const BARE: Self = Self {
        scope: None,
        chrome: Block::CHROME,
        accent: Block::ACCENT,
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
#[derive(Debug, Clone, Copy)]
pub struct Theme {
    /// Its colours' scheme.
    pub scheme: Scheme,
    /// Its accent family.
    pub palette: Palette,
    /// Its feel.
    pub feel: &'static Feel,
}

impl Theme {
    /// The theme of `scheme`, `palette` and `feel`.
    pub const fn new(scheme: Scheme, palette: Palette, feel: &'static Feel) -> Self {
        Self {
            scheme,
            palette,
            feel,
        }
    }

    /// The window's layer background, the scheme's [`Token::Bg`]: its
    /// clear colour and the layer behind every segment. The app passes it
    /// as kui-app's `WindowOptions::background` at startup, so the window
    /// and the theme cannot drift apart.
    pub const fn layer_background(&self) -> Color {
        self.scheme.layer_background()
    }

    /// Install it in a window: write the chrome and accent blocks into
    /// the palette and insert the root scope. Returns the root's look,
    /// which [`crate::Root::set_look`] gives the window's root.
    ///
    /// # Panics
    ///
    /// When the feel does not fit ([`Feel::fits`]): a part over its cap
    /// would draw past its widgets' reserves on the frame path. Never for
    /// the built-in blocks, which fit below [`theme::APP_SLOTS`].
    pub fn install(&self, lease: &mut Lease<'_>) -> Look {
        assert!(
            self.feel.fits(),
            "the feel {:?} draws past a part's cap, splits a part's layout across its finishes, \
             or gives a focus ring a layer that is not a ring",
            self.feel.name
        );
        lease
            .set_palette(Block::CHROME.base(), &self.scheme.entries())
            .expect("the chrome block fits the palette");
        lease
            .set_palette(Block::ACCENT.base(), &self.palette.entries(&self.scheme))
            .expect("the accent block fits the palette");
        let feel = self.feel;
        let scope = lease.insert_state(|cx| Scope {
            paint: (0..PARTS * FINISHES)
                .map(|i| {
                    let recipe = feel.recipe(Part::ALL[i / FINISHES], Finish::ALL[i % FINISHES]);
                    cx.local(RecipeRef(recipe))
                })
                .collect(),
            layout: Part::ALL
                .iter()
                .map(|&part| cx.local(LayoutRef(feel.recipe(part, Finish::Neutral).layout)))
                .collect(),
            feel: Untracked::new(feel),
        });
        Look {
            scope: Some(scope),
            chrome: Block::CHROME,
            accent: Block::ACCENT,
        }
    }
}
