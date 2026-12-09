//! Platform-free stub backend reporting `NoOutput` (MT-D5 §2.15, §5 AU-1c test 8).

use std::time::Duration;

use crate::{AudioBackend, DeviceEvent};

/// No-output stub backend used on non-macOS targets, when the `force-stub`
/// feature is enabled, or when no audio component can be instantiated.
pub(crate) struct StubBackend;

impl AudioBackend for StubBackend {
    fn start(&mut self) -> Result<(), ()> {
        Err(())
    }

    fn stop(&mut self) {}

    fn dispose(&mut self) {}

    fn buffer_period(&self) -> Duration {
        Duration::from_millis(3)
    }

    fn take_device_event(&mut self) -> Option<DeviceEvent> {
        None
    }

    fn never_outputs(&self) -> bool {
        true
    }
}
