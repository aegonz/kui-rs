//! T3: real kui-canary windows on the owner's Mac (owner-run: opens windows).

pub mod display;
pub mod frames;
pub mod gaps;
pub mod glass;
pub mod latch;
pub mod load;
pub mod plant;
pub mod pointer;
pub mod reserve;
pub mod resize;
mod runner;
pub mod stages;
pub mod startup;

pub use runner::{
    NO_WINDOWS_ENV, PARK_MIN_PUBLISHES, PARK_THRESHOLD, T3Config, T3Run, active_displays, run_t3,
};
