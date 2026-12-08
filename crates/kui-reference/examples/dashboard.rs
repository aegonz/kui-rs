//! Opens the dashboard screen ([`kui_reference::monitor`]) and returns when its
//! window closes: resize the window and each tile's view follows its tier
//! in the same frame.

use kui::prelude::*;
use kui_reference::app;
use kui_reference::monitor::Monitor;

fn main() -> Result<(), RunError> {
    app().title("KUI dashboard").run(Monitor::new)
}
