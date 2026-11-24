//! Containers: kui-core's layout bodies, bound as props.

use std::marker::PhantomData;

use kui_core::layout::{AlignBox, Flex, Padding, Size, SizedBox, Stack};
use kui_core::phase::{Body, MeasureCx, PlaceCx, Rd, lane};

/// A layout container's configuration: one of kui-core's layout bodies.
///
/// Its fields configure it ([`Flex`], [`Stack`], [`Padding`],
/// [`SizedBox`], [`AlignBox`]). The builder ([`crate::Ui::container`])
/// binds it as the node's props, and the node's body reads them in
/// Measure and Place, so a changed gap re-runs that container's Measure
/// and Place alone. kui-core's own bodies keep their configuration in
/// their fields, made once, so they would ignore a later change.
///
/// Only the container's Measure and Place run: the node's body is an
/// adapter that calls those two, so a `Container` that also paints,
/// handles input or writes property rows would do none of it, and its
/// node is mounted with no flags and no reserve.
pub trait Container: Body + Copy + PartialEq {}

impl Container for Flex {}
impl Container for Stack {}
impl Container for Padding {}
impl Container for SizedBox {}
impl Container for AlignBox {}

/// A container node's body: `C`'s layout, read from its props.
pub(crate) struct Laid<C>(PhantomData<fn() -> C>);

impl<C> Laid<C> {
    pub(crate) const fn new() -> Self {
        Self(PhantomData)
    }
}

impl<C: Container> Body for Laid<C> {
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        rd.props::<C>().measure(rd, cx)
    }

    fn place(&mut self, rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        let mut container = *rd.props::<C>();
        container.place(rd, cx);
    }
}
