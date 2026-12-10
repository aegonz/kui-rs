//! KUI's numbers in the user's locale.
//!
//! [`Fixed`] is the one exact decimal for every amount in KUI: an `i64` and
//! a count of decimals, with no `f64` on the way. It lives here, below the
//! core, so code that formats and parses numbers for a locale works on it
//! without depending on the core. kui-core re-exports it and [`MAX_SCALE`]
//! from its `numeric` module, so every path that named them there still
//! does, and keeps its own zero-allocation formatting of it (`Num::scaled`)
//! and its tick schedules (`Steps`).
//!
//! **std only.** The crate depends on nothing, KUI's or another's, and has
//! no platform code, so everything here runs and is tested on any platform.
//! kui-core's dependency gate (`tests/dependency_gate.rs`) holds it to that.

mod fixed;

pub use fixed::{Fixed, MAX_SCALE};
