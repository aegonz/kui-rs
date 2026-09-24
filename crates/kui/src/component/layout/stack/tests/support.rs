//! Helpers and fixtures shared across the `stack` test submodules.
//!
//! Re-exports everything in the parent `stack` module scope and the
//! shared support imports (Environment, `FlexItemStyle`, `StyleContext`,
//! etc.) so each cluster file's only `use` line is
//! `use super::support::*;`. No test was modified or removed.

#![allow(dead_code)] // submodules may not use every fixture

pub(super) use super::super::*;
pub(super) use crate::environment::Environment;
pub(super) use crate::layout::{FlexItemStyle, Flexibility, Length, Point};
pub(super) use crate::responsive::StyleContext;

// layout-v2: `Element::layout` takes `BoxConstraints`. The fixtures below were
// originally written against the legacy per-axis `SizeConstraint` shape; the
// rigid fixtures now clamp their natural size directly via
// `constraints.constrain` (equivalent to the old `proposal.resolve`), while
// `ExpandableElement` recovers the per-axis `SizeConstraint` via the prod
// `axis_constraint` helper (in scope through the `super::super::*` glob).

/// A simple element that resolves to a fixed natural size. Used by
/// every cluster as the baseline rigid child.
pub(super) struct FixedSizeElement {
    pub size: Size,
    pub id: ElementId,
}

impl Element for FixedSizeElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        constraints.constrain(self.size)
    }

    fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

    fn element_id(&self) -> ElementId {
        self.id
    }
}

pub(super) fn make_fixed_element(width: f32, height: f32) -> ElementNode {
    // Create a simple element with fixed size
    ElementNode::new(FixedSizeElement {
        size: Size::new(width, height),
        id: ElementId::new(),
    })
}

/// Spacer-like element used by `flex_layout` and `cross_fill`: fills
/// all available space on both axes (respecting an optional minimum),
/// and reports `Flexibility::Expandable`.
pub(super) struct ExpandableElement {
    pub min_size: f32,
    pub id: ElementId,
}

impl Element for ExpandableElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        let width_proposal = axis_constraint(constraints.min.width, constraints.max.width);
        let height_proposal = axis_constraint(constraints.min.height, constraints.max.height);
        // Expandable elements fill all available space, respecting minimum
        let width = match width_proposal {
            SizeConstraint::Exact(v) => v.max(self.min_size),
            SizeConstraint::AtMost(v) => v.max(self.min_size),
            SizeConstraint::Unconstrained => self.min_size,
        };
        let height = match height_proposal {
            SizeConstraint::Exact(v) => v.max(self.min_size),
            SizeConstraint::AtMost(v) => v.max(self.min_size),
            SizeConstraint::Unconstrained => self.min_size,
        };
        Size::new(width, height)
    }

    fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

    fn flexibility(&self) -> Flexibility {
        Flexibility::Expandable
    }

    // Models a real `Spacer`, which fills (and opts into cross-fill on) every
    // axis. The stack uses this to decide MAIN-axis grow candidacy for
    // expandable children, so a faithful stand-in must report it — otherwise
    // it reads as a cross-only fill and is (correctly) excluded from main grow.
    fn wants_fill(&self, _axis: crate::layout::Axis) -> bool {
        true
    }

    fn element_id(&self) -> ElementId {
        self.id
    }
}

pub(super) fn make_expandable_element(min_size: f32) -> ElementNode {
    ElementNode::new(ExpandableElement {
        min_size,
        id: ElementId::new(),
    })
}

/// Fixed-size element that also reports a typographic baseline. Used by
/// the baseline-alignment tests to stand in for a `TextElement` without
/// needing the text shaping pipeline.
pub(super) struct BaselineElement {
    pub size: Size,
    pub first_baseline: f32,
    pub last_baseline: f32,
    pub id: ElementId,
}

impl Element for BaselineElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        constraints.constrain(self.size)
    }

    fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

    fn first_baseline(&self) -> Option<f32> {
        Some(self.first_baseline)
    }

    fn last_baseline(&self) -> Option<f32> {
        Some(self.last_baseline)
    }

    fn element_id(&self) -> ElementId {
        self.id
    }
}

pub(super) fn make_baseline_element(
    width: f32,
    height: f32,
    first_baseline: f32,
    last_baseline: f32,
) -> ElementNode {
    ElementNode::new(BaselineElement {
        size: Size::new(width, height),
        first_baseline,
        last_baseline,
        id: ElementId::new(),
    })
}
