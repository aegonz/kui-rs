//! Opens the reference app's window and returns when it closes.

use std::process::ExitCode;

use kui::prelude::run;
use kui_reference::{Reference, options};

fn main() -> ExitCode {
    match run(options(), |_viewport| Reference, |_window| {}) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("kui-reference: {error}");
            ExitCode::FAILURE
        }
    }
}
