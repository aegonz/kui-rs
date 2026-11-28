//! A tile's resize handles: strips on its right and bottom edges and its
//! bottom-right corner. They are mounted and laid out, but take no input
//! and paint nothing until resizing lands.

use kui_core::layout::Size;
use kui_core::node::MountSpec;
use kui_core::phase::{Body, MeasureCx, Rd, lane};
use kui_widgets::Widget;

use crate::kinds;
use crate::tiles::Handles;

/// The edge a handle resizes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Edge {
    /// The right edge: the tile's width.
    E,
    /// The bottom edge: its height.
    S,
    /// The bottom-right corner: both.
    SE,
}

impl Edge {
    /// The edges, in the order the frame names their handles.
    pub(crate) const ALL: [Self; 3] = [Self::E, Self::S, Self::SE];

    /// The handle in a set that resizes this edge.
    pub(crate) const fn handle(self) -> Handles {
        match self {
            Self::E => Handles::E,
            Self::S => Handles::S,
            Self::SE => Handles::SE,
        }
    }
}

/// A handle's props: its edge.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Handle(pub(crate) Edge);

impl Widget for Handle {
    type Body = HandleBody;

    fn spec(&self) -> MountSpec {
        // No POINTER yet: an inert handle passes the hit to what is under
        // it.
        MountSpec::new(kinds::HANDLE)
    }

    fn make() -> HandleBody {
        HandleBody(())
    }
}

/// A handle's body: the frame sizes it to its strip.
pub struct HandleBody(());

impl Body for HandleBody {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        cx.constraints().min
    }
}
