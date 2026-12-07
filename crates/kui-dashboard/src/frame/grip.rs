//! The grip: a tile's header strip, which the app fills
//! ([`crate::Tiles::header`]) and a drag starts from.

use std::marker::PhantomData;

use kui_core::input::CursorIcon;
use kui_core::layout::Size;
use kui_core::node::{MountSpec, NodeFlags};
use kui_core::phase::{Body, BuildCx, CursorCx, MeasureCx, Rd, lane};
use kui_widgets::{Ui, Widget, WidgetProps};

use crate::kinds;
use crate::tiles::{TileAt, Tiles};

/// The grip's props: the app's tiles and the tile it heads.
#[derive(Clone, Copy, PartialEq)]
pub(crate) struct Grip<A> {
    pub(crate) tiles: A,
    pub(crate) at: TileAt,
}

impl<A: Tiles> Widget for Grip<A> {
    type Body = GripBody<A>;

    fn spec(&self) -> MountSpec {
        MountSpec {
            flags: NodeFlags::POINTER | NodeFlags::CURSOR,
            ..MountSpec::new(kinds::GRIP)
        }
    }

    fn make() -> GripBody<A> {
        GripBody(PhantomData)
    }
}

/// The grip's body: its Build names the app's header, laid out in the
/// strip; over it the cursor is an open hand.
pub struct GripBody<A>(PhantomData<fn() -> A>);

impl<A: Tiles> Body for GripBody<A> {
    fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        let grip = rd.widget::<Grip<A>>();
        grip.tiles
            .header(grip.at, rd, &mut Ui::with_reader(cx.kids(), rd, grip.look));
    }

    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let c = cx.constraints();
        let mut next = cx.first_child();
        while let Some(child) = next {
            next = cx.next_sibling(child);
            let _ = cx.measure(child, c);
        }
        c.min
    }

    fn cursor(&self, _cx: &CursorCx<'_>) -> Option<CursorIcon> {
        Some(CursorIcon::Grab)
    }
}
