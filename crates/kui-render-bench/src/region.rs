//! The allocation-region tag the counting allocator reads.
//!
//! PLACEHOLDER until R1a's `kui_render::regions` lands: the renderer's wgpu
//! facade must set the same tag this module reads, so on the rebase onto
//! R1a this module re-exports R1a's type and guard instead.

use std::cell::Cell;

/// Regions, including the untracked one.
pub const REGIONS: usize = 4;

/// Where an allocation on the frame thread is counted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Region {
    /// Not counted.
    None = 0,
    /// KUI's own work: the scene's apply, encode and submit around wgpu.
    Own = 1,
    /// Inside a wgpu call.
    Wgpu = 2,
    /// The bench's measurement (timestamps, sentinels, probes).
    Measure = 3,
}

thread_local! {
    // A const-initialised `Cell<u8>` has no destructor, so reading it from
    // inside the allocator registers nothing and allocates nothing.
    static REGION: Cell<u8> = const { Cell::new(Region::None as u8) };
}

/// This thread's region tag.
#[inline]
pub fn current() -> u8 {
    REGION.try_with(Cell::get).unwrap_or(Region::None as u8)
}

/// Restores the previous region when dropped.
#[must_use = "the region ends when the guard drops"]
pub struct RegionGuard(u8);

impl Region {
    /// Count this thread's allocations in `self` until the guard drops.
    pub fn enter(self) -> RegionGuard {
        RegionGuard(
            REGION
                .try_with(|cell| cell.replace(self as u8))
                .unwrap_or(Region::None as u8),
        )
    }
}

impl Drop for RegionGuard {
    fn drop(&mut self) {
        let _ = REGION.try_with(|cell| cell.set(self.0));
    }
}
