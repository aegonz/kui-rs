//! With the `persist` feature off, an app's binary links nothing of
//! kui-persist or kui-session (design 1.12 §8's facade row): the switch
//! turns off the code, not only the API. This test's own binary keeps an
//! app's whole run ([`kui::App::run`], never called: it opens a window) and
//! everything it reaches, and reads its own symbol table with `nm`. With
//! the feature on (the control), the stores' code is there, and on macOS
//! the session's too; off, none of it.
//!
//! Every test run of the facade's defaults runs the control; the floor
//! runs it with the feature off (its `persist-off-link` step: the defaults
//! but `persist`).

use std::process::Command;

use kui::prelude::*;

#[derive(PartialEq)]
struct Blank;

impl Component for Blank {
    fn view(&self, _ui: &mut Ui<'_>) {}
}

/// An app's whole run, with no line of its own about keeping anything.
fn launch(app: App) -> Result<(), RunError> {
    app.run(|_setup| Blank)
}

#[test]
fn an_app_links_the_stores_only_with_persist() {
    // Its address is taken, so the linker keeps the run and all it reaches.
    let _ = std::hint::black_box(launch as fn(App) -> Result<(), RunError>);
    let binary = std::env::current_exe().expect("this test's binary");
    let output = Command::new("nm")
        .arg(&binary)
        .output()
        .expect("nm runs (on macOS, the command-line developer tools')");
    assert!(
        output.status.success(),
        "nm failed on {}: {}",
        binary.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    let table = String::from_utf8_lossy(&output.stdout);
    // Mangled names hold each path's crate name, legacy or v0.
    let count = |needle: &str| table.lines().filter(|line| line.contains(needle)).count();
    // Either arm: the table holds the run itself, so a count of zero below
    // is not a stripped or empty table's.
    assert!(
        count("kui_app") > 0 && count("run_scoped") > 0,
        "nm listed no symbol of kui-app's run in {}",
        binary.display()
    );
    let persist = count("kui_persist");
    let session = count("kui_session");
    let run = count("SessionRun");
    if cfg!(feature = "persist") {
        assert!(
            persist > 0,
            "control: with persist on, an app's run links no kui-persist symbol"
        );
        if cfg!(target_os = "macos") {
            assert!(
                session > 0 && run > 0,
                "control: with persist on, an app's run on macOS links no kui-session \
                 ({session}) or kui-app session ({run}) symbol"
            );
        }
    } else {
        assert_eq!(
            (persist, session, run),
            (0, 0, 0),
            "with persist off, an app's run links kui-persist, kui-session or kui-app's \
             session (symbols holding each name)"
        );
    }
}
