//! First light: the new renderer in a real window, with each frame's
//! presented time, so the new path's latency exists as a number before the
//! host split.
//!
//! - [`args`]: the flags, one measured arm per run.
//! - [`record`]: the per-frame records and the summary math (target,
//!   lateness, stretches, coverage), headless.
//! - [`scene`]: the bars and the crosshair, and when the bars change.
//! - [`placement`]: where the window goes, and whether a run stayed on the
//!   display it named (a run that did not is refused).
//! - `window` (feature `first-light`, macOS): the temporary raw winit host
//!   that runs one arm and writes its files. It is not the host split: it
//!   uses kui-host only for its clean pieces (the Metal layer's tap, the
//!   event clock) and changes none of them.

pub mod args;
pub mod placement;
pub mod record;
pub mod scene;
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
