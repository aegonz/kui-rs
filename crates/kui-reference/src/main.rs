//! Opens the M1 reference app's window, with what it kept from its last
//! launch, and returns when it closes ([`kui_reference::run`]).

use kui::prelude::*;

fn main() -> Result<(), RunError> {
    kui_reference::run()
}
