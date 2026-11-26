//! Opens the M1 reference app's window and returns when it closes.

use std::process::ExitCode;

use kui::prelude::*;
use kui_reference::{options_system, root};

fn main() -> ExitCode {
    let (opts, styles) = options_system();
    match run(opts, move |cx| root(cx, styles)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("kui-reference: {error}");
            ExitCode::FAILURE
        }
    }
}
