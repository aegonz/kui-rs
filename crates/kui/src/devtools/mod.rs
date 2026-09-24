//! Debug-only live-window devtools channel. Enabled by the `devtools`
//! cargo feature; consumers must additionally gate on `cfg(debug_assertions)`.

pub(crate) mod capture;
mod command;
mod executor;
pub(crate) mod overlay;
mod query;
mod server;

pub(crate) use capture::{ScreenshotGpu, Screenshotter};
pub use command::{DevtoolsCommand, DevtoolsResponse, InteractionState, NodeSummary, Target};
pub use executor::execute;
pub(crate) use overlay::DevtoolsCursor;
/// Resolve a [`Target`] to the centre of its bounds in view space, for
/// positioning the visible cursor overlay. Re-exported `pub(crate)` so the
/// window task can place the overlay marker at the same point the executor
/// injects synthetic input.
pub(crate) use query::resolve_point;
pub use server::{DevtoolsRequest, DevtoolsRequestRx, DevtoolsRequestTx, serve};
