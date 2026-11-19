//! The completion check: has the window's last submission finished?
//!
//! A zero-timeout `device.poll` on the window's own last submission index,
//! under the device's maintain lock ([`DeviceShared`] says why). wgpu
//! signals its device fence with that index inside the same submit, so no
//! other window's submission can stand for it. When the last one is done
//! every earlier one is too: submissions on one queue complete in order for
//! wgpu's fence. A longer timeout blocks through [`DeviceShared::wait`].
//! Every poll counts its wait for the lock in the window's [`LockWaits`].

use std::time::Duration;

use crate::device::{DeviceShared, LockWaits};
use crate::gpu;

/// The window's last submission and how far its frames are known done.
#[derive(Debug, Default)]
pub(crate) struct Completion {
    /// The frame number and index of the last submission.
    last: Option<(u64, wgpu::SubmissionIndex)>,
    /// Every frame at or below this number is complete; 0 is "none yet"
    /// (frame numbers start at 1).
    done_through: u64,
    /// Polls that returned an error other than a timeout.
    pub(crate) poll_errors: u64,
    /// Polls made.
    pub(crate) polls: u64,
}

impl Completion {
    /// Note that frame `frame` was submitted as `index`.
    pub(crate) fn submitted(&mut self, frame: u64, index: wgpu::SubmissionIndex) {
        self.last = Some((frame, index));
    }

    /// Whether frame `frame` is known complete (no poll).
    pub(crate) const fn is_done(&self, frame: u64) -> bool {
        frame <= self.done_through
    }

    /// Every frame at or below this is known complete.
    pub(crate) const fn done_through(&self) -> u64 {
        self.done_through
    }

    /// One poll on the last submission with `timeout` (zero: never
    /// blocks). Returns whether every submission so far is complete.
    pub(crate) fn check(
        &mut self,
        shared: &DeviceShared,
        timeout: Duration,
        waits: &mut LockWaits,
    ) -> bool {
        let Some((frame, index)) = &self.last else {
            return true;
        };
        if self.done_through >= *frame {
            return true;
        }
        self.polls += 1;
        match poll(shared, index, timeout, waits) {
            Ok(()) => {
                self.done_through = *frame;
                true
            }
            Err(wgpu::PollError::Timeout) => false,
            Err(_) => {
                self.poll_errors += 1;
                false
            }
        }
    }

    /// One poll on an earlier submission `index` of frame `frame`, with
    /// `timeout`; whether it is complete.
    pub(crate) fn check_earlier(
        &mut self,
        shared: &DeviceShared,
        frame: u64,
        index: &wgpu::SubmissionIndex,
        timeout: Duration,
        waits: &mut LockWaits,
    ) -> bool {
        if self.is_done(frame) {
            return true;
        }
        self.polls += 1;
        match poll(shared, index, timeout, waits) {
            Ok(()) => {
                self.done_through = self.done_through.max(frame);
                true
            }
            Err(wgpu::PollError::Timeout) => false,
            Err(_) => {
                self.poll_errors += 1;
                false
            }
        }
    }
}

/// One zero-timeout poll on `index`, or a bounded wait for it.
fn poll(
    shared: &DeviceShared,
    index: &wgpu::SubmissionIndex,
    timeout: Duration,
    waits: &mut LockWaits,
) -> Result<(), wgpu::PollError> {
    if timeout.is_zero() {
        let poll = wgpu::PollType::Wait {
            submission_index: Some(index.clone()),
            timeout: Some(Duration::ZERO),
        };
        gpu::poll(shared, poll, waits).map(drop)
    } else {
        gpu::wait(shared, index, timeout, waits)
    }
}
