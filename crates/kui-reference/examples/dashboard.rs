//! Opens the dashboard screen ([`kui_reference::desk`]) and returns when its
//! window closes: resize the window and each tile's view follows its tier
//! in the same frame.

use kui::prelude::*;
use kui_reference::app;
use kui_reference::desk::Desk;

fn main() -> Result<(), RunError> {
    app().title("KUI dashboard").run(Desk::new)
}
