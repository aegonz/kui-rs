//! KUI's component layer: the view builder and the containers.
//!
//! A [`Component`] describes its view with a [`Ui`], the scoped builder:
//! each call names one node under the current parent, and a container's
//! call takes a closure that names its children, nested, so a view is one
//! depth-first pass over Rust's own `if`, `match` and `for`.
//!
//! ```
//! use kui_core::layout::Flex;
//! use kui_core::phase::{lane, Rd};
//! use kui_widgets::{Component, Ui};
//!
//! /// A list item: a component, so an equal one is skipped whole.
//! #[derive(PartialEq)]
//! struct Item {
//!     id: u64,
//! }
//!
//! impl Component for Item {
//!     fn view(&self, _rd: &Rd<'_, lane::Build>, _ui: &mut Ui<'_>) {}
//! }
//!
//! #[derive(PartialEq)]
//! struct Screen {
//!     ids: Vec<u64>,
//!     banner: bool,
//! }
//!
//! impl Component for Screen {
//!     fn view(&self, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
//!         ui.column(Flex::column().gap(12.0), |ui| {
//!             // An `if` that adds a node moves no other node.
//!             if self.banner {
//!                 ui.add(Item { id: 0 });
//!             }
//!             ui.flex(1).column(Flex::column(), |ui| {
//!                 for &id in &self.ids {
//!                     // Keyed by id, an item keeps its node on a reorder.
//!                     ui.key(id).add(Item { id });
//!                 }
//!             });
//!         });
//!     }
//! }
//! ```
//!
//! **What a change costs.** The component that read the change re-runs
//! its Build: one props compare for each node of its own view
//! (`Visits::compares`), and the lanes of the unequal ones. A nested
//! container's children are named by the Build that names the container,
//! so they are compared each time it runs; a component's children are
//! named by its own Build, so an equal component is skipped whole. A
//! container's Measure and Place run when its configuration, its child
//! list or a child's size changes. A warm Build allocates nothing.
//!
//! **Keys** are call sites, read as text ([`Ui`]): the same in every build
//! profile.

#![forbid(unsafe_code)]

mod container;
mod key;
#[cfg(feature = "metrics")]
pub mod metrics;
mod ui;
mod widget;

#[cfg(test)]
mod tests;

pub use container::Container;
#[doc(hidden)]
pub use key::key_at;
pub use ui::{Next, Ui};
pub use widget::{Component, Root, View, Widget};
