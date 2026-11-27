//! Opens the M1 reference app's window and returns when it closes.

use kui::prelude::*;
use kui_reference::{Reference, app};

fn main() -> Result<(), RunError> {
    app().run(Reference::new)
}
