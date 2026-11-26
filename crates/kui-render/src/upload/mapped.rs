//! Persistently mapped shared-storage buffers: the only module of the crate
//! that may use `unsafe` (checked by the `unsafe_stays_in_mapped` gate).
//!
//! A slab is created through wgpu's public API as `MAP_WRITE` with
//! `mapped_at_creation` and unmapped at once, which leaves it zeroed,
//! marked initialized and `Idle` in wgpu-core (so no later lazy clear can
//! overwrite a pointer write, and submissions may use it). On Metal a
//! `MAP_WRITE` buffer is `StorageModeShared` and write-combined, and its
//! `contents()` pointer is fixed for the buffer's life. That pointer is
//! taken once through wgpu-hal and never leaves this module.
//!
//! Writes happen only inside [`MappedSlab::open`], which holds wgpu-core's
//! `as_hal` guard on the buffer for its length: the guard proves the
//! buffer has not been destroyed (its Metal object is alive, so the pointer
//! is valid) and keeps it from being destroyed until the window closes.
//! The window is write-only: write-combined memory is slow to read, and no
//! Rust reference to it is ever made.
//!
//! Off Apple targets wgpu has no Metal hal (`wgpu::hal::api::Metal` exists
//! only under wgpu-hal's `cfg(metal)`, which needs `target_vendor =
//! "apple"`), so every Metal item here is gated to Apple targets and the
//! `elsewhere` stub stands in: no device is Metal, no slab is ever made,
//! and every window takes the queue-write route. Its types are
//! uninhabited, so no slab, and no window into one, can exist there.
#![allow(unsafe_code)]

#[cfg(target_vendor = "apple")]
use std::marker::PhantomData;
#[cfg(target_vendor = "apple")]
use std::ptr::NonNull;

#[cfg(target_vendor = "apple")]
use wgpu::hal::Device as _;
#[cfg(target_vendor = "apple")]
use wgpu::hal::api::Metal;

#[cfg(not(target_vendor = "apple"))]
pub(crate) use elsewhere::{MappedSlab, MappedWindow, is_metal};

/// Whether `device` is a wgpu-core Metal device, so slabs can be mapped.
#[cfg(target_vendor = "apple")]
pub(crate) fn is_metal(device: &wgpu::Device) -> bool {
    // SAFETY: the hal device is only inspected for its presence; nothing is
    // destroyed or retained through it.
    unsafe { device.as_hal::<Metal>() }.is_some()
}

/// A shared-storage buffer and its CPU pointer.
#[cfg(target_vendor = "apple")]
pub(crate) struct MappedSlab {
    buffer: wgpu::Buffer,
    ptr: NonNull<u8>,
    len: u64,
}

#[cfg(target_vendor = "apple")]
// SAFETY: the pointer is only written through inside `open`, which takes
// `&mut self` and holds the buffer's hal guard, so one thread at a time
// writes, whichever thread owns the slab. A `MTLBuffer`'s contents may be
// written from any thread. The slab is not `Sync`.
unsafe impl Send for MappedSlab {}

#[cfg(target_vendor = "apple")]
impl MappedSlab {
    /// A zeroed slab of `size` bytes with `usage | MAP_WRITE`, or `None`
    /// when the device is not Metal (the caller takes the queue-write
    /// route). `STORAGE` or `UNIFORM` usage needs the device's
    /// `MAPPABLE_PRIMARY_BUFFERS`.
    pub(crate) fn new(
        device: &wgpu::Device,
        label: &str,
        size: u64,
        usage: wgpu::BufferUsages,
    ) -> Option<Self> {
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(label),
            size,
            usage: usage | wgpu::BufferUsages::MAP_WRITE,
            mapped_at_creation: true,
        });
        // Zero-filled and initialized by the creation mapping; Idle after.
        buffer.unmap();
        let ptr = {
            // SAFETY: neither the hal device nor the hal buffer is destroyed
            // or retained through these guards; they live for this block.
            let hal_device = unsafe { device.as_hal::<Metal>() }?;
            // SAFETY: as above.
            let hal_buffer = unsafe { buffer.as_hal::<Metal>() }?;
            // SAFETY: the buffer is MAP_WRITE, so shared storage on Metal;
            // the range is the whole buffer. The hal mapping only reads
            // `contents()` and changes no wgpu-core state.
            let mapping = unsafe { hal_device.map_buffer(&hal_buffer, 0..size) }.ok()?;
            mapping.ptr
        };
        Some(Self {
            buffer,
            ptr,
            len: size,
        })
    }

    /// The buffer, for bind groups and copies.
    pub(crate) fn buffer(&self) -> &wgpu::Buffer {
        &self.buffer
    }

    /// Run `write` with a writer into the slab, holding the buffer's hal
    /// guard; `None` (and `write` not run) once the buffer is destroyed.
    ///
    /// The guard holds wgpu-core's snatch lock for reading, so `write` must
    /// make no wgpu call (one could wait on that lock's writer).
    pub(crate) fn open<R>(&mut self, write: impl FnOnce(&mut MappedWindow<'_>) -> R) -> Option<R> {
        // SAFETY: the guard is only held, never used to destroy or retain the
        // raw buffer; while it lives the buffer cannot be snatched.
        let guard = unsafe { self.buffer.as_hal::<Metal>() }?;
        let mut window = MappedWindow {
            ptr: self.ptr,
            len: self.len,
            _guard: PhantomData,
        };
        let result = write(&mut window);
        drop(guard);
        Some(result)
    }
}

/// Write access to a mapped slab while its guard is held.
#[cfg(target_vendor = "apple")]
pub(crate) struct MappedWindow<'a> {
    ptr: NonNull<u8>,
    len: u64,
    _guard: PhantomData<&'a mut ()>,
}

#[cfg(target_vendor = "apple")]
impl MappedWindow<'_> {
    /// Copy `bytes` to `offset`; `false` (nothing written) when the range
    /// passes the slab's end.
    #[inline]
    pub(crate) fn write(&mut self, offset: u64, bytes: &[u8]) -> bool {
        let fits = offset
            .checked_add(bytes.len() as u64)
            .is_some_and(|end| end <= self.len);
        if fits {
            // SAFETY: `offset..offset + len` lies inside the buffer (checked
            // above). The pointer is the buffer's `contents()`, valid while
            // the hal guard `open` holds keeps the Metal buffer alive. The
            // source is a Rust slice, which cannot overlap foreign GPU
            // memory. The completion check orders this write after every
            // GPU read of the range (upload::Uploader), and no Rust
            // reference into the buffer exists.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    bytes.as_ptr(),
                    self.ptr.as_ptr().add(offset as usize),
                    bytes.len(),
                );
            }
        }
        fits
    }
}

/// The stand-in off Apple targets, where wgpu has no Metal hal: the same
/// names, with no slab ever made.
#[cfg(not(target_vendor = "apple"))]
mod elsewhere {
    use std::convert::Infallible;
    use std::marker::PhantomData;

    /// No device is a Metal device here.
    pub(crate) fn is_metal(_device: &wgpu::Device) -> bool {
        false
    }

    /// Uninhabited: [`MappedSlab::new`] never makes one.
    pub(crate) struct MappedSlab(Infallible);

    impl MappedSlab {
        /// Always `None`: the caller takes the queue-write route.
        pub(crate) fn new(
            _device: &wgpu::Device,
            _label: &str,
            _size: u64,
            _usage: wgpu::BufferUsages,
        ) -> Option<Self> {
            None
        }

        pub(crate) fn buffer(&self) -> &wgpu::Buffer {
            match self.0 {}
        }

        pub(crate) fn open<R>(
            &mut self,
            _write: impl FnOnce(&mut MappedWindow<'_>) -> R,
        ) -> Option<R> {
            match self.0 {}
        }
    }

    /// Uninhabited, as no slab exists to open.
    pub(crate) struct MappedWindow<'a>(Infallible, PhantomData<&'a mut ()>);

    impl MappedWindow<'_> {
        #[inline]
        pub(crate) fn write(&mut self, _offset: u64, _bytes: &[u8]) -> bool {
            match self.0 {}
        }
    }
}
