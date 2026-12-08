//! `cargo kui-bundle`: builds a KUI program and packages it as an ad hoc
//! signed macOS `.app` (see the crate's README).

use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Result<Vec<String>, _> = std::env::args_os()
        .skip(1)
        .map(std::ffi::OsString::into_string)
        .collect();
    let result = match args {
        Ok(args) => kui_bundle::run(&args),
        Err(arg) => Err(kui_bundle::Error::Usage(format!(
            "an argument is not UTF-8: {}",
            arg.to_string_lossy()
        ))),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("kui-bundle: {error}");
            ExitCode::FAILURE
        }
    }
}
