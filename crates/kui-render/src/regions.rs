//! Allocation regions: which side of the split an allocation made on this
//! thread belongs to.
//!
//! The renderer's entry points ([`crate::WindowRenderer::apply`] and the
//! others) enter [`AllocRegion::Own`], and every wgpu call on the frame path
//! goes through the crate's `gpu` facade, which enters [`AllocRegion::Wgpu`]
//! for the call's length. A counting allocator (the bench's, or a test's) reads
//! [`current_index`] to file each allocation. The tag is a const
//! thread-local `Cell`: reading or setting it never allocates, and with no
//! counting allocator installed nothing reads it.

use std::cell::Cell;

/// Where an allocation is counted.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AllocRegion {
    /// Not counted: setup, the app side, anything outside the renderer.
    None = 0,
    /// KUI's own renderer work. Zero per steady frame.
    Own = 1,
    /// Inside a wgpu call. Independent of scene size.
    Wgpu = 2,
    /// Measurement and checks (readbacks, GPU-time reads); never gated.
    Measure = 3,
}

impl AllocRegion {
    /// How many regions there are; counters can be arrays this long.
    pub const COUNT: usize = 4;

    /// Enter this region on the current thread until the guard drops.
    #[must_use = "the region ends when the guard drops"]
    pub fn enter(self) -> RegionGuard {
        let previous = REGION
            .try_with(|cell| cell.replace(self as u8))
            .unwrap_or(0);
        RegionGuard { previous }
    }
}

thread_local! {
    // A const-initialised Cell has no destructor, so a counting allocator
    // may read it from inside `alloc` without registering anything.
    static REGION: Cell<u8> = const { Cell::new(0) };
}

/// The current thread's region as an index below [`AllocRegion::COUNT`]:
/// what a counting allocator reads. Never allocates.
#[inline]
pub fn current_index() -> usize {
    REGION.try_with(Cell::get).unwrap_or(0) as usize
}

/// Restores the previous region when dropped.
#[derive(Debug)]
pub struct RegionGuard {
    previous: u8,
}

impl Drop for RegionGuard {
    fn drop(&mut self) {
        let _ = REGION.try_with(|cell| cell.set(self.previous));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn regions_nest_and_restore() {
        assert_eq!(current_index(), 0);
        {
            let _own = AllocRegion::Own.enter();
            assert_eq!(current_index(), 1);
            {
                let _wgpu = AllocRegion::Wgpu.enter();
                assert_eq!(current_index(), 2);
            }
            assert_eq!(current_index(), 1);
        }
        assert_eq!(current_index(), 0);
    }
}
