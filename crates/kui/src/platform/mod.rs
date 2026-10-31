//! Process-wide OS reads that the frame policy consumes (V1-D17).
//!
//! V1 reads only the OS flags: Low Power Mode and Reduce Motion feed the
//! activity policy through `SchedulerEvent::Activity`. The environment API
//! that exposes Reduce Motion to components is STATE-18, in V7.
//!
//! Only the host thread reads and publishes the flags. An OS notification
//! carries none: it wakes the host, which reads both flags again.

use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

#[cfg(target_os = "macos")]
pub(crate) mod macos;

/// The process-wide flags of an `ActivityState`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct OsActivity {
    /// Low Power Mode is on.
    pub(crate) low_power: bool,
    /// Reduce Motion is on.
    pub(crate) reduce_motion: bool,
}

impl OsActivity {
    const LOW_POWER: u8 = 1;
    const REDUCE_MOTION: u8 = 2;

    const fn bits(self) -> u8 {
        ((self.low_power as u8) * Self::LOW_POWER)
            | ((self.reduce_motion as u8) * Self::REDUCE_MOTION)
    }

    const fn from_bits(bits: u8) -> Self {
        Self {
            low_power: (bits & Self::LOW_POWER) != 0,
            reduce_motion: (bits & Self::REDUCE_MOTION) != 0,
        }
    }
}

/// The OS flags the host last read. Every window's loop reads them at the
/// top of each iteration (DLH-i), and the host signals `EVENT` on every
/// open window's wake slot after it publishes a change.
///
/// Each cell has one publisher. The host thread publishes a first read
/// before the event loop starts, then one read per OS notification; under
/// `testing`, a loop harness publishes into a cell of its own.
#[derive(Debug, Default)]
pub(crate) struct OsActivityCell(AtomicU8);

impl OsActivityCell {
    /// Publish `activity`.
    pub(crate) fn store(&self, activity: OsActivity) {
        self.0.store(activity.bits(), Ordering::Release);
    }

    /// The latest published activity.
    pub(crate) fn load(&self) -> OsActivity {
        OsActivity::from_bits(self.0.load(Ordering::Acquire))
    }

    /// Publish `activity` and return the one it replaced.
    pub(crate) fn replace(&self, activity: OsActivity) -> OsActivity {
        OsActivity::from_bits(self.0.swap(activity.bits(), Ordering::AcqRel))
    }
}

/// Called after each OS notification, on the posting thread.
///
/// It carries no flags. Notifications can be posted on several threads at
/// once, so flags read on a posting thread could be published after a newer
/// read. The sink only wakes the host, which reads the flags itself: its
/// wakes are handled in order on one thread, so its last read is the newest.
pub(crate) type OsActivitySink = Arc<dyn Fn() + Send + Sync>;

/// Keeps the OS observers registered; dropping it removes them.
pub(crate) struct OsActivityObservers {
    #[cfg(target_os = "macos")]
    _inner: macos::activity::Observers,
}

/// Read the current flags.
pub(crate) fn read_os_activity() -> OsActivity {
    #[cfg(target_os = "macos")]
    {
        macos::activity::read()
    }
    #[cfg(not(target_os = "macos"))]
    {
        OsActivity::default()
    }
}

/// Observe flag changes until the returned guard drops, and seed `cell`.
///
/// `sink` runs after each OS notification. `cell` gets a first read, taken
/// once the observers are registered.
pub(crate) fn observe_os_activity(
    cell: &OsActivityCell,
    sink: OsActivitySink,
) -> OsActivityObservers {
    observe_then_read(cell, || register_observers(sink), read_os_activity)
}

/// Run `observe`, then publish `read`'s flags into `cell`.
///
/// The order matters: a flag that changes between a first read and a later
/// registration is reported by no notification, so the stale read would stay
/// published until some other change.
fn observe_then_read<G>(
    cell: &OsActivityCell,
    observe: impl FnOnce() -> G,
    read: impl FnOnce() -> OsActivity,
) -> G {
    let observers = observe();
    cell.store(read());
    observers
}

fn register_observers(sink: OsActivitySink) -> OsActivityObservers {
    #[cfg(target_os = "macos")]
    {
        OsActivityObservers {
            _inner: macos::activity::observe(sink),
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        drop(sink);
        OsActivityObservers {}
    }
}

#[cfg(test)]
mod tests {
    use super::{OsActivity, OsActivityCell, observe_then_read, read_os_activity};

    #[test]
    fn the_cell_round_trips_every_combination() {
        let cell = OsActivityCell::default();
        assert_eq!(cell.load(), OsActivity::default());
        for low_power in [false, true] {
            for reduce_motion in [false, true] {
                let activity = OsActivity {
                    low_power,
                    reduce_motion,
                };
                cell.store(activity);
                assert_eq!(cell.load(), activity);
            }
        }
    }

    #[test]
    fn replacing_publishes_the_new_flags_and_returns_the_old() {
        let cell = OsActivityCell::default();
        let mut held = OsActivity::default();
        for low_power in [true, false] {
            for reduce_motion in [true, false, true] {
                let next = OsActivity {
                    low_power,
                    reduce_motion,
                };
                assert_eq!(cell.replace(next), held);
                assert_eq!(cell.load(), next);
                held = next;
            }
        }
        assert_eq!(
            cell.replace(held),
            held,
            "the same flags replace themselves"
        );
    }

    /// A flag that changes between a first read and a later registration is
    /// reported by no notification.
    #[test]
    fn the_first_read_comes_after_the_observers_are_registered() {
        use std::cell::Cell;

        let cell = OsActivityCell::default();
        let registered = Cell::new(false);
        let low_power = OsActivity {
            low_power: true,
            reduce_motion: false,
        };
        observe_then_read(
            &cell,
            || registered.set(true),
            || {
                assert!(
                    registered.get(),
                    "a change after this read must already have an observer"
                );
                low_power
            },
        );
        assert_eq!(cell.load(), low_power, "the read is published");
    }

    #[test]
    fn the_os_flags_can_be_read_headless() {
        let _ = read_os_activity();
    }

    /// Each flag has its own notification, on its own center: Low Power on
    /// the default center, Reduce Motion on the workspace's.
    ///
    /// One test, not two: every `observe_os_activity` registers both
    /// observers, so a sibling test posting in parallel would bump this
    /// test's count.
    #[cfg(target_os = "macos")]
    #[test]
    fn each_os_notification_reaches_the_sink_until_the_observers_drop() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        use objc2_app_kit_03::{
            NSWorkspace, NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification,
        };
        use objc2_foundation_03::{
            NSNotificationCenter, NSProcessInfoPowerStateDidChangeNotification,
        };

        use super::observe_os_activity;

        let cell = OsActivityCell::default();
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&calls);
        let observers = observe_os_activity(
            &cell,
            Arc::new(move || {
                counted.fetch_add(1, Ordering::SeqCst);
            }),
        );
        let post_power = || {
            // SAFETY: posts the framework's own notification name with no
            // object.
            unsafe {
                NSNotificationCenter::defaultCenter().postNotificationName_object(
                    NSProcessInfoPowerStateDidChangeNotification,
                    None,
                );
            };
        };
        let post_display_options = || {
            // SAFETY: as above, on the workspace's own center.
            unsafe {
                NSWorkspace::sharedWorkspace()
                    .notificationCenter()
                    .postNotificationName_object(
                        NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification,
                        None,
                    );
            };
        };

        post_power();
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "a no-queue observer runs synchronously"
        );
        post_display_options();
        assert_eq!(
            calls.load(Ordering::SeqCst),
            2,
            "the display-options observer is on the workspace's center"
        );
        drop(observers);
        post_power();
        post_display_options();
        assert_eq!(
            calls.load(Ordering::SeqCst),
            2,
            "dropping the observers removes both"
        );
    }
}
