//! Live-window devtools: the debug socket channel, the present-mode
//! override and the late latch's GPU-cost source. The feature also gates
//! the vsync-source override, in `app::vsync_select`.
//!
//! The `devtools` cargo feature is the only compile-time gate. Nothing here
//! checks `cfg(debug_assertions)`, and `kui-test` enables the feature for
//! every build that depends on it, release builds of `kui-canary` included
//! (the owner's present-mode and vsync-source A/Bs are measured on one). At
//! run time the socket server starts only when `KUI_DEVTOOLS` is set, the
//! present-mode override applies only when `KUI_PRESENT_MODE_OVERRIDE` is
//! set, the vsync-source override applies only when `KUI_FORCE_VSYNC` is
//! set to view, cv or grid, and the late latch's GPU cost is pinned to its
//! budget only when `KUI_GPU_COST` is `budget`. Shipping apps leave the
//! feature off.

pub(crate) mod capture;
mod command;
mod executor;
use kui_host::devtools::gpu_cost;
pub(crate) mod overlay;
use kui_host::devtools::present_override;
mod query;
mod server;

pub(crate) use capture::{ScreenshotGpu, Screenshotter};
pub use command::{DevtoolsCommand, DevtoolsResponse, InteractionState, NodeSummary, Target};
pub use executor::execute;
pub use gpu_cost::GpuCostSource;
pub(crate) use overlay::DevtoolsCursor;
pub use present_override::PresentModeOverride;
/// Resolve a [`Target`] to the centre of its bounds in view space, for
/// positioning the visible cursor overlay. Re-exported `pub(crate)` so the
/// window task can place the overlay marker at the same point the executor
/// injects synthetic input.
pub(crate) use query::resolve_point;
pub(crate) use server::request_channel;
pub use server::{DevtoolsClosed, DevtoolsRequest, DevtoolsRequestRx, DevtoolsRequestTx, serve};
