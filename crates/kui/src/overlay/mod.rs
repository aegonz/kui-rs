//! Overlay system for modals, popups, and tooltips.
//!
//! Public API:
//!
//! - **Types**: [`OverlayKind`], [`OverlayId`], [`Placement`]
//! - **Views**: [`Tooltip`], [`Popup`], [`Modal`] wrappers for declarative overlays
//!
//! See `crates/kui/src/overlay/PROPAGATION.md` for the durable
//! propagation contract: topmost overlays first, `BarrierBehavior::Modal`
//! blocks click-through via a `BarrierElement`, backdrop dismiss uses a
//! press-release sequence, and the same typed barrier scopes Tab traversal.
//! Focus save/restore ownership is configured independently through
//! `FocusScopeBehavior`.
//!
//! # Architecture
//!
//! Overlays live inside the unified reconciler tree. The synthetic
//! `OverlayHostElement` at the root has two children: the user view and
//! the [`OverlayLayerElement`]. The layer owns each overlay's element
//! subtree (and an optional sibling `BarrierElement` for routes with a
//! modal barrier policy), runs lifecycle (`show_with_options` /
//! `update_overlay` / `dismiss*` /
//! `layout_overlays` / `prune_completed_removals`), and
//! exposes the metadata table the host container queries.
//!
//! ```text
//! Window
//!   └── OverlayHostElement                      (synthetic root)
//!         ├── user_view                         (the user view)
//!         └── OverlayLayerElement              (full window)
//!               ├── BarrierElement_0           (typed modal barrier, full-window)
//!               ├── modal_0_content            (centered)
//!               ├── popup_0_content            (anchored)
//!               └── tooltip_0_content
//! ```

mod barrier;
pub mod callout;
pub(crate) mod host;
pub(crate) mod layer;
mod route;
mod scroll_boundary;
mod stack_view;
mod types;
mod views;

pub use callout::{
    ArrowSpec, BeakSide, CalloutStyle, beak_base_offset, beak_side_for, callout_outline,
};
pub use route::{BarrierBehavior, FocusScopeBehavior, OverlayRoute, PopDecision};
pub use stack_view::{OverlayStack, OverlayStackBuilder, OverlayStackElement};
pub use types::{
    OverlayChange, OverlayDismissCallback, OverlayId, OverlayKind, OverlayPopAttemptCallback,
    OverlayRequest, OverlayRequestKey, OverlayShowOptions, OverlayViewFactory, Placement,
    PopupWidth,
};
pub use views::{Modal, ModalElement, Popup, PopupElement, Tooltip, TooltipElement};

#[allow(unused_imports)] // Re-exported for sibling-module visibility.
pub(crate) use barrier::BarrierElement;
#[allow(unused_imports)] // Re-exported for sibling-module visibility.
pub(crate) use host::OverlayHostElement;
#[allow(unused_imports)] // Re-exported for sibling-module visibility.
pub(crate) use layer::{LayerEntry, OverlayLayer, OverlayLayerElement};
#[allow(unused_imports)] // Wired into the overlay layer in a follow-up task.
pub(crate) use scroll_boundary::ScrollBoundaryElement;
