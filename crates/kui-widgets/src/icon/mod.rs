//! [`Icon`]: one icon in the line of text, and the icons a feel gives the
//! controls' own marks ([`Glyph`], [`GlyphRoles`]).
//!
//! An icon is one glyph of an icon font ([`kui_types::icon::IconSet`]),
//! placed with no shaping ([`PaintCx::icon`]). This crate names no icon
//! set: a feel brings the set its marks are in, an app's catalog the app's.

use std::marker::PhantomData;

use kui_core::layout::Size;
use kui_core::node::{MountSpec, RecordReserve, SegmentSpec};
use kui_core::phase::{Body, Lens, LensAt, MeasureCx, PaintCx, Rd, State, lane};
use kui_records::Paint;
use kui_text::{FontLibrary, icon_em_px};
use kui_types::catalog::CatalogId;
use kui_types::icon::{IconId, IconSet, IconWeight, IconWeights};

use crate::kinds;
use crate::look::WidgetProps;
use crate::segmented::CopyCell;
use crate::theme::{TextRole, Token};
use crate::widget::Widget;

/// The five sizes icons are drawn at, by the em in points.
///
/// Five and no others, so that strokes fall on the grid icon fonts are
/// drawn on and a window keeps few rasters of each. The set is closed by
/// design, so a `match` on it may name every size: another size would be a
/// major version.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub enum IconSize {
    /// 12 points: beside a caption.
    S12,
    /// 16 points: beside body text.
    #[default]
    S16,
    /// 20 points: beside a heading.
    S20,
    /// 24 points.
    S24,
    /// 32 points.
    S32,
}

impl IconSize {
    /// Every size, the smallest first.
    pub const ALL: [Self; 5] = [Self::S12, Self::S16, Self::S20, Self::S24, Self::S32];

    /// Its em, in points.
    #[must_use]
    pub const fn points(self) -> f32 {
        match self {
            Self::S12 => 12.0,
            Self::S16 => 16.0,
            Self::S20 => 20.0,
            Self::S24 => 24.0,
            Self::S32 => 32.0,
        }
    }

    /// The size that stands beside text in `role`.
    #[must_use]
    pub const fn for_text(role: TextRole) -> Self {
        match role {
            TextRole::Caption => Self::S12,
            TextRole::Body | TextRole::Mono | TextRole::Numeric => Self::S16,
            TextRole::Heading => Self::S20,
        }
    }

    /// The largest size up to this one that fits in `room` points at
    /// `scale`, counted in whole device pixels, as the icon's box is
    /// measured: at 1.1x a 12 point box is 13 pixels, 11.8 points.
    fn within(self, room: f32, scale: f32) -> Option<Self> {
        let room = room * scale + 0.01;
        let fits = |size: &Self| *size <= self && (size.points() * scale).round() <= room;
        Self::ALL.into_iter().rev().find(fits)
    }
}

/// A mark the controls draw, by what it says: a feel picks the icon
/// ([`GlyphRoles`]), so a theme's marks are all of one hand.
///
/// More roles may come as later controls ask for marks, so the enum is
/// `non_exhaustive`. A role added with a fallback ([`Self::fallback`]), an
/// older role whose icon a theme that names none draws in its place, is a
/// minor version: every theme still builds. A role added with none is a
/// major version, since every theme must then name its icon.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Glyph {
    /// A closed section, or a menu's way in.
    Disclosure,
    /// An open section, or a choice that opens a list.
    DisclosureOpen,
    /// A choice of one among several, chosen in a list that opens over it:
    /// up and down marks.
    Selector,
    /// Back, or the page before.
    Back,
    /// Forward, or the page after.
    Forward,
    /// Close, dismiss.
    Close,
    /// Chosen.
    Check,
    /// Chosen in part.
    Mixed,
    /// Search.
    Search,
    /// Empty a field.
    Clear,
    /// Add, or one more.
    Add,
    /// Remove, or one less.
    Remove,
    /// More actions.
    More,
    /// A note.
    Info,
    /// A caution.
    Warning,
    /// A failure.
    Error,
    /// Done.
    Success,
    /// Sorted, the least first.
    SortUp,
    /// Sorted, the greatest first.
    SortDown,
    /// The menu.
    Menu,
    /// A handle to drag by.
    Drag,
}

impl Glyph {
    /// The role whose icon a feel that names none for this one draws in
    /// its place, if any: each role's fallback is named here, and on the
    /// role's own doc. A fallback is an older role, which kui-widgets'
    /// build checks, so no chain of them loops. Every role so far has
    /// none, so every feel names each.
    #[must_use]
    pub const fn fallback(self) -> Option<Self> {
        match self {
            Self::Disclosure
            | Self::DisclosureOpen
            | Self::Selector
            | Self::Back
            | Self::Forward
            | Self::Close
            | Self::Check
            | Self::Mixed
            | Self::Search
            | Self::Clear
            | Self::Add
            | Self::Remove
            | Self::More
            | Self::Info
            | Self::Warning
            | Self::Error
            | Self::Success
            | Self::SortUp
            | Self::SortDown
            | Self::Menu
            | Self::Drag => None,
        }
    }

    /// Every glyph, in order.
    pub const ALL: [Self; GLYPHS] = [
        Self::Disclosure,
        Self::DisclosureOpen,
        Self::Selector,
        Self::Back,
        Self::Forward,
        Self::Close,
        Self::Check,
        Self::Mixed,
        Self::Search,
        Self::Clear,
        Self::Add,
        Self::Remove,
        Self::More,
        Self::Info,
        Self::Warning,
        Self::Error,
        Self::Success,
        Self::SortUp,
        Self::SortDown,
        Self::Menu,
        Self::Drag,
    ];
}

/// How many [`Glyph`]s there are: it grows with each role added.
pub const GLYPHS: usize = Glyph::Drag as usize + 1;

/// A feel's icons: which icon each [`Glyph`] is, and the weights all its
/// icons are drawn in ([`crate::Feel::with_glyphs`]).
///
/// Declare one as a `static`: a feel switch compares them by address.
#[derive(Debug)]
pub struct GlyphRoles {
    sets: &'static [&'static IconSet],
    weights: IconWeights,
    icons: [IconId; GLYPHS],
}

impl GlyphRoles {
    /// `icons`, each a [`Glyph`] and its icon, from `sets`, drawn in
    /// `weights`. A role `icons` leaves out takes its fallback's icon
    /// ([`Glyph::fallback`]), so a feel built before a role was added still
    /// builds. All of that is settled here, once: the feel holds one icon a
    /// role, and [`Self::icon`] is one index.
    ///
    /// # Panics
    ///
    /// At compile time in a `static`: when `icons` names a role twice,
    /// leaves out one with no fallback, or names an icon that none of
    /// `sets` holds.
    #[must_use]
    pub const fn new(
        sets: &'static [&'static IconSet],
        weights: IconWeights,
        icons: &[(Glyph, IconId)],
    ) -> Self {
        let mut named = [None; GLYPHS];
        let mut at = 0;
        while at < icons.len() {
            let (glyph, id) = icons[at];
            assert!(
                named[glyph as usize].is_none(),
                "a feel's glyph roles name a Glyph twice"
            );
            assert!(
                held(sets, id),
                "a feel's glyph role names an icon that none of its sets holds"
            );
            named[glyph as usize] = Some(id);
            at += 1;
        }
        Self {
            sets,
            weights,
            icons: resolve(&named, &FALLBACKS),
        }
    }

    /// The icon of `glyph`.
    #[inline]
    #[must_use]
    pub const fn icon(&self, glyph: Glyph) -> IconId {
        self.icons[glyph as usize]
    }

    /// The weights its feel draws icons in.
    #[inline]
    #[must_use]
    pub const fn weights(&self) -> IconWeights {
        self.weights
    }

    /// The sets its icons are in, which a window's fonts must hold.
    #[must_use]
    pub const fn sets(&self) -> &'static [&'static IconSet] {
        self.sets
    }

    /// The first role, and the weight asked for, whose icon `fonts` cannot
    /// draw in that weight nor in any [`IconWeight::NEAREST`] one, as
    /// [`paint_icon`] falls back.
    ///
    /// The library refuses a set with no face and a code point its faces
    /// lack, and [`Self::new`] an index past a set's codes, so that is a set
    /// `fonts` was not built with, whose icons would draw as nothing. An app
    /// checks once, as its window opens.
    #[must_use]
    pub fn missing_in(&self, fonts: &FontLibrary) -> Option<(Glyph, IconWeight)> {
        let em = IconWeights::SMALL_EM;
        let drawn = |id, weight| {
            fonts.icon(id, weight, em).is_some()
                || IconWeight::NEAREST
                    .iter()
                    .any(|&nearest| fonts.icon(id, nearest, em).is_some())
        };
        Glyph::ALL.into_iter().find_map(|glyph| {
            let id = self.icon(glyph);
            [self.weights.regular, self.weights.small]
                .into_iter()
                .find(|&weight| !drawn(id, weight))
                .map(|weight| (glyph, weight))
        })
    }
}

/// Each role's fallback, by role, checked as kui-widgets itself builds
/// ([`older`]), not only in a theme that leaves a role out.
const FALLBACKS: [Option<Glyph>; GLYPHS] = {
    let mut fallbacks = [None; GLYPHS];
    let mut at = 0;
    while at < GLYPHS {
        let glyph = Glyph::ALL[at];
        assert!(
            glyph as usize == at,
            "Glyph::ALL names each role at its index"
        );
        fallbacks[at] = glyph.fallback();
        at += 1;
    }
    older(fallbacks)
};

/// `fallbacks`, each an older role than its own, so no chain of them
/// names a role twice, for every theme at once.
///
/// # Panics
///
/// When a role falls back to itself or to a newer role.
const fn older(fallbacks: [Option<Glyph>; GLYPHS]) -> [Option<Glyph>; GLYPHS] {
    let mut at = 0;
    while at < GLYPHS {
        if let Some(fallback) = fallbacks[at] {
            assert!(
                (fallback as usize) < at,
                "a role's fallback is an older role"
            );
        }
        at += 1;
    }
    fallbacks
}

/// One icon a role: the one `named`, or else its fallback's, following
/// `fallbacks` as far as a named role.
///
/// # Panics
///
/// When a role is named nowhere along its fallbacks.
const fn resolve(
    named: &[Option<IconId>; GLYPHS],
    fallbacks: &[Option<Glyph>; GLYPHS],
) -> [IconId; GLYPHS] {
    // Each is written below, or the build stops.
    let mut icons = [IconId {
        set: CatalogId::TEST,
        index: 0,
    }; GLYPHS];
    let mut role = 0;
    while role < GLYPHS {
        let mut at = role;
        // A fallback chain no longer than the roles: one that loops never
        // reaches a named role.
        let mut steps = 0;
        icons[role] = loop {
            if let Some(id) = named[at] {
                break id;
            }
            match fallbacks[at] {
                Some(fallback) if steps < GLYPHS => at = fallback as usize,
                _ => panic!("a feel's glyph roles leave out a Glyph that has no fallback"),
            }
            steps += 1;
        };
        role += 1;
    }
    icons
}

/// Whether one of `sets` holds `id`.
const fn held(sets: &[&IconSet], id: IconId) -> bool {
    let mut at = 0;
    while at < sets.len() {
        let set = sets[at];
        if set.id.get() == id.set.get() && (id.index as usize) < set.codes.len() {
            return true;
        }
        at += 1;
    }
    false
}

mod sealed {
    pub trait Sealed {}
}

/// Which icon an [`Icon`] is: an [`IconId`], a [`Glyph`] of the feel's, or
/// a lens on an `IconId` cell. Sealed.
pub trait IconSource: sealed::Sealed + Copy + PartialEq + Send + 'static {
    /// Whether the icon is the feel's: then a feel switch can change it.
    #[doc(hidden)]
    const ROLE: bool = false;

    /// The icon now; `None` for a [`Glyph`] under a feel with no icons.
    #[doc(hidden)]
    fn icon(self, rd: &Rd<'_, lane::Paint>, roles: Option<&'static GlyphRoles>) -> Option<IconId>;
}

impl sealed::Sealed for IconId {}
impl IconSource for IconId {
    #[inline]
    fn icon(self, _: &Rd<'_, lane::Paint>, _: Option<&'static GlyphRoles>) -> Option<IconId> {
        Some(self)
    }
}

impl sealed::Sealed for Glyph {}
impl IconSource for Glyph {
    const ROLE: bool = true;

    #[inline]
    fn icon(self, _: &Rd<'_, lane::Paint>, roles: Option<&'static GlyphRoles>) -> Option<IconId> {
        roles.map(|roles| roles.icon(self))
    }
}

impl<S: State, C: CopyCell<IconId>> sealed::Sealed for Lens<S, C> {}
impl<S: State, C: CopyCell<IconId>> IconSource for Lens<S, C> {
    #[inline]
    fn icon(self, rd: &Rd<'_, lane::Paint>, _: Option<&'static GlyphRoles>) -> Option<IconId> {
        Some(rd.field(self).read(rd))
    }
}

impl<S: State, C: CopyCell<IconId>> sealed::Sealed for LensAt<S, C> {}
impl<S: State, C: CopyCell<IconId>> IconSource for LensAt<S, C> {
    #[inline]
    fn icon(self, rd: &Rd<'_, lane::Paint>, _: Option<&'static GlyphRoles>) -> Option<IconId> {
        Some(rd.field_at(self).read(rd))
    }
}

/// One icon, as large as the text it stands beside.
///
/// Its ink is a theme [`Token`], so a change of scheme recolours it and
/// draws nothing again; its weight is the feel's ([`GlyphRoles::weights`])
/// unless given. Bound to a cell, a change of the cell draws this icon
/// again and nothing else. A [`Glyph`] under a feel that names no icons
/// draws nothing.
///
/// It takes the square of its size in layout, and draws the largest
/// [`IconSize`] up to its own that fits the box it is given, centred, on
/// whole device pixels; in a box under 12 points it draws nothing.
///
/// ```
/// use kui_core::cells::Local;
/// use kui_core::phase::StateId;
/// use kui_types::icon::IconId;
/// use kui_widgets::{Glyph, Icon, IconSize, Token, Ui};
///
/// kui_core::state! {
///     struct Row {
///         status: Local<IconId>,
///     }
/// }
///
/// fn view(ui: &mut Ui<'_>, row: StateId<Row>) {
///     // One of the feel's marks.
///     ui.add(Icon::new(Glyph::Search).ink(Token::Muted));
///     // The cell's icon, whichever it is now. `kui::icons` (kui-icons)
///     // has constants for a fixed one.
///     ui.add(Icon::new(Row::status(row)).size(IconSize::S20));
/// }
/// # let _ = view;
/// ```
///
/// It is `Clone` and not `Copy`: a name is a [`Text`](crate::Text), and an
/// icon that says something will carry one.
#[derive(Debug, Clone, PartialEq)]
pub struct Icon<S> {
    source: S,
    size: IconSize,
    ink: Token,
    weight: Option<IconWeight>,
}

impl<S: IconSource> Icon<S> {
    /// `source`'s icon at 16 points, in [`Token::Text`].
    #[must_use]
    pub const fn new(source: S) -> Self {
        Self {
            source,
            size: IconSize::S16,
            ink: Token::Text,
            weight: None,
        }
    }

    /// At `size`, or the largest below it that fits.
    #[must_use]
    pub const fn size(mut self, size: IconSize) -> Self {
        self.size = size;
        self
    }

    /// In `ink`.
    #[must_use]
    pub const fn ink(mut self, ink: Token) -> Self {
        self.ink = ink;
        self
    }

    /// In `weight` at every size, not the feel's. The weight is drawn if
    /// the fonts link it (an app's icon set links its themes' weights, and
    /// those its own kui-icons line names); otherwise the nearest they do.
    #[must_use]
    pub const fn weight(mut self, weight: IconWeight) -> Self {
        self.weight = Some(weight);
        self
    }
}

impl<S: IconSource> Widget for Icon<S> {
    type Body = IconBody<S>;

    fn spec(&self) -> MountSpec {
        MountSpec {
            reserve: RecordReserve::NONE.glyph_run(1),
            ..MountSpec::new(kinds::ICON).segment(SegmentSpec::default())
        }
    }

    fn make() -> Self::Body {
        IconBody(PhantomData)
    }
}

/// [`Icon`]'s body.
pub struct IconBody<S>(PhantomData<fn() -> S>);

impl<S: IconSource> Body for IconBody<S> {
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let scale = cx.scale();
        let side = (rd.widget::<Icon<S>>().size.points() * scale).round() / scale;
        cx.constraints().constrain(Size::new(side, side))
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let props = rd.widget::<Icon<S>>();
        let look = props.look;
        // Only an icon the feel picks, or whose weight it picks, reads the
        // feel's roles, so a feel switch draws those again and no other.
        let roles = if S::ROLE || props.weight.is_none() {
            look.glyphs(rd)
        } else {
            None
        };
        let Some(id) = props.source.icon(rd, roles) else {
            return;
        };
        let weights = match (props.weight, roles) {
            (Some(weight), _) => weight.into(),
            (None, Some(roles)) => roles.weights(),
            (None, None) => IconWeight::Regular.into(),
        };
        let Size { width, height } = cx.size();
        let rect = [0.0, 0.0, width, height];
        let _drawn = paint_icon(cx, rect, id, weights, props.size, look.paint(props.ink));
    }
}

/// Draw icon `id` centred in `rect` (`[x0, y0, x1, y1]`), at the largest
/// [`IconSize`] up to `size` that fits it, in `ink`.
///
/// This is how a control draws an icon on itself, in the ink its
/// [`paint_part`](crate::paint_part) returned.
///
/// The weight is `weights`' for the size in device pixels, or, where the
/// icon's set lacks that weight, the nearest it has: Regular, then Bold,
/// then Fill ([`IconWeight::NEAREST`]). A set may hold only the weights
/// its theme names (kui-icons links one face per weight feature). A
/// fallback changes the look with no error, so the first of each icon and
/// weight is logged at debug level. Returns whether it was drawn: `false`
/// in a box smaller than the smallest size, and when the set lacks the
/// icon.
pub fn paint_icon(
    cx: &mut PaintCx<'_>,
    rect: [f32; 4],
    id: IconId,
    weights: IconWeights,
    size: IconSize,
    ink: Paint,
) -> bool {
    let room = (rect[2] - rect[0]).min(rect[3] - rect[1]);
    let Some(size) = size.within(room, cx.scale()) else {
        return false;
    };
    let px = size.points();
    let weight = weights.at(icon_em_px(px, cx.scale()));
    if cx.icon(rect, id, weight, px, ink) {
        return true;
    }
    for nearest in IconWeight::NEAREST {
        if nearest != weight && cx.icon(rect, id, nearest, px, ink) {
            fell_back(id, weight, nearest);
            return true;
        }
    }
    false
}

/// Log, once per icon and weight asked for, that `id` was drawn in `drawn`
/// for want of `asked`. With debug logging off it is one level check
/// (and nothing in a release build: the workspace caps its level at warn
/// there); with it on, a short lock and scan of the icons said so far.
#[cold]
fn fell_back(id: IconId, asked: IconWeight, drawn: IconWeight) {
    use std::sync::{Mutex, PoisonError};
    if !tracing::enabled!(tracing::Level::DEBUG) {
        return;
    }
    static SAID: Mutex<Vec<(IconId, IconWeight)>> = Mutex::new(Vec::new());
    let mut said = SAID.lock().unwrap_or_else(PoisonError::into_inner);
    if said.contains(&(id, asked)) {
        return;
    }
    said.push((id, asked));
    drop(said);
    tracing::debug!(
        ?id,
        ?asked,
        ?drawn,
        "an icon's set lacks the weight asked for: drawn in the nearest it has"
    );
}

#[cfg(test)]
mod tests {
    use kui_text::testing::TEST_ICONS;
    use kui_types::icon::{IconId, IconSet, IconWeight, IconWeights};

    use super::{FALLBACKS, GLYPHS, Glyph, GlyphRoles, older, resolve};

    const WEIGHTS: IconWeights = IconWeights {
        regular: IconWeight::Regular,
        small: IconWeight::Regular,
    };
    /// The test set alone: a static, as a feel's sets are.
    static SETS: [&IconSet; 1] = [&TEST_ICONS];

    fn icon(index: u16) -> IconId {
        IconId {
            set: TEST_ICONS.id,
            index,
        }
    }

    /// Every role, each its own icon of four, as a theme names them.
    fn every() -> Vec<(Glyph, IconId)> {
        (Glyph::ALL.iter().zip(0_u16..))
            .map(|(&glyph, at)| (glyph, icon(at % 4)))
            .collect()
    }

    /// The roles a feel names are its icons, each at its role's index, in
    /// any order they are named.
    #[test]
    fn each_role_named_is_its_icon_in_any_order() {
        let mut named = every();
        named.reverse();
        let roles = GlyphRoles::new(&SETS, WEIGHTS, &named);
        for (glyph, id) in every() {
            assert_eq!(roles.icon(glyph), id, "{glyph:?}");
        }
    }

    /// A role a feel leaves out takes its fallback's icon, along a chain
    /// as far as a named role; the roles named keep their own.
    #[test]
    fn a_role_left_out_takes_its_fallbacks_icon() {
        let mut named = [Some(icon(0)); GLYPHS];
        let mut fallbacks = [None; GLYPHS];
        named[Glyph::Selector as usize] = Some(icon(3));
        // Back falls back to Forward, which falls back to Selector.
        named[Glyph::Back as usize] = None;
        named[Glyph::Forward as usize] = None;
        fallbacks[Glyph::Back as usize] = Some(Glyph::Forward);
        fallbacks[Glyph::Forward as usize] = Some(Glyph::Selector);
        // Named, Close keeps its own icon though it has a fallback.
        named[Glyph::Close as usize] = Some(icon(2));
        fallbacks[Glyph::Close as usize] = Some(Glyph::Selector);
        let icons = resolve(&named, &fallbacks);
        assert_eq!(icons[Glyph::Back as usize], icon(3));
        assert_eq!(icons[Glyph::Forward as usize], icon(3));
        assert_eq!(icons[Glyph::Close as usize], icon(2));
        assert_eq!(icons[Glyph::Disclosure as usize], icon(0));
    }

    /// Every role so far has no fallback: every feel names each.
    #[test]
    fn no_role_has_a_fallback_yet() {
        assert_eq!(FALLBACKS, [None; GLYPHS]);
    }

    /// A fallback to an older role is kept as it is.
    #[test]
    fn a_fallback_to_an_older_role_is_kept() {
        let mut fallbacks = [None; GLYPHS];
        fallbacks[Glyph::Forward as usize] = Some(Glyph::Back);
        assert_eq!(older(fallbacks), fallbacks);
    }

    #[test]
    #[should_panic(expected = "a role's fallback is an older role")]
    fn a_fallback_to_a_newer_role_is_refused() {
        let mut fallbacks = [None; GLYPHS];
        fallbacks[Glyph::Back as usize] = Some(Glyph::Forward);
        let _ = older(fallbacks);
    }

    #[test]
    #[should_panic(expected = "a role's fallback is an older role")]
    fn a_fallback_to_itself_is_refused() {
        let mut fallbacks = [None; GLYPHS];
        fallbacks[Glyph::Back as usize] = Some(Glyph::Back);
        let _ = older(fallbacks);
    }

    #[test]
    #[should_panic(expected = "a feel's glyph roles name a Glyph twice")]
    fn a_role_named_twice_is_refused() {
        let mut named = every();
        named.push((Glyph::Check, icon(1)));
        let _ = GlyphRoles::new(&SETS, WEIGHTS, &named);
    }

    #[test]
    #[should_panic(expected = "a feel's glyph roles leave out a Glyph that has no fallback")]
    fn a_role_left_out_with_no_fallback_is_refused() {
        let named: Vec<_> = (every().into_iter())
            .filter(|&(glyph, _)| glyph != Glyph::Drag)
            .collect();
        let _ = GlyphRoles::new(&SETS, WEIGHTS, &named);
    }

    /// Fallbacks that loop never reach a named role.
    #[test]
    #[should_panic(expected = "a feel's glyph roles leave out a Glyph that has no fallback")]
    fn fallbacks_that_loop_are_refused() {
        let mut named = [Some(icon(0)); GLYPHS];
        let mut fallbacks = [None; GLYPHS];
        named[Glyph::Back as usize] = None;
        named[Glyph::Forward as usize] = None;
        fallbacks[Glyph::Back as usize] = Some(Glyph::Forward);
        fallbacks[Glyph::Forward as usize] = Some(Glyph::Back);
        let _ = resolve(&named, &fallbacks);
    }
}
