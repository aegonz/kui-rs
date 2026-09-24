//! Generic coordination mechanism for KUI components.
//!
//! # Dependency rule
//! This crate depends ONLY on `kui` core. It knows nothing about widgets,
//! dashboards, or any domain. A *shared abstraction lives at the lowest layer
//! common to all its participants* — and coordination participants can be
//! dashboard widgets, shell components, or standalone crates, so the mechanism
//! lives here (above `kui`, below `kui-dashboard`). Feature *definitions*
//! (their `State`/`Event`/`Role`/`Shared`) live in the domain that owns them.
//!
//! # Usage
//! Put one registry in the app `Environment`, then have any component join:
//! ```ignore
//! use std::sync::Arc;
//! use kui_coordination::{FeatureRegistry, ScopeKey};
//!
//! // app root:
//! let app = app.env(Arc::new(FeatureRegistry::new()));
//!
//! // Join once, then read shared fields from a narrow reactive scope:
//! let participant = registry.join::<MyFeature, _>(
//!     ScopeKey::from_raw(group_id),
//!     MyRole::Reader,
//!     |_e| {},
//! );
//! let widget = Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
//!     let value = ctx.read(&participant.shared().some_field);
//!     TextView::new(format!("{value:?}"))
//! });
//! ```

mod feature;
mod participant;
mod registry;
mod scope;
mod session;

#[cfg(test)]
mod test_support;

pub use feature::{Cx, Feature, FeatureId, Outcome, Role, SharedState};
pub use participant::Participant;
pub use registry::FeatureRegistry;
pub use scope::ScopeKey;
pub use session::FeatureSession;
