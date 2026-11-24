//! First light: the new renderer in a real window, with each frame's
//! presented time, so the new path's latency exists as a number before the
//! host split.
//!
//! - [`args`]: the flags, one measured arm per run.
//! - [`record`]: the per-frame records and the summary math (target,
//!   lateness, stretches, coverage), headless.
//! - [`glyph_read`]: a glyph scene's per-frame glyph work and its summary
//!   (the first-use waits, misses by class, the echo), headless.
//! - [`scene`]: the bars and the crosshair, and when the bars change.
//! - `glyph_scene` (feature `metrics`): the glyph read's scenes, the scroll
//!   and the echo, on the product's keys.
//! - [`placement`]: where the window goes, and whether a run stayed on the
//!   display it named (a run that did not is refused).
//! - [`threads`]: the per-thread CPU table (the process's threads' CPU
//!   between two censuses, by group, as a share of a core).
//! - `trail` (feature `first-light`, macOS): the `--trailing-pass` arm's
//!   timestamped pass after each frame's copy.
//! - `window` (feature `first-light`, macOS): the demo window on kui-host.
//!   winit's main thread feeds kui-host's event channel, and kui-host's
//!   window loop (`WindowLoop`) drives the demo's UI core on the window's
//!   frame thread; the core writes the run's files. Until the new core
//!   exists, the demo stands in for it as the loop's user.

pub mod args;
pub mod glyph_read;
#[cfg(feature = "metrics")]
pub mod glyph_scene;
pub mod placement;
pub mod record;
pub mod scene;
pub mod threads;
#[cfg(all(feature = "first-light", target_os = "macos"))]
pub mod trail;
#[cfg(all(feature = "first-light", target_os = "macos"))]
pub mod window;

/// WindowServer's CPU share in percent from `ps -A -c -o %cpu=,comm=`
/// output (a quiet machine has it under 10 % before a timed run).
pub fn windowserver_cpu(ps: &str) -> Option<f64> {
    ps.lines().find_map(|line| {
        let (cpu, command) = line.trim().split_once(char::is_whitespace)?;
        (command.trim() == "WindowServer")
            .then(|| cpu.parse().ok())
            .flatten()
    })
}
