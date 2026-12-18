//! The new core's headless harness (`testing`).
//!
//! A [`Harness`] steps a [`crate::CoreWindow`] through kui-host's real
//! window loop ([`kui_host::app::headless::HeadlessLoop`]: the loop's own
//! wake slot, event channel, scheduler and presented-time join, with a
//! fake surface and link) on a clock that moves one display refresh a
//! step. At [`Env::PANEL`] it is a 3024 × 1964 pixel window at scale 2 and
//! 120 Hz, the owner's panel; with [`Env::with_pixels`] it also draws with
//! kui-render into a retained target the test reads back.
//!
//! - The window's root body is the harness's argument; cells are made
//!   through the harness ([`Harness::latest`], [`Harness::shared`]), and a
//!   write wakes the window as it would off the UI thread.
//!   [`Harness::edit`] changes the window through a lease outside a frame
//!   and asks for one.
//! - [`Harness::step`] runs one refresh and returns its [`Step`]: frames
//!   presented, builds, clean builds, visits and allocations.
//! - The floors are one line each: [`Harness::assert_idle`],
//!   [`Harness::assert_clean`], [`Harness::assert_no_allocs`] and
//!   [`Harness::assert_visits`].
//! - [`incremental`] is the oracle: incremental equals fresh.
//!
//! Text is deterministic: [`font_library`] is the bundled IBM Plex Sans
//! alone, with no host font, one library per process.
//!
//! The loop runs on the scheduler's slots, unpaced; the harness steps no
//! paced loop yet.

use std::sync::{Arc, OnceLock};

use kui_render::{DeviceOptions, DeviceShared, WindowConfig};
use kui_text::FontLibrary;

mod drawn;
mod floors;
mod harness;
pub mod incremental;
#[cfg(feature = "session")]
pub mod session_load;

pub use drawn::{Drawn, Last, Rec, Seg, Tapped, tap};
pub use floors::ALLOC_WARM_UP;
pub use harness::{CompositeHarness, Env, Harness, KeyEdge, PacedSurface, Step};
pub use kui_core::input::{BlurCause, KeyCode, Modifiers, NamedKey};
pub use kui_counters::alloc::{Counting, Snapshot};
pub use kui_render::regions::AllocRegion;

/// Global allocator tagged with `kui-render`'s region index so
/// [`Harness::assert_no_allocs`] separates app, renderer-own, and wgpu
/// allocations.
pub const fn counting_allocator() -> Counting {
    Counting::tagged(kui_render::regions::current_index)
}

/// Start `device`'s raster worker over `fonts`, as a window of this crate
/// starts it.
///
/// It runs on a `kui-raster` thread at user-interactive QoS, which builds
/// the product's raster source first. For a measurement that drives its
/// own renderer and must raster with that source (first-light's glyph
/// scenes). Dropped, the guard stops the worker and waits for its thread,
/// for 100 ms at most. `None` when the device has a worker already or the
/// thread could not start.
pub fn start_glyph_worker(
    device: &Arc<DeviceShared>,
    fonts: &Arc<FontLibrary>,
) -> Option<GlyphWorkerGuard> {
    crate::glyphs::GlyphWorker::start(device, fonts)
        .map(|worker| GlyphWorkerGuard { _worker: worker })
}

/// A raster worker [`start_glyph_worker`] started: dropping it stops the
/// worker.
pub struct GlyphWorkerGuard {
    _worker: crate::glyphs::GlyphWorker,
}

impl std::fmt::Debug for GlyphWorkerGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GlyphWorkerGuard").finish_non_exhaustive()
    }
}

fn library_slot() -> &'static Arc<FontLibrary> {
    static LIBRARY: OnceLock<Arc<FontLibrary>> = OnceLock::new();
    LIBRARY.get_or_init(|| Arc::new(kui_text::testing::plex_sans()))
}

/// The process's font library: the bundled IBM Plex Sans alone
/// ([`kui_text::testing::plex_sans`]), built once.
pub fn font_library() -> &'static FontLibrary {
    library_slot()
}

/// A shared handle to the process's bundled font library ([`font_library`]),
/// for [`kui_core::phase::TextConfig::new`] and [`Harness::start_glyphs`].
pub fn shared_font_library() -> Arc<FontLibrary> {
    Arc::clone(library_slot())
}

/// The process's GPU device, made once. No adapter is a failure: a test
/// that asks for pixels is never skipped.
///
/// # Panics
///
/// When the machine has no adapter.
pub fn device() -> Arc<DeviceShared> {
    static DEVICE: OnceLock<Arc<DeviceShared>> = OnceLock::new();
    Arc::clone(DEVICE.get_or_init(|| {
        DeviceShared::new(&DeviceOptions::default())
            .unwrap_or_else(|error| panic!("{error}: the harness's pixels need a Metal adapter"))
    }))
}

/// A drawing harness window's capacities: smaller quad, line, row, and segment
/// slabs than [`WindowConfig::default`], keeping its default glyph slab and
/// staging region.
pub fn window_config() -> WindowConfig {
    WindowConfig {
        max_quads: 8192,
        max_lines: 8192,
        max_rows: 256,
        max_segments: 1024,
        ..WindowConfig::default()
    }
}
