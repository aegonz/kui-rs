//! The only calls kui-persist makes to the system directly, on Apple
//! targets: the ordering sync (`F_BARRIERFSYNC`), which std has no call
//! for, and a plain `fsync` for a volume that refuses `F_FULLFSYNC` (std's
//! `sync_all` there). Declared here rather than taken from a binding crate,
//! so kui-persist stays std, serde and serde_json only.

use std::ffi::c_int;
use std::fs::File;
use std::io;
use std::os::fd::AsRawFd;

/// `F_BARRIERFSYNC` from `<sys/fcntl.h>`.
const F_BARRIERFSYNC: c_int = 85;

#[allow(unsafe_code)] // FFI; the crate root denies unsafe_code.
unsafe extern "C" {
    fn fcntl(fd: c_int, cmd: c_int, ...) -> c_int;
    fn fsync(fd: c_int) -> c_int;
}

/// `fcntl(F_BARRIERFSYNC)` on `file`: its data reaches the drive before
/// any write issued after it, with no flush of the drive's cache.
#[allow(unsafe_code)] // FFI; the crate root denies unsafe_code.
pub(crate) fn barrier(file: &File) -> io::Result<()> {
    retry(|| {
        // SAFETY: the descriptor belongs to `file`, which stays open for the
        // call; F_BARRIERFSYNC reads its third argument as an int it ignores
        // (passed as 0, so the variadic read is defined) and reads or writes
        // no memory of this process.
        unsafe { fcntl(file.as_raw_fd(), F_BARRIERFSYNC, 0 as c_int) }
    })
}

/// A plain `fsync` on `file`.
#[allow(unsafe_code)] // FFI; the crate root denies unsafe_code.
pub(crate) fn plain_sync(file: &File) -> io::Result<()> {
    retry(|| {
        // SAFETY: the descriptor belongs to `file`, which stays open for the
        // call; fsync reads or writes no memory of this process.
        unsafe { fsync(file.as_raw_fd()) }
    })
}

/// Runs `call` until it is not interrupted by a signal; -1 is its error.
fn retry(mut call: impl FnMut() -> c_int) -> io::Result<()> {
    loop {
        if call() != -1 {
            return Ok(());
        }
        let e = io::Error::last_os_error();
        if e.kind() != io::ErrorKind::Interrupted {
            return Err(e);
        }
    }
}
