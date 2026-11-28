//! What the app supplies: its tiles ([`Tiles`]), and each kind's sizing.

use kui_core::phase::{Rd, lane};
use kui_widgets::{ScrollAxes, Ui};

use crate::frame::Tiers;
use crate::tile::{TileId, TileKind};

/// How a tile's content fits its box.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Overflow {
    /// The content is laid out in exactly the box: it must fit, and its
    /// tiers do the work. What does not is cut at the frame's inner rect
    /// and counted by kui-core's overflow counter (its `counters` feature,
    /// `Visits::overflows`): a test of a `Fit` kind holds it at 0 over
    /// the frames that lay the content out. A count of 0 proves no placed
    /// child left its parent and no text exceeded its bound; text an
    /// ellipsis cut, and a leaf that clamps itself, are not counted.
    #[default]
    Fit,
    /// The content is laid out within the box (at most its size, so text
    /// ellipsizes and flex shares it), and what still overflows is cut at
    /// the tile's inner edge: the chassis's inner rect, the header strip
    /// included.
    Clip,
    /// The content scrolls along these axes, with a scroll state of its
    /// own, which the dashboard keeps for the tile
    /// ([`crate::DashState::scroll_state`]). At its ends the wheel goes on
    /// to the page.
    Scroll(ScrollAxes),
}

/// What starts a tile's drag.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DragFrom {
    /// Its header strip.
    #[default]
    Header,
    /// Anywhere in the tile its content does not claim.
    Anywhere,
}

/// Which of a tile's edges resize it: a set of [`Self::E`], [`Self::S`]
/// and [`Self::SE`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Handles(u8);

impl Handles {
    /// None: a tile of a fixed size.
    pub const NONE: Self = Self(0);
    /// The right edge.
    pub const E: Self = Self(1);
    /// The bottom edge.
    pub const S: Self = Self(1 << 1);
    /// The bottom-right corner.
    pub const SE: Self = Self(1 << 2);
    /// All three.
    pub const ALL: Self = Self(0b111);

    /// The handles of both sets.
    #[must_use]
    pub const fn with(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Whether it holds every handle of `other`.
    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }
}

impl Default for Handles {
    fn default() -> Self {
        Self::ALL
    }
}

/// A tile kind's sizing: the span it is added with, its tiers, how its
/// content fits, its header, what starts its drag and which edges resize
/// it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sizing {
    span: [u16; 2],
    tiers: Tiers,
    overflow: Overflow,
    header: f32,
    drag: DragFrom,
    handles: Handles,
}

impl Sizing {
    /// A kind added `w` columns wide and `h` rows tall at the widest
    /// breakpoint (a narrower one scales the width to its columns): one
    /// tier, content that fits its box, no header, dragged from its
    /// header, every handle.
    ///
    /// # Panics
    ///
    /// When `w` or `h` is 0.
    #[must_use]
    pub const fn new(w: u16, h: u16) -> Self {
        assert!(w >= 1 && h >= 1, "a tile spans one cell at least");
        Self {
            span: [w, h],
            tiers: Tiers::ONE,
            overflow: Overflow::Fit,
            header: 0.0,
            drag: DragFrom::Header,
            handles: Handles::ALL,
        }
    }

    /// With its content fitting its box as `overflow` says.
    #[must_use]
    pub const fn with_overflow(mut self, overflow: Overflow) -> Self {
        self.overflow = overflow;
        self
    }

    /// With the tiers its content is built at.
    #[must_use]
    pub const fn with_tiers(mut self, tiers: Tiers) -> Self {
        self.tiers = tiers;
        self
    }

    /// With a header strip `height` points tall at its top, which
    /// [`Tiles::header`] fills; 0 for none. A height that is not finite
    /// and positive is 0.
    #[must_use]
    pub const fn with_header(mut self, height: f32) -> Self {
        self.header = if height.is_finite() && height > 0.0 {
            height
        } else {
            0.0
        };
        self
    }

    /// With its drag started from `drag`.
    #[must_use]
    pub const fn with_drag(mut self, drag: DragFrom) -> Self {
        self.drag = drag;
        self
    }

    /// With `handles` resizing it.
    #[must_use]
    pub const fn with_handles(mut self, handles: Handles) -> Self {
        self.handles = handles;
        self
    }

    /// The span it is added with at the widest breakpoint: columns, rows.
    #[must_use]
    pub const fn span(&self) -> [u16; 2] {
        self.span
    }

    /// Its tiers.
    #[must_use]
    pub const fn tiers(&self) -> Tiers {
        self.tiers
    }

    /// How its content fits its box.
    #[must_use]
    pub const fn overflow(&self) -> Overflow {
        self.overflow
    }

    /// Its header's height in points, 0 for none.
    #[must_use]
    pub const fn header(&self) -> f32 {
        self.header
    }

    /// What starts its drag.
    #[must_use]
    pub const fn drag(&self) -> DragFrom {
        self.drag
    }

    /// The edges that resize it.
    #[must_use]
    pub const fn handles(&self) -> Handles {
        self.handles
    }
}

/// A tile's tier: the number of its kind's tier thresholds its box
/// reaches, 0 below the first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Tier(pub u8);

/// What a tile's content is built with. A tile's content is a component
/// with this as its props, so it builds again only when one of them
/// changes: a resize that keeps the tier builds nothing in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TileAt {
    /// The tile.
    pub id: TileId,
    /// Its kind.
    pub kind: TileKind,
    /// The tier its box reaches.
    pub tier: Tier,
}

/// The app's tiles: what each kind is, and what it shows.
///
/// A small `Copy` value (a unit struct, or a handle to the app's tables):
/// it is part of the [`crate::Dashboard`]'s props, compared whenever the
/// dashboard is named, and each tile's content holds it.
pub trait Tiles: Copy + PartialEq + Send + 'static {
    /// The sizing of `kind`; `None` for a kind the app does not know,
    /// which [`crate::DashState::add`] refuses. Keep it pure, cheap and
    /// constant for a kind (a `const` per kind is best): it runs in each
    /// tile's Build, Measure and Place, read by no tracked state, so a
    /// sizing that changed under the same `Tiles` value would not be seen.
    fn sizing(&self, kind: TileKind) -> Option<Sizing>;

    /// Name tile `at`'s content, built at `at.tier` and laid out in its
    /// box as its kind's [`Overflow`] says. It runs as its own component:
    /// what it reads through `rd` builds it again, and nothing else does
    /// but a new tier.
    fn view(&self, at: TileAt, rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>);

    /// Name tile `at`'s header, in the strip its kind's sizing gives
    /// ([`Sizing::with_header`]); by default nothing. Name one root: each
    /// is laid out in the whole strip, at its origin, so a second would
    /// sit on the first (put a row or a stack in it for more).
    fn header(&self, at: TileAt, rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        let _ = (at, rd, ui);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[should_panic(expected = "a tile spans one cell at least")]
    fn a_sizing_spans_a_cell_at_least() {
        let _ = Sizing::new(0, 2);
    }

    #[test]
    fn a_sizing_keeps_what_it_is_given() {
        let sizing = Sizing::new(3, 2)
            .with_overflow(Overflow::Clip)
            .with_header(24.0)
            .with_drag(DragFrom::Anywhere)
            .with_handles(Handles::E.with(Handles::S));
        assert_eq!(sizing.span(), [3, 2]);
        assert_eq!(sizing.overflow(), Overflow::Clip);
        assert_eq!(sizing.header(), 24.0);
        assert_eq!(sizing.drag(), DragFrom::Anywhere);
        assert!(sizing.handles().contains(Handles::S));
        assert!(!sizing.handles().contains(Handles::SE));
        for bad in [f32::NAN, -1.0, f32::INFINITY] {
            assert_eq!(Sizing::new(1, 1).with_header(bad).header(), 0.0);
        }
        assert_eq!(Handles::default(), Handles::ALL);
    }
}
