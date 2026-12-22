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

use std::fmt;
use std::ops::{BitOr, BitOrAssign, Deref};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use kui_core::cells::Local;
use kui_core::node::CatalogId;
use kui_core::phase::{
    CursorCx, EventCx, Frozen, Lease, Marks, Rd, StateCx, StateId, TextConfig, TextInputCx,
    Untracked, lane::Lane,
};
use kui_records::Paint;
use kui_text::{DeclaredStyles, FontLibrary, TextStyle};
use kui_types::Color;

use crate::catalog::Catalog;
use crate::feel::{
    BarLooks, EMPTY, FINISHES, Feel, Finish, Layout, Part, PopupMetrics, Recipe, RowSource,
    ScrollMetrics,
};
use crate::icon::{Glyph, GlyphRoles, IconSize};
use crate::theme::{self, AccentBlock, ChromeBlock, Colour, Palette, Scheme, Token};
use crate::themes::{NO_COLOURS, Themes};

/// Per-layer opt-out bitflags carried on [`Look`].
///
/// Resolved before any frame as part of a widget's props ([`Themed`]), so
/// toggling a mute flag on a subtree rebinds its nodes and maintains
/// incremental-equals-fresh. Combine flags with `|` or [`Self::union`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Mute(u8);

impl Mute {
    /// No layers muted.
    pub const NONE: Self = Self(0);
    /// Mute transient cue effects (bursts, rings).
    pub const EFFECTS: Self = Self(1 << 0);
    /// Mute ambient loops (pulses, drifts).
    pub const AMBIENT: Self = Self(1 << 1);
    /// `Still` for the subtree (design §4.3): chassis transitions flip at
    /// once, cue effects are skipped and ambient is at rest, as under a
    /// still feel ([`crate::Feel::still`]).
    pub const MOTION: Self = Self(1 << 2);
    /// Mute effects, ambient loops, and motion.
    pub const ALL: Self = Self(Self::EFFECTS.0 | Self::AMBIENT.0 | Self::MOTION.0);
    /// Internal bit carried on an unapplied [`Look::unmuted`] handle so
    /// [`crate::Ui::look`] clears enclosing mutes instead of unioning them.
    /// Always stripped before the look is bound onto a node.
    const CLEAR_OUTER: u8 = 1 << 7;

    /// The raw public bitmask.
    #[must_use]
    pub const fn bits(self) -> u8 {
        self.0 & !Self::CLEAR_OUTER
    }

    /// Whether no layers are muted.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.bits() == 0
    }

    /// Whether every bit in `other` is set in `self`.
    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        (self.bits() & other.bits()) == other.bits()
    }

    /// Whether any bit in `other` is set in `self`.
    #[must_use]
    pub const fn intersects(self, other: Self) -> bool {
        (self.bits() & other.bits()) != 0
    }

    /// The union of `self` and `other`.
    #[must_use]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

impl BitOr for Mute {
    type Output = Self;

    fn bitor(self, rhs: Self) -> Self::Output {
        self.union(rhs)
    }
}

impl BitOrAssign for Mute {
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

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

/// A feel's icons in a scope's cell, compared by address: they are
/// `'static`, and a feel switch writes the cell only for others.
#[derive(Debug, Clone, Copy)]
pub struct GlyphsRef(pub Option<&'static GlyphRoles>);

impl PartialEq for GlyphsRef {
    fn eq(&self, other: &Self) -> bool {
        self.0.map(std::ptr::from_ref) == other.0.map(std::ptr::from_ref)
    }
}

kui_core::state! {
    /// A scope: the recipes and layouts its widgets read, as cells, one
    /// slice of cells per registered catalog.
    pub struct Scope {
        /// Each part's recipe in each finish: by catalog id, then by local
        /// index and finish. An empty slice is a catalog not registered.
        paint: [Box<[Local<RecipeRef>]>; 256],
        /// Each part's layout: by catalog id, then by local index.
        layouts: [Box<[Local<LayoutRef>]>; 256],
        /// Scrollbar track/thumb geometry metrics for this feel.
        scroll: Local<ScrollMetrics>,
        /// How a scroll bar answers the pointer ([`Feel::bar_looks`]): a
        /// cell of its own, which only the bars' Paint reads.
        bar: Local<BarLooks>,
        /// The feel's pop-up metrics ([`Feel::popup_metrics`]).
        popup: Local<PopupMetrics>,
        /// The feel's icons ([`Feel::glyphs`]).
        glyphs: Local<GlyphsRef>,
        /// The feel it holds now. `Props` reads it untracked for its
        /// effects ([`Look::props_feel`]); [`Scope::hold`]'s full `Props`
        /// pass on an ambient or stillness change covers that read and the
        /// flags controls keep from it.
        held_feel: Untracked<&'static Feel>,
        /// The window's registered catalogs, catalog 0 first: the parts
        /// [`Scope::hold`] walks.
        catalogs: Untracked<Arc<[&'static Catalog]>>,
        /// Each catalog's first slot in the window's extension block, by
        /// catalog id (`u16::MAX`: none): the window's, set when the scope
        /// is made. The catalog list is frozen at install, so it never
        /// changes, and a read records no edge ([`Look::colours`]).
        colour_base: Frozen<[u16; 256]>,
    }
}

/// Reads of a part whose catalog no scope registered, or that a sealed
/// feel cannot style, in a build that draws its stand-in
/// ([`Scope::recipe`]).
static UNREGISTERED_READS: AtomicU64 = AtomicU64::new(0);

/// Whether the first unregistered part read was logged.
static UNREGISTERED_LOGGED: AtomicBool = AtomicBool::new(false);

/// Whether the first unregistered colour read was logged.
static UNREGISTERED_COLOUR_LOGGED: AtomicBool = AtomicBool::new(false);

/// Whether the first sealed stand-in read was logged.
static SEALED_LOGGED: AtomicBool = AtomicBool::new(false);

/// How many times a scope read a part or a colour of an unregistered
/// catalog, or a sealed feel a required part it does not style.
///
/// Such a read draws the part's fallback or stand-in, or the colour's
/// fallback token. A debug build stops at the first instead; a release build
/// counts them here and logs the first of each kind. Only the drawing falls
/// back: the part's effects and press motion still follow the held feel's row
/// for it.
#[must_use]
pub fn unregistered_reads() -> u64 {
    UNREGISTERED_READS.load(Ordering::Relaxed)
}

#[cfg(test)]
thread_local! {
    /// Tests: take the release branch of an unregistered read in a debug
    /// build.
    pub(crate) static RELEASE_UNREGISTERED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Tests: this thread's count of [`unregistered_reads`], which other
    /// tests' threads cannot move.
    pub(crate) static UNREGISTERED_HERE: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Count one unregistered or sealed stand-in read.
fn count_unregistered() {
    UNREGISTERED_READS.fetch_add(1, Ordering::Relaxed);
    #[cfg(test)]
    UNREGISTERED_HERE.set(UNREGISTERED_HERE.get() + 1);
}

/// Whether an unregistered read stops (a debug build) or draws a stand-in.
fn stops_on_unregistered() -> bool {
    #[cfg(test)]
    if RELEASE_UNREGISTERED.with(std::cell::Cell::get) {
        return false;
    }
    cfg!(debug_assertions)
}

/// Note an unregistered read of `part`: stop in a debug build, else count
/// it and log the first.
#[cold]
#[inline(never)]
fn unregistered(part: Part) {
    let catalog = part.id().catalog().get();
    assert!(
        !stops_on_unregistered(),
        "part {part:?} of catalog 0x{catalog:02X} is drawn, but its catalog is not registered \
         (or a registered catalog of another owner holds that id): add it with `App::catalog` \
         (or `Theme::install_with`)"
    );
    count_unregistered();
    if !UNREGISTERED_LOGGED.swap(true, Ordering::Relaxed) {
        eprintln!(
            "kui-widgets: part {part:?} of catalog 0x{catalog:02X} is drawn, but its catalog is \
             not registered; it draws its fallback (`App::catalog` registers it)"
        );
    }
}

/// Note a colour read of catalog `catalog`, which the window did not
/// register, in a scope with the ambient chrome: stop in a debug build, else
/// count it and log the first, as for a part of an unregistered catalog.
#[cold]
#[inline(never)]
fn unregistered_colours(catalog: CatalogId) {
    let catalog = catalog.get();
    assert!(
        !stops_on_unregistered(),
        "a colour of catalog 0x{catalog:02X} is drawn, but its catalog is not registered (or \
         declares no colours): add it with `App::catalog` (or `Theme::install_with`)"
    );
    count_unregistered();
    if !UNREGISTERED_COLOUR_LOGGED.swap(true, Ordering::Relaxed) {
        eprintln!(
            "kui-widgets: a colour of catalog 0x{catalog:02X} is drawn, but its catalog is not \
             registered (or declares no colours); it draws its fallback token (`App::catalog` \
             registers it)"
        );
    }
}

impl Scope {
    /// Part `part`'s recipe in finish `finish`, read in `rd`'s lane: a
    /// feel switch that changes it re-runs that lane. A part of a catalog
    /// the window did not register stops a debug build; a release build
    /// draws its stand-in ([`Part::stand_in`]) through catalog 0's cells.
    #[inline]
    #[must_use]
    pub fn recipe<'f, L: Lane>(
        &'f self,
        rd: &Rd<'f, L>,
        part: Part,
        finish: Finish,
    ) -> &'static Recipe {
        let id = part.id();
        match self.paint[usize::from(id.catalog().get())]
            .get(usize::from(id.local()) * FINISHES + finish as usize)
        {
            Some(cell) => rd.local(cell).0,
            None => self.unregistered_recipe(rd, part, finish),
        }
    }

    /// The recipe of `part`, whose catalog is not registered: its stand-in's
    /// in catalog 0, or the empty recipe.
    #[cold]
    #[inline(never)]
    fn unregistered_recipe<'f, L: Lane>(
        &'f self,
        rd: &Rd<'f, L>,
        part: Part,
        finish: Finish,
    ) -> &'static Recipe {
        unregistered(part);
        match part.stand_in() {
            Some(stand_in) => self.recipe(rd, stand_in, finish),
            None => &EMPTY,
        }
    }

    /// Part `part`'s layout, read in `rd`'s lane (Measure, Paint or any
    /// other: a body reads a part's room here in every lane): equal in value
    /// to the held feel's, not always the same static, since its cell
    /// keeps an equal layout ([`LayoutRef`]). A part of a catalog the
    /// window did not register takes its own room (after the stop or the
    /// count of [`Self::recipe`]).
    #[inline]
    #[must_use]
    pub fn layout<'f, L: Lane>(&'f self, rd: &Rd<'f, L>, part: Part) -> &'static Layout {
        let id = part.id();
        match self.layouts[usize::from(id.catalog().get())].get(usize::from(id.local())) {
            Some(cell) => rd.local(cell).0,
            None => unregistered_layout(part),
        }
    }

    /// Scrollbar metrics for the held feel, read in `rd`'s lane: a feel switch
    /// that changes them re-runs that lane.
    #[must_use]
    pub fn scroll_metrics<'f, L: Lane>(&'f self, rd: &Rd<'f, L>) -> ScrollMetrics {
        *rd.local(&self.scroll)
    }

    /// The held feel's scroll bar looks, read in `rd`'s lane.
    fn bar_looks<'f, L: Lane>(&'f self, rd: &Rd<'f, L>) -> BarLooks {
        *rd.local(&self.bar)
    }

    /// Pop-up metrics for the held feel, read in `rd`'s lane: a feel switch
    /// that changes them re-runs that lane.
    #[must_use]
    pub fn popup_metrics<'f, L: Lane>(&'f self, rd: &Rd<'f, L>) -> PopupMetrics {
        *rd.local(&self.popup)
    }

    /// The feel it holds, read outside the phases.
    #[must_use]
    pub fn feel(&self, lease: &Lease<'_>) -> &'static Feel {
        self.held_feel.get(lease)
    }

    /// A scope's cells holding `feel`'s rows for every part of
    /// `catalogs` (catalog 0 first): one slice per catalog, filled from
    /// [`Feel::resolve`]. Other ids keep empty slices, which allocate
    /// nothing.
    pub(crate) fn new(
        cx: &mut StateCx<'_, Self>,
        feel: &'static Feel,
        catalogs: Arc<[&'static Catalog]>,
        colour_base: &[u16; 256],
    ) -> Self {
        let mut paint: [Box<[Local<RecipeRef>]>; 256] = std::array::from_fn(|_| Box::default());
        let mut layouts: [Box<[Local<LayoutRef>]>; 256] = std::array::from_fn(|_| Box::default());
        for catalog in catalogs.iter() {
            let c = usize::from(catalog.id().get());
            paint[c] = catalog
                .parts()
                .iter()
                .flat_map(|spec| feel.resolve(Part::of(spec)).recipes)
                .map(|recipe| cx.local(RecipeRef(recipe)))
                .collect();
            layouts[c] = catalog
                .parts()
                .iter()
                .map(|spec| cx.local(LayoutRef(feel.resolve(Part::of(spec)).layout)))
                .collect();
        }
        Self {
            paint,
            layouts,
            scroll: cx.local(feel.scroll_metrics()),
            bar: cx.local(feel.bar_looks()),
            popup: cx.local(feel.popup_metrics()),
            glyphs: cx.local(GlyphsRef(feel.glyphs())),
            held_feel: Untracked::new(feel),
            catalogs: Untracked::new(catalogs),
            colour_base: cx.frozen(*colour_base),
        }
    }

    /// Hold `feel`: write only the cells whose recipe or layout is another
    /// ([`RecipeRef`], [`LayoutRef`]), each write marking its readers in
    /// the lanes they read it in, so Paint re-runs on the readers of a
    /// changed recipe and Measure on those of a changed layout alone.
    /// Catalog 0's resolved table is walked as it is; every other
    /// registered catalog's parts through [`Feel::resolve`]. Nothing is
    /// allocated. When the ambient effect table (catalog looks included)
    /// or the stillness differs (§3.5, §4.3), asks the next frame for one
    /// full `Props` pass ([`Marks::request_props_pass`]): in it each
    /// control's `Props` reads the held feel untracked again and keeps its
    /// flags, so a control that gains, changes or loses an ambient effect,
    /// or whose feel turns still or moving, starts, moves, rests or retires
    /// it in that frame (review B1). A pass, not an edge per control: it
    /// costs about 1 % more on the switch frame of a 2,000-key scope
    /// (`widgets/feel_ambient_switch_2k`), where an edge would cost every
    /// `Props` run of a moving control (`widgets/release_ease_1k`, +1.3 %).
    pub(crate) fn hold(&mut self, marks: &mut Marks, feel: &'static Feel) {
        let prev = *self.held_feel.get_mut();
        if std::ptr::eq(prev, feel) {
            return;
        }
        let Self {
            paint,
            layouts,
            catalogs,
            ..
        } = self;
        for ((cells, prev_row), next_row) in paint[0]
            .chunks_exact_mut(FINISHES)
            .zip(prev.widget_rows())
            .zip(feel.widget_rows())
        {
            for ((cell, &old_r), &new_r) in cells.iter_mut().zip(prev_row).zip(next_row) {
                if !std::ptr::eq(old_r, new_r) {
                    cell.set(marks, RecipeRef(new_r));
                }
            }
        }
        for ((cell, &old_l), &new_l) in layouts[0]
            .iter_mut()
            .zip(prev.widget_layouts())
            .zip(feel.widget_layouts())
        {
            if !std::ptr::eq(old_l, new_l) {
                cell.set(marks, LayoutRef(new_l));
            }
        }
        for catalog in catalogs.get_mut().iter().skip(1) {
            let c = usize::from(catalog.id().get());
            hold_catalog(marks, catalog, prev, feel, &mut paint[c], &mut layouts[c]);
        }
        let next_scroll = feel.scroll_metrics();
        if prev.scroll_metrics() != next_scroll {
            self.scroll.set(marks, next_scroll);
        }
        let next_bar = feel.bar_looks();
        if prev.bar_looks() != next_bar {
            self.bar.set(marks, next_bar);
        }
        let next_popup = feel.popup_metrics();
        if prev.popup_metrics() != next_popup {
            self.popup.set(marks, next_popup);
        }
        let next_glyphs = GlyphsRef(feel.glyphs());
        if GlyphsRef(prev.glyphs()) != next_glyphs {
            self.glyphs.set(marks, next_glyphs);
        }
        if !prev.same_ambient(feel) || prev.is_still() != feel.is_still() {
            marks.request_props_pass();
        }
        *self.held_feel.get_mut() = feel;
    }
}

/// Write `catalog`'s cells that `next` resolves otherwise than `prev`.
fn hold_catalog(
    marks: &mut Marks,
    catalog: &Catalog,
    prev: &Feel,
    next: &Feel,
    paint: &mut [Local<RecipeRef>],
    layouts: &mut [Local<LayoutRef>],
) {
    for ((spec, cells), layout) in catalog
        .parts()
        .iter()
        .zip(paint.chunks_exact_mut(FINISHES))
        .zip(layouts.iter_mut())
    {
        let part = Part::of(spec);
        let (old, new) = (prev.resolve(part), next.resolve(part));
        for ((cell, &old_r), &new_r) in cells.iter_mut().zip(&old.recipes).zip(&new.recipes) {
            if !std::ptr::eq(old_r, new_r) {
                cell.set(marks, RecipeRef(new_r));
            }
        }
        if !std::ptr::eq(old.layout, new.layout) {
            layout.set(marks, LayoutRef(new.layout));
        }
    }
}

/// The layout of `part`, whose catalog is not registered: its own room.
#[cold]
#[inline(never)]
fn unregistered_layout(part: Part) -> &'static Layout {
    unregistered(part);
    part.room()
}

/// A sealed feel's recipe for `part` in `finish`: catalog 0's table, or
/// another catalog's row through the feel's catalog map (no cell, no edge).
#[inline]
fn sealed_recipe(feel: &'static Feel, part: Part, finish: Finish) -> &'static Recipe {
    if part.id().catalog().get() == 0 {
        feel.widget_rows()[part.id().local() as usize][finish as usize]
    } else {
        sealed_row(feel, part).recipes[finish as usize]
    }
}

/// A sealed feel's layout for `part`.
#[inline]
fn sealed_layout(feel: &'static Feel, part: Part) -> &'static Layout {
    if part.id().catalog().get() == 0 {
        feel.widget_layouts()[part.id().local() as usize]
    } else {
        sealed_row(feel, part).layout
    }
}

/// A sealed feel's row for another catalog's `part`: its look's row, or
/// its fallback's ([`Feel::resolve`]).
#[inline]
fn sealed_row(feel: &'static Feel, part: Part) -> crate::feel::Resolved {
    let row = feel.resolve(part);
    if row.source == RowSource::StandIn {
        sealed_stand_in(feel, part);
    }
    row
}

/// Note a sealed read of required `part`, which `feel` does not style:
/// stop a debug build (a sealed look never installs, so no install check
/// sees it); a release build counts it, logs the first and draws the
/// stand-in.
#[cold]
#[inline(never)]
fn sealed_stand_in(feel: &'static Feel, part: Part) {
    assert!(
        !stops_on_unregistered(),
        "sealed feel {:?} has no row for required part {part:?}: give it with \
         Feel::with_catalog",
        feel.name
    );
    count_unregistered();
    if !SEALED_LOGGED.swap(true, Ordering::Relaxed) {
        eprintln!(
            "kui-widgets: sealed feel {:?} has no row for required part {part:?}; it draws a \
             stand-in",
            feel.name
        );
    }
}

/// Pointer-compared static [`Feel`] reference so [`Source`] and [`Look`] can
/// derive [`PartialEq`] and [`Eq`].
#[derive(Clone, Copy)]
pub(crate) struct FeelRef(&'static Feel);

impl PartialEq for FeelRef {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self.0, other.0)
    }
}

impl Eq for FeelRef {}

/// Private tagged layout for [`Look`] keeping it at most 16 bytes with safe
/// Rust: packing `chrome`, `accent`, and `mute` alongside the 1-byte enum
/// discriminant lets all three live in the first 8-byte word and the scope id
/// or sealed feel pointer in the second.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Source {
    Bare {
        chrome: ChromeBlock,
        accent: AccentBlock,
        mute: Mute,
    },
    Scope {
        id: StateId<Scope>,
        chrome: ChromeBlock,
        accent: AccentBlock,
        mute: Mute,
    },
    Sealed {
        feel: FeelRef,
        chrome: ChromeBlock,
        accent: AccentBlock,
        mute: Mute,
    },
}

/// Where a [`Look`]'s feel comes from ([`Look::feel_source`]): a scope, a
/// sealed feel, or none.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum FeelSource {
    Bare,
    Scope(StateId<Scope>),
    Sealed(FeelRef),
}

impl fmt::Debug for FeelSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Bare => f.write_str("Bare"),
            Self::Scope(id) => f.debug_tuple("Scope").field(id).finish(),
            Self::Sealed(feel) => f.debug_tuple("Sealed").field(&feel.0.name).finish(),
        }
    }
}

/// A widget's look: where its feel comes from (a registered [`Scope`] or a
/// compile-time [`Self::sealed`] feel), its palette blocks, and its [`Mute`]
/// opt-out bits.
///
/// The blocks are where its tokens resolve. It is 16 bytes, carried in the
/// widget's props ([`Themed`]), so a moved widget that changes scope, seal,
/// block, or mute is rebound and re-reads.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Look {
    source: Source,
}

#[cfg(not(debug_assertions))]
const _: () = assert!(
    std::mem::size_of::<Look>() <= 16,
    "Look must remain compact (<= 16 bytes) in release builds so widget props stay lean"
);
#[cfg(debug_assertions)]
const _: () = assert!(
    std::mem::size_of::<Look>() <= 24,
    "Look must remain compact (<= 24 bytes with debug Handle::tag)"
);

impl fmt::Debug for Look {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut s = f.debug_struct("Look");
        match self.source {
            Source::Bare { .. } => {
                s.field("source", &"Bare");
            }
            Source::Scope { id, .. } => {
                s.field("scope", &id);
            }
            Source::Sealed { feel, .. } => {
                s.field("sealed", &feel.0.name);
            }
        }
        s.field("chrome", &self.chrome())
            .field("accent", &self.accent())
            .field("mute", &self.muted())
            .finish()
    }
}

#[cold]
#[inline(never)]
fn panic_bare_theme() -> ! {
    panic!(
        "a themed widget has no theme: install one with `Theme::install` and give the root \
         its look with `Root::set_look`"
    )
}

impl Look {
    /// No theme: a view of plain components and containers works with
    /// it, and a themed widget stops, naming the missing install.
    pub const BARE: Self = Self {
        source: Source::Bare {
            chrome: ChromeBlock::AMBIENT,
            accent: AccentBlock::AMBIENT,
            mute: Mute::NONE,
        },
    };

    /// A sealed look no feel switch can reach: recipes, layouts, and scrollbar
    /// metrics resolve directly from `feel` with zero scope cell reads and
    /// zero dependency edges, needing no per-window feel registration.
    ///
    /// Bind in a `const` (`const KIT_LOOK: Look = Look::sealed(&KIT);`) so
    /// [`Feel::fits`] runs at compile time. Its chrome and accent blocks
    /// default to ambient (sealed shape, inherited colours — palette slots
    /// still require a window [`Theme::install`]); chain [`Self::with_chrome`]
    /// (including mode-following blocks from [`Themes::fixed_chrome_pair`]) or
    /// [`Self::with_accent`] (including [`Themes::fixed_accent_pair`]) to seal
    /// colours too.
    ///
    /// # Panics
    ///
    /// When `feel` does not fit ([`Feel::fits`]): a part over its cap would
    /// draw past its widgets' reserves on the frame path.
    #[must_use]
    pub const fn sealed(feel: &'static Feel) -> Self {
        assert!(
            feel.fits(),
            "a sealed feel draws past a part's cap, splits a part's layout across its finishes, \
             gives a ring part a non-ring or growing SEGMENT_RING layer, lacks a required part, \
             uses a zero-width ring or \
             non-finite geometry, puts a seam on an unpositioned part or with zero seam_w, or \
             leaves a refusable part's Refused look equal to another state"
        );
        Self {
            source: Source::Sealed {
                feel: FeelRef(feel),
                chrome: ChromeBlock::AMBIENT,
                accent: AccentBlock::AMBIENT,
                mute: Mute::NONE,
            },
        }
    }

    /// Whether this look is sealed to a static feel ([`Self::sealed`]).
    #[must_use]
    pub const fn is_sealed(self) -> bool {
        matches!(self.source, Source::Sealed { .. })
    }

    /// Assert that a theme or sealed feel is present (panicking only for
    /// [`Self::BARE`]) without subscribing to any scope cell.
    #[inline]
    pub(crate) fn assert_themed(self) {
        if matches!(self.source, Source::Bare { .. }) {
            panic_bare_theme();
        }
    }

    /// Read the active feel untracked through `lease` (for event-time queries):
    /// returns `Some(feel)` directly for sealed looks without touching any state
    /// table, panicking on [`Self::BARE`].
    #[inline]
    pub(crate) fn feel_untracked(self, lease: &Lease<'_>) -> Option<&'static Feel> {
        match self.source {
            Source::Scope { id, .. } => lease.state(id).map(|scope| scope.feel(lease)),
            Source::Sealed { feel, .. } => Some(feel.0),
            Source::Bare { .. } => panic_bare_theme(),
        }
    }

    /// Non-panicking untracked feel lookup (returns `None` for [`Self::BARE`]
    /// or a removed scope).
    #[inline]
    pub(crate) fn try_feel_untracked(self, lease: &Lease<'_>) -> Option<&'static Feel> {
        match self.source {
            Source::Scope { id, .. } => lease.state(id).map(|scope| scope.feel(lease)),
            Source::Sealed { feel, .. } => Some(feel.0),
            Source::Bare { .. } => None,
        }
    }
    /// Part `part`'s recipe in finish `finish`, read in `rd`'s lane: a feel
    /// switch that changes it re-runs that lane for scope looks, while a
    /// [`Self::sealed`] look resolves directly with zero cell reads and zero
    /// edges.
    #[inline]
    #[must_use]
    pub fn recipe<L: Lane>(self, rd: &Rd<'_, L>, part: Part, finish: Finish) -> &'static Recipe {
        match self.source {
            Source::Scope { id, .. } => rd.state(id).recipe(rd, part, finish),
            Source::Sealed { feel, .. } => sealed_recipe(feel.0, part, finish),
            Source::Bare { .. } => panic_bare_theme(),
        }
    }

    /// Part `part`'s layout, read in `rd`'s lane (Measure, Paint or any
    /// other: a body reads a part's room here in every lane): equal in value
    /// to the held feel's for scope looks, or resolved directly with zero cell
    /// reads for [`Self::sealed`] looks.
    #[inline]
    #[must_use]
    pub fn layout<L: Lane>(self, rd: &Rd<'_, L>, part: Part) -> &'static Layout {
        match self.source {
            Source::Scope { id, .. } => rd.state(id).layout(rd, part),
            Source::Sealed { feel, .. } => sealed_layout(feel.0, part),
            Source::Bare { .. } => panic_bare_theme(),
        }
    }

    /// Scrollbar geometry metrics for the held feel, read in `rd`'s lane: a
    /// feel switch that changes them re-runs that lane for scope looks, or
    /// resolves directly with zero cell reads for [`Self::sealed`] looks.
    ///
    /// Always inlined: with the scroll grips' Props as another caller, the
    /// compiler moved the Props copy out of line, which costs the bar's
    /// Props about 40 instructions a call (table/arrow +0.7 %, traced).
    #[allow(clippy::inline_always)]
    #[inline(always)]
    #[must_use]
    pub fn scroll_metrics<L: Lane>(self, rd: &Rd<'_, L>) -> ScrollMetrics {
        match self.source {
            Source::Scope { id, .. } => rd.state(id).scroll_metrics(rd),
            Source::Sealed { feel, .. } => feel.0.scroll_metrics(),
            Source::Bare { .. } => panic_bare_theme(),
        }
    }

    /// The held feel's scroll bar looks, read in `rd`'s lane.
    pub(crate) fn bar_looks<L: Lane>(self, rd: &Rd<'_, L>) -> BarLooks {
        match self.source {
            Source::Scope { id, .. } => rd.state(id).bar_looks(rd),
            Source::Sealed { feel, .. } => feel.0.bar_looks(),
            Source::Bare { .. } => panic_bare_theme(),
        }
    }

    /// Pop-up metrics for the held feel, read in `rd`'s lane: a feel switch
    /// that changes them re-runs that lane for scope looks, or resolves
    /// directly with zero cell reads for [`Self::sealed`] looks.
    #[inline]
    #[must_use]
    pub fn popup_metrics<L: Lane>(self, rd: &Rd<'_, L>) -> PopupMetrics {
        match self.source {
            Source::Scope { id, .. } => rd.state(id).popup_metrics(rd),
            Source::Sealed { feel, .. } => feel.0.popup_metrics(),
            Source::Bare { .. } => panic_bare_theme(),
        }
    }

    /// The held feel's icons, read in `rd`'s lane: a feel switch that
    /// changes them re-runs that lane for scope looks, or resolves directly
    /// with zero cell reads for [`Self::sealed`] looks. `None` for a feel
    /// that brings none ([`Feel::with_glyphs`]).
    #[inline]
    #[must_use]
    pub fn glyphs<L: Lane>(self, rd: &Rd<'_, L>) -> Option<&'static GlyphRoles> {
        match self.source {
            Source::Scope { id, .. } => rd.local(&rd.state(id).glyphs).0,
            Source::Sealed { feel, .. } => feel.0.glyphs(),
            Source::Bare { .. } => panic_bare_theme(),
        }
    }

    /// [`Self::popup_metrics`], or none for a bare look: a pop-up declared
    /// in a view with no theme opens and closes in its frame, at no margin.
    #[inline]
    pub(crate) fn popup_metrics_or_none<L: Lane>(self, rd: &Rd<'_, L>) -> PopupMetrics {
        match self.source {
            Source::Bare { .. } => PopupMetrics::NONE,
            _ => self.popup_metrics(rd),
        }
    }

    /// The look of scope `scope` with the ambient blocks and no mutes.
    pub(crate) const fn of(scope: StateId<Scope>) -> Self {
        Self {
            source: Source::Scope {
                id: scope,
                chrome: ChromeBlock::AMBIENT,
                accent: AccentBlock::AMBIENT,
                mute: Mute::NONE,
            },
        }
    }

    /// Its scope's state, if it has one (`None` for [`Self::BARE`] and
    /// [`Self::sealed`]).
    pub(crate) const fn scope_id(self) -> Option<StateId<Scope>> {
        match self.source {
            Source::Scope { id, .. } => Some(id),
            Source::Bare { .. } | Source::Sealed { .. } => None,
        }
    }

    /// Where this look's feel comes from, without the palette blocks or
    /// the mute bits a cold `Props` run reads anew: what a control's
    /// Measure compares to tell a look swap that may change the feel
    /// ([`crate::chassis::ChassisMotion::note_look`]).
    #[inline]
    pub(crate) const fn feel_source(self) -> FeelSource {
        match self.source {
            Source::Bare { .. } => FeelSource::Bare,
            Source::Scope { id, .. } => FeelSource::Scope(id),
            Source::Sealed { feel, .. } => FeelSource::Sealed(feel),
        }
    }

    /// The feel a control's `Props` resolves its effects in, read untracked
    /// (one state lookup, no edge) by a cold run: a cue that plays, or the
    /// ambient sync. The control keeps the flags it needs from it (whether
    /// it declares ambient, whether it is still) and its hot gate trusts
    /// them until they can be stale: a feel switch that changes any part's
    /// ambient table or the stillness asks a full `Props` pass
    /// ([`Scope::hold`]), in which every control reads the feel again, and
    /// a look swapped by a rebuild is seen by Measure (review B1). A cue-only
    /// switch re-runs nothing.
    #[inline]
    pub(crate) fn props_feel(
        self,
        rd: &Rd<'_, kui_core::phase::lane::Props>,
        cx: &kui_core::phase::PropsCx<'_>,
    ) -> Option<&'static Feel> {
        match self.source {
            Source::Scope { id, .. } => Some(*cx.untracked(&rd.state(id).held_feel)),
            Source::Sealed { feel, .. } => Some(feel.0),
            Source::Bare { .. } => None,
        }
    }

    /// This look with its chrome tokens resolved in `chrome` (a fixed or
    /// mode-following block from [`Themes::fixed_chrome`] /
    /// [`Themes::fixed_chrome_pair`], or [`ChromeBlock::AMBIENT`]).
    #[must_use]
    pub const fn with_chrome(mut self, chrome: ChromeBlock) -> Self {
        match &mut self.source {
            Source::Bare { chrome: c, .. }
            | Source::Scope { chrome: c, .. }
            | Source::Sealed { chrome: c, .. } => *c = chrome,
        }
        self
    }

    /// This look with its accent tokens resolved in `accent` (a fixed
    /// block from [`Themes::fixed_accent`], or [`AccentBlock::AMBIENT`]).
    #[must_use]
    pub const fn with_accent(mut self, accent: AccentBlock) -> Self {
        match &mut self.source {
            Source::Bare { accent: a, .. }
            | Source::Scope { accent: a, .. }
            | Source::Sealed { accent: a, .. } => *a = accent,
        }
        self
    }

    /// This look with `mute` added (cumulative union with existing mute bits).
    #[must_use]
    pub const fn mute(mut self, mute: Mute) -> Self {
        match &mut self.source {
            Source::Bare { mute: m, .. }
            | Source::Scope { mute: m, .. }
            | Source::Sealed { mute: m, .. } => *m = m.union(mute),
        }
        self
    }

    /// Opt out of inheriting enclosing [`Mute`] flags when passed to
    /// [`crate::Ui::look`]: clears all mute bits on this handle and prevents
    /// [`crate::Ui::look`] from unioning the outer subtree's mutes into it.
    ///
    /// Chain [`Self::mute`] after `.unmuted()` to replace enclosing mutes with
    /// an explicit local set.
    #[must_use]
    pub const fn unmuted(mut self) -> Self {
        match &mut self.source {
            Source::Bare { mute: m, .. }
            | Source::Scope { mute: m, .. }
            | Source::Sealed { mute: m, .. } => *m = Mute(Mute::CLEAR_OUTER),
        }
        self
    }

    /// Apply enclosing subtree mutes in [`crate::Ui::look`]: unions `outer`
    /// unless [`Self::unmuted`] was called on `self`, and strips the internal
    /// opt-out bit so bound looks carry normalized public mute bits only.
    #[inline]
    pub(crate) const fn apply_outer_mute(mut self, outer: Mute) -> Self {
        let m = match &mut self.source {
            Source::Bare { mute, .. }
            | Source::Scope { mute, .. }
            | Source::Sealed { mute, .. } => mute,
        };
        if (m.0 & Mute::CLEAR_OUTER) != 0 {
            m.0 &= !Mute::CLEAR_OUTER;
        } else {
            m.0 |= outer.bits();
        }
        self
    }

    /// Raw internal mute field including any pending `CLEAR_OUTER` flag.
    const fn raw_mute(self) -> Mute {
        match self.source {
            Source::Bare { mute, .. }
            | Source::Scope { mute, .. }
            | Source::Sealed { mute, .. } => mute,
        }
    }

    /// The opt-out [`Mute`] bits active on this look.
    #[must_use]
    pub const fn muted(self) -> Mute {
        Mute(self.raw_mute().bits())
    }

    /// This look with the feel source of `scope` (another look, from
    /// [`Themes::add_scope`] or [`Self::sealed`]), keeping its own blocks and
    /// mute bits.
    #[must_use]
    pub const fn with_scope_of(self, scope: Self) -> Self {
        let chrome = self.chrome();
        let accent = self.accent();
        let mute = self.raw_mute();
        let source = match scope.source {
            Source::Bare { .. } => Source::Bare {
                chrome,
                accent,
                mute,
            },
            Source::Scope { id, .. } => Source::Scope {
                id,
                chrome,
                accent,
                mute,
            },
            Source::Sealed { feel, .. } => Source::Sealed {
                feel,
                chrome,
                accent,
                mute,
            },
        };
        Self { source }
    }

    /// The block its chrome tokens resolve in.
    #[must_use]
    pub const fn chrome(self) -> ChromeBlock {
        match self.source {
            Source::Bare { chrome, .. }
            | Source::Scope { chrome, .. }
            | Source::Sealed { chrome, .. } => chrome,
        }
    }

    /// The block its accent tokens resolve in.
    #[must_use]
    pub const fn accent(self) -> AccentBlock {
        match self.source {
            Source::Bare { accent, .. }
            | Source::Scope { accent, .. }
            | Source::Sealed { accent, .. } => accent,
        }
    }

    /// The palette slot `token` resolves to in this look's blocks.
    #[must_use]
    pub const fn paint(self, token: Token) -> Paint {
        theme::paint(token, self.chrome(), self.accent())
    }

    /// Where this look draws catalog `catalog`'s colours, for a body that
    /// paints several: one state read, with no edge, then const adds
    /// ([`ColourBase::paint`]). A scheme or palette switch rewrites the
    /// slots, so nothing re-runs.
    ///
    /// A scope look with the ambient blocks draws the window's extension
    /// slots. A scope look with the ambient chrome and a fixed accent block
    /// draws them too for each colour the palette does not reach (a chrome
    /// root, a mix of chrome roots), since those slots hold the window's
    /// scheme alone; a colour that reaches an accent token draws its
    /// fallback there, even where the scheme gives it its own value. So in
    /// such a scope a mix over an accent is its token at the mix's alpha,
    /// see-through, beside the opaque mixes of chrome. A look with a fixed
    /// chrome block, a sealed look, or a bare one draws each colour's
    /// fallback: its token in the look's own blocks, at its alpha. A scope
    /// with the ambient chrome reading a catalog the window did not register
    /// stops a debug build; a release build counts it
    /// ([`unregistered_reads`]), logs the first, and draws the fallback.
    #[inline]
    #[must_use]
    pub fn colours<L: Lane>(self, rd: &Rd<'_, L>, catalog: CatalogId) -> ColourBase {
        let (base, beside) = match self.source {
            Source::Scope {
                id,
                chrome: ChromeBlock::AMBIENT,
                accent: AccentBlock::AMBIENT,
                ..
            } => match rd.state(id).colour_base.get()[usize::from(catalog.get())] {
                NO_COLOURS => {
                    unregistered_colours(catalog);
                    (Base::Unregistered, NO_COLOURS)
                }
                slot => (Base::Slot(slot), NO_COLOURS),
            },
            Source::Scope {
                id,
                chrome: ChromeBlock::AMBIENT,
                ..
            } => beside_an_accent(rd, id, catalog),
            _ => (Base::Fallback, NO_COLOURS),
        };
        ColourBase {
            base,
            beside,
            catalog,
            chrome: self.chrome(),
            accent: self.accent(),
        }
    }

    /// Colour `colour` in this look ([`Self::colours`]'s, for one colour).
    #[inline]
    #[must_use]
    pub fn colour<L: Lane>(self, rd: &Rd<'_, L>, colour: Colour) -> Paint {
        self.colours(rd, colour.catalog()).paint(colour)
    }
}

/// Where one look draws one catalog's colours ([`Look::colours`]): the
/// window's extension slots, each colour's fallback, or, under a fixed
/// accent, one or the other by colour.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ColourBase {
    base: Base,
    /// A scope with the ambient chrome and a fixed accent block, of a window
    /// that registered the catalog: its first extension slot, for a colour
    /// the palette does not reach. [`NO_COLOURS`] for any other look. Apart
    /// from [`Base`], and read in its fallback alone: a window's own colours
    /// make no test for it.
    beside: u16,
    catalog: CatalogId,
    chrome: ChromeBlock,
    accent: AccentBlock,
}

/// A [`ColourBase`]'s states.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Base {
    /// An ambient scope of a window that registered the catalog: its first
    /// extension slot.
    Slot(u16),
    /// A look with a fixed block, a sealed look or a bare one: the
    /// fallback, but for the chrome colours of a scope that fixes only its
    /// accent ([`ColourBase::beside`]).
    Fallback,
    /// A scope with the ambient chrome, of a window that did not register
    /// the catalog: the fallback, after the unregistered read is noted.
    Unregistered,
}

/// The base of `catalog`'s colours in scope `id`, which has the ambient
/// chrome and a fixed accent block, and [`ColourBase::beside`] with it. It
/// notes the read of a catalog the window did not register, as an ambient
/// scope's does. Out of line, since no other look runs it.
#[inline(never)]
fn beside_an_accent<L: Lane>(
    rd: &Rd<'_, L>,
    id: StateId<Scope>,
    catalog: CatalogId,
) -> (Base, u16) {
    match rd.state(id).colour_base.get()[usize::from(catalog.get())] {
        NO_COLOURS => {
            unregistered_colours(catalog);
            (Base::Unregistered, NO_COLOURS)
        }
        slot => (Base::Fallback, slot),
    }
}

impl ColourBase {
    /// Colour `colour`: its extension slot, or its fallback token at its
    /// alpha.
    ///
    /// # Panics
    ///
    /// In a debug build, for a colour of another catalog than the base's.
    #[must_use]
    pub const fn paint(self, colour: Colour) -> Paint {
        self.paint_at(colour, u8::MAX)
    }

    /// Colour `colour` at alpha `alpha` more: the alphas multiply, so a
    /// fallback mix keeps its percent under a dim.
    ///
    /// # Panics
    ///
    /// In a debug build, for a colour of another catalog than the base's.
    #[must_use]
    pub const fn paint_at(self, colour: Colour, alpha: u8) -> Paint {
        debug_assert!(
            colour.catalog().get() == self.catalog.get(),
            "a colour is painted through its own catalog's base"
        );
        match self.base {
            Base::Slot(base) => Paint::Palette {
                slot: base + colour.local() as u16,
                alpha,
            },
            Base::Fallback | Base::Unregistered => {
                if self.beside != NO_COLOURS && !colour.reaches_accent() {
                    return Paint::Palette {
                        slot: self.beside + colour.local() as u16,
                        alpha,
                    };
                }
                let slot = match theme::paint(colour.token(), self.chrome, self.accent) {
                    Paint::Palette { slot, .. } => slot,
                    Paint::Literal(_) => unreachable!(),
                };
                Paint::Palette {
                    slot,
                    alpha: ((colour.alpha() as u32 * alpha as u32 + 127) / 255) as u8,
                }
            }
        }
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

/// A widget's props, read in a handler, the cursor query or the text query.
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

/// The text query's props ([`kui_core::phase::Body::text_input`]): a text
/// field reads whether it is a password field from them.
impl<'a> WidgetInput<'a> for TextInputCx<'a> {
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
/// # use kui_widgets::probe::{FEEL, PALETTE, SCHEME};
/// use kui_widgets::Theme;
/// let _ = Theme {
///     scheme: SCHEME,
///     palette: PALETTE,
///     feel: &FEEL,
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
    /// clear colour and the layer behind every segment. `kui::App` passes
    /// it as kui-app's `WindowOptions::background` at startup, so the
    /// window and the theme cannot drift apart.
    #[must_use]
    pub const fn layer_background(&self) -> Color {
        self.scheme.layer_background()
    }

    /// The window's text: `fonts`, and `styles` declared in order, so the
    /// id of style `i` is `kui_text::StyleId::at(i)` (`kui::App::style_id`).
    /// The feel's icons are rastered before the first frame at the two
    /// sizes controls draw them, 12 and 16 points.
    ///
    /// # Panics
    ///
    /// When two of `styles` are equal: the later would take the earlier's
    /// id, and every style after it would move.
    #[must_use]
    pub fn text_config(&self, fonts: Arc<FontLibrary>, styles: &[TextStyle]) -> TextConfig {
        let mut declared = DeclaredStyles::new();
        for (i, style) in styles.iter().enumerate() {
            let id = declared.declare(style);
            assert_eq!(
                id.index(),
                i,
                "Theme::text_config: style {i} equals style {}: declare each style once",
                id.index()
            );
        }
        if let Some(roles) = self.feel.glyphs() {
            for glyph in Glyph::ALL {
                for size in [IconSize::S12, IconSize::S16] {
                    declared.prewarm_icon(roles.icon(glyph), roles.weights(), size.points());
                }
            }
        }
        TextConfig::new(fonts, declared)
    }

    /// Install it in a window, once, with catalog 0 registered alone
    /// ([`Self::install_with`]).
    ///
    /// # Panics
    ///
    /// As [`Self::install_with`].
    pub fn install(&self, lease: &mut Lease<'_>) -> Themes {
        Themes::install(self, lease, &[])
    }

    /// Install it in a window, once, with catalog 0 and `catalogs`
    /// registered: write the chrome and accent blocks into the palette,
    /// and the catalogs' colours after them ([`Catalog::with_colours`]),
    /// insert the root scope (its cells cover every registered catalog's
    /// parts), and register the scheme, palette and feel as the window's
    /// first ([`Themes`]), which the window keeps ([`Themes::of_window`]).
    /// The root's look is [`Themes::look`], which
    /// [`crate::Root::set_look`] gives the window's root; the handle
    /// registers more and switches them. The catalog list is frozen here:
    /// a part or colour of a catalog not listed stops a debug build when
    /// drawn, and every scope keeps the colours' slots for good.
    /// `kui::App` installs with the app's catalogs (`App::catalog`).
    ///
    /// # Panics
    ///
    /// When the feel does not fit ([`Feel::fits`]), lacks a required part
    /// of a listed catalog, two listed catalogs (catalog 0 included)
    /// share an id, or the catalogs declare more than 256 colours in all.
    /// In a debug build, when the window installed a theme already: a
    /// second registry would lay the catalogs' colour slots again under the
    /// first one's scopes (a release build logs it and hands back the
    /// first install's themes). For a second look in the same window, add
    /// a scope to the first install's themes instead
    /// (`Themes::of_window(..)`, then [`Themes::add_scope`]). A window whose
    /// themes were removed installs again; unmount what their scopes drew
    /// first ([`Themes::of_window`]). Never for the built-in blocks, which
    /// fit below [`theme::APP_SLOTS`].
    pub fn install_with(&self, lease: &mut Lease<'_>, catalogs: &[&'static Catalog]) -> Themes {
        Themes::install(self, lease, catalogs)
    }
}
