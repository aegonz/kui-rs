//! Data-driven components for conditional and list rendering.
//!
//! This module provides components for dynamic UI based on data:
//!
//! - [`If`] / [`if_then`] - Conditional view rendering
//! - [`ForEach`] - Keyed iteration over collections
//! - [`Reactive::scope`] - Transactional fine-grained reactive boundary
//! - [`SceneScope`] - Stable mounted scene boundary with scoped local state
//! - [`SceneSwitch`] - Keyed single-active scene replacement
//! - [`TabContainer`] - Lazy-mounting tab container
//! - [`TabBar`] - Chrome-style tab strip
//! - [`TabStrip`] - Dynamic horizontal container with flex layout
//!
//! # Conditional Rendering
//!
//! ```ignore
//! // If with else branch
//! If::new(
//!     is_loading,
//!     Spinner::new(),
//!     Content::new(data),
//! )
//!
//! // If without else (renders Empty when false)
//! if_then(show_badge, Badge::new("New"))
//! ```
//!
//! # List Rendering
//!
//! ```ignore
//! // Keyed list - efficient updates when items change
//! ForEach::new(
//!     &items,
//!     |item| item.id,           // Key function
//!     |item| ItemRow::new(item), // View function
//! )
//! ```
//!
//! ## Choosing between [`ForEach`] and [`DynForEach`]
//!
//! Both share a single keyed-list backend ([`keyed_list::KeyedListElement`])
//! and accept closures for both the key and view functions; the asymmetry is
//! purely the **return type of the view factory**:
//!
//! | Variant         | Factory return                | When to use                                     |
//! |-----------------|-------------------------------|-------------------------------------------------|
//! | [`ForEach`]     | `impl View` (monomorphic)     | All items render the same view type             |
//! | [`DynForEach`]  | `Box<dyn AnyView>` (erased)   | Items can render *different* view types         |
//!
//! Prefer [`ForEach`] when possible — it avoids the per-item `Box`
//! allocation and lets the compiler monomorphise the rebuild path. Reach for
//! [`DynForEach`] only when the items genuinely produce heterogeneous view
//! types (widget grids that pick a view per `widget_kind`, mixed feeds, etc).
//! The two are kept as distinct types instead of merged because hiding the
//! choice behind a single API would force the boxed path on every caller.
//!
//! # Tab Container
//!
//! ```ignore
//! // Only selected tab is built and mounted
//! TabContainer::new(
//!     selected_index,
//!     vec![tab1_view, tab2_view, tab3_view],
//! )
//! ```
//!
//! # Tab Bar
//!
//! ```ignore
//! // Chrome-style tab strip with click handling
//! TabBar::new(
//!     selected_index,
//!     vec!["Main", "Charts", "Settings"],
//!     |new_idx| selected_state.set(new_idx),
//! )
//! ```

mod conditional;
mod dyn_for_each;
mod dyn_tab_container;
mod dyn_view;
mod for_each;
mod identifiable;
mod keyed_list;
mod lifecycle_scope;
mod reactive_scope;
mod scene;
mod tab_bar;
mod tab_container;
mod tab_strip;

pub use conditional::{If, IfElement, if_then};
pub use dyn_for_each::{DynForEach, DynForEachElement};
pub use dyn_tab_container::{DynTabContainer, DynTabContainerElement};
pub use dyn_view::{DynView, DynViewElement};
pub use for_each::{ForEach, ForEachElement, for_each_identified};
pub use identifiable::Identifiable;
pub use lifecycle_scope::{LifecycleScope, LifecycleScopeElement, OnMountFn, OnUnmountFn};
pub use reactive_scope::{Reactive, ReactiveElement, ReactiveScope};
pub use scene::{SceneScope, SceneScopeElement, SceneSwitch, SceneSwitchElement, StaticSceneScope};
pub use tab_bar::{TabBar, TabBarElement, TabBarStyle};
pub use tab_container::{TabContainer, TabContainerElement};
pub use tab_strip::{TabStrip, TabStripElement};
