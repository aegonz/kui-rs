//! How the window's table holds a body: alone in an array, whose box the
//! pool empties at the unmount and fills at the next mount of the same type
//! ([`super::pool`]). The array is the body itself to every lane: same
//! size, same address, no test before a call.

use std::any::Any;

use kui_types::ImeSnapshotLocal;

use super::cx::{BuildCx, Rd};
use super::pool::{self, Pool};
use super::{
    Body, CursorCx, EventCx, InitCx, MeasureCx, PaintCx, PlaceCx, PropsCx, SemanticsCx,
    TextInputCx, Tree, lane, seal,
};
use crate::input::{CursorIcon, Event, Handled};
use crate::layout::Size;

/// A body in the table, as `[Seat<B>; 1]`. Its own type, so the array's
/// [`Body`] is the core's alone.
pub(super) struct Seat<B>(pub(super) B);

/// A window's spare body boxes.
pub(super) type Bodies = Pool<()>;

impl Tree {
    /// `body` in a box of the window's: one its type left, else a new one.
    /// A body of no size needs none.
    #[inline]
    pub(super) fn seat<B: Body>(&mut self, body: B) -> Box<dyn Body> {
        if size_of::<B>() == 0 {
            return Box::new([Seat(body)]);
        }
        let room = self.spare_bodies.take().map(|(room, ())| room);
        pool::boxed(room, Seat(body))
    }

    /// Drop a body whose node left, now, and keep its box, if it has one.
    #[inline]
    pub(super) fn unseat(&mut self, body: Box<dyn Body>) {
        if size_of_val(&*body) > 0 {
            self.spare_bodies.put(body, ());
        }
    }
}

/// `body`'s own value when it is a `B` the table holds.
pub(super) fn seated<B: Body>(body: &dyn Body) -> Option<&B> {
    let [Seat(body)] = (body as &dyn Any).downcast_ref()?;
    Some(body)
}

/// See [`seated`].
#[inline]
pub(super) fn seated_mut<B: Body>(body: &mut dyn Body) -> Option<&mut B> {
    let [Seat(body)] = (body as &mut dyn Any).downcast_mut()?;
    Some(body)
}

// Clippy stops a method the trait gains and this does not hand on: it
// would be the trait's default for every node.
#[deny(clippy::missing_trait_methods)]
impl<B: Body> Body for [Seat<B>; 1] {
    #[inline]
    fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        self[0].0.build(rd, cx);
    }

    #[inline]
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        self[0].0.measure(rd, cx)
    }

    #[inline]
    fn place(&mut self, rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        self[0].0.place(rd, cx);
    }

    #[inline]
    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        self[0].0.paint(rd, cx);
    }

    #[inline]
    fn props(&mut self, rd: &Rd<'_, lane::Props>, cx: &mut PropsCx<'_>) {
        self[0].0.props(rd, cx);
    }

    #[inline]
    fn semantics(&mut self, rd: &Rd<'_, lane::Semantics>, cx: &mut SemanticsCx) {
        self[0].0.semantics(rd, cx);
    }

    #[inline]
    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        self[0].0.event(cx, event)
    }

    #[inline]
    fn cursor(&self, cx: &CursorCx<'_>) -> Option<CursorIcon> {
        self[0].0.cursor(cx)
    }

    #[inline]
    fn text_input(&self, cx: &TextInputCx<'_>) -> Option<ImeSnapshotLocal> {
        self[0].0.text_input(cx)
    }

    #[inline]
    fn init(&mut self, cx: &mut InitCx<'_>) {
        self[0].0.init(cx);
    }

    #[inline]
    fn bound_body(&self, hidden: seal::Hidden) -> Option<&dyn Any> {
        self[0].0.bound_body(hidden)
    }

    #[inline]
    fn bound_body_mut(&mut self, hidden: seal::Hidden) -> Option<&mut dyn Any> {
        self[0].0.bound_body_mut(hidden)
    }
}
