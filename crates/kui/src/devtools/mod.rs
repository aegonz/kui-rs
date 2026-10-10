//! Live-window devtools: the debug socket channel and the present-mode
//! override.
//!
//! The `devtools` cargo feature is the only compile-time gate. Nothing here
//! checks `cfg(debug_assertions)`, and `kui-test` enables the feature for
//! every build that depends on it, release builds of `kui-canary` included
//! (the owner's present-mode A/B is measured on one). At run time the socket
//! server starts only when `KUI_DEVTOOLS` is set, and the override applies
//! only when `KUI_PRESENT_MODE_OVERRIDE` is set. Shipping apps leave the
//! feature off.

pub(crate) mod capture;
mod command;
mod executor;
pub(crate) mod overlay;
mod present_override;
mod query;
mod server;

pub(crate) use capture::{ScreenshotGpu, Screenshotter};
pub use command::{DevtoolsCommand, DevtoolsResponse, InteractionState, NodeSummary, Target};
pub use executor::execute;
pub(crate) use overlay::DevtoolsCursor;
pub use present_override::PresentModeOverride;
/// Resolve a [`Target`] to the centre of its bounds in view space, for
/// positioning the visible cursor overlay. Re-exported `pub(crate)` so the
/// window task can place the overlay marker at the same point the executor
/// injects synthetic input.
pub(crate) use query::resolve_point;
pub use server::{DevtoolsRequest, DevtoolsRequestRx, DevtoolsRequestTx, serve};
