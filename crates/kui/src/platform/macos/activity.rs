//! Low Power Mode and Reduce Motion reads and observers (macOS).
//!
//! Low Power comes from `NSProcessInfo.isLowPowerModeEnabled` and its
//! power-state notification. Reduce Motion comes from
//! `NSWorkspace.accessibilityDisplayShouldReduceMotion` and the workspace
//! display-options notification. Both observers run their block on the
//! posting thread (no queue).
//!
//! The blocks can run on several threads at once: the power-state
//! notification is posted on the global dispatch queue (`NSProcessInfo.h`),
//! which is concurrent, and no header says which thread posts the workspace
//! one. A block that read the flags could therefore hand over an older pair
//! after another block handed over a newer one. So the blocks read nothing
//! and only call the sink. The host calls [`read`] on its own thread.

use std::ptr::NonNull;

use block2_06::RcBlock;
use objc2_06::rc::Retained;
use objc2_06::runtime::{AnyObject, NSObjectProtocol, ProtocolObject};
use objc2_app_kit_03::{NSWorkspace, NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification};
use objc2_foundation_03::{
    NSNotification, NSNotificationCenter, NSNotificationName, NSProcessInfo,
    NSProcessInfoPowerStateDidChangeNotification,
};

use crate::platform::{OsActivity, OsActivitySink};

/// Read both flags now.
///
/// The host calls it on its own thread; an observer block never does.
pub(crate) fn read() -> OsActivity {
    OsActivity {
        low_power: NSProcessInfo::processInfo().isLowPowerModeEnabled(),
        reduce_motion: NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion(),
    }
}

/// Both registered observers; dropping removes them.
pub(crate) struct Observers {
    _power: Observer,
    _display: Observer,
}

struct Observer {
    center: Retained<NSNotificationCenter>,
    token: Retained<ProtocolObject<dyn NSObjectProtocol>>,
}

impl Drop for Observer {
    fn drop(&mut self) {
        let observer: &AnyObject = (*self.token).as_ref();
        // SAFETY: `token` is the observer this center returned.
        unsafe { self.center.removeObserver(observer) };
    }
}

/// Register both observers; `sink` runs after each notification.
pub(crate) fn observe(sink: OsActivitySink) -> Observers {
    // SAFETY: framework-provided notification name constants.
    let power_name = unsafe { NSProcessInfoPowerStateDidChangeNotification };
    // SAFETY: as above.
    let display_name = unsafe { NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification };
    Observers {
        _power: add(
            NSNotificationCenter::defaultCenter(),
            power_name,
            sink.clone(),
        ),
        _display: add(
            NSWorkspace::sharedWorkspace().notificationCenter(),
            display_name,
            sink,
        ),
    }
}

fn add(
    center: Retained<NSNotificationCenter>,
    name: &NSNotificationName,
    sink: OsActivitySink,
) -> Observer {
    let block = RcBlock::new(move |_notification: NonNull<NSNotification>| sink());
    // SAFETY: no object filter and no queue, so the block runs on the
    // posting thread. The block only calls a Send + Sync sink, so it is
    // sendable.
    let token = unsafe {
        center.addObserverForName_object_queue_usingBlock(Some(name), None, None, &block)
    };
    Observer { center, token }
}
