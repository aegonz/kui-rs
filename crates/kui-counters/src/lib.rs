//! The counters KUI's measurements read, in a crate that depends on nothing,
//! so it outlives the old core and anything that measures can use it.
//!
//! - [`cpu`]: instructions retired and cycles, of the process and of the
//!   calling thread, read without root (macOS). The timing check
//!   (`scripts/v2-ab-check.sh`) compares the thread's instructions per frame.
//! - [`alloc`]: a counting global allocator. Every allocation is counted
//!   for the thread that makes it, under the region a tag reader names (the
//!   renderer's own work or wgpu's, say), and, once switched on, for the
//!   whole process. perfcheck's `render/*` rows read the regions, the timing
//!   check the process.
//!
//! The binaries that measure (`kui-render-bench`, its benches, `kui-ab`)
//! install the allocator; nothing here runs in a product binary.

pub mod alloc;
pub mod cpu;
